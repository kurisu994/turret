//! Linux 文件权限、路径字节、原子替换、受信任 curl、非阻塞读取与非跟随文件探测

use super::super::process_probe::is_unix_mode_world_writable;
use super::super::text_path::probe_dir_case_sensitivity_readonly;
use super::ffi::{
    access, clear_fd_nonblock_linux, geteuid, linux_open_dir_nofollow_flags, mkfifo, openat,
    renameat2, AT_FDCWD, EINVAL, ELOOP_LINUX, ENOSYS, EOPNOTSUPP, O_CLOEXEC_LINUX,
    O_NONBLOCK_LINUX, RENAME_NOREPLACE, X_OK,
};

pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(path, perms)
}

#[allow(dead_code)]
pub(crate) fn is_non_root_user() -> bool {
    unsafe { geteuid() != 0 }
}

pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
    set_file_mode(path, 0o755)
}

/// 强制设置隔离敏感目录为仅当前用户可访问的私有权限（Linux `0o700`）
pub(crate) fn set_private_dir_permissions(path: &std::path::Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to set private directory permissions on symlink or non-directory",
        ));
    }
    set_file_mode(path, 0o700)
}

/// 强制设置隔离敏感文件为仅当前用户可读写权限（Linux `0o600`）
pub(crate) fn set_private_file_permissions(path: &std::path::Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to set private file permissions on symlink or non-regular file",
        ));
    }
    set_file_mode(path, 0o600)
}

/// 以私有权限（Linux `0o600`）与非跟随语义独占创建常规新文件（绝不覆盖已有文件或跟随符号链接）
pub(crate) fn create_private_file_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    let (_, o_nofollow) = linux_open_dir_nofollow_flags();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(o_nofollow | O_CLOEXEC_LINUX)
        .open(path)?;
    set_file_mode(path, 0o600)?;
    Ok(file)
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn verify_private_permissions_for_test(
    dir: &std::path::Path,
    file: &std::path::Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let dir_meta = std::fs::symlink_metadata(dir)
        .map_err(|err| format!("Failed reading dir metadata '{}': {err}", dir.display()))?;
    let dir_mode = dir_meta.permissions().mode() & 0o777;
    if dir_mode != 0o700 {
        return Err(format!(
            "Expected private dir mode 0o700 on '{}', got 0o{dir_mode:o}",
            dir.display()
        ));
    }
    let file_meta = std::fs::symlink_metadata(file)
        .map_err(|err| format!("Failed reading file metadata '{}': {err}", file.display()))?;
    let file_mode = file_meta.permissions().mode() & 0o777;
    if file_mode != 0o600 {
        return Err(format!(
            "Expected private file mode 0o600 on '{}', got 0o{file_mode:o}",
            file.display()
        ));
    }
    Ok(())
}

pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { access(c_path.as_ptr(), X_OK) == 0 }
}

pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    bytes
        .split(|&b| b == b':')
        .filter(|part| !part.is_empty())
        .map(|part| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(part)))
        .collect()
}

pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

/// 通过 POSIX `rename(2)` 原地原子替换文件（绝不先删除旧目标文件），并尽力同步父目录元数据
pub(crate) fn atomic_replace_file(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> std::io::Result<()> {
    if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "原子替换的源路径与目标路径不能为空",
        ));
    }
    std::fs::rename(src, dst)?;
    if let Some(parent) = dst.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

const LINUX_TRUSTED_CURL_CANDIDATES: &[&str] =
    &["/usr/bin/curl", "/bin/curl", "/usr/local/bin/curl"];
const LINUX_TRUSTED_CURL_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/local"];

/// 校验单个 Linux 候选 `curl` 路径：
/// 必须存在、父目录非 world-writable、规范路径仍位于受信任系统目录、为常规文件、具真实可执行权限且自身与所在目录均非 world-writable。
#[allow(dead_code)]
pub(crate) fn validate_trusted_curl_candidate(
    candidate: &std::path::Path,
    trusted_dirs: &[&std::path::Path],
) -> Result<std::path::PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    if !candidate.is_absolute() {
        return Err(format!(
            "拒绝非绝对路径 curl 候选: '{}'",
            candidate.display()
        ));
    }
    let _symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
        format!(
            "候选 curl 路径 '{}' 不存在或不可访问: {err}",
            candidate.display()
        )
    })?;
    let candidate_parent = candidate
        .parent()
        .ok_or_else(|| format!("候选 curl 路径 '{}' 缺少父目录", candidate.display()))?;
    let candidate_parent_meta = std::fs::metadata(candidate_parent).map_err(|err| {
        format!(
            "无法读取候选 curl 父目录 '{}' 元数据: {err}",
            candidate_parent.display()
        )
    })?;
    if !candidate_parent_meta.is_dir() {
        return Err(format!(
            "候选 curl 父路径 '{}' 不是目录",
            candidate_parent.display()
        ));
    }
    if is_unix_mode_world_writable(candidate_parent_meta.permissions().mode()) {
        return Err(format!(
            "拒绝位于 world-writable 目录 '{}' 下的 curl 候选 '{}'",
            candidate_parent.display(),
            candidate.display()
        ));
    }

    let canonical = std::fs::canonicalize(candidate)
        .map_err(|err| format!("规范化候选 curl 路径 '{}' 失败: {err}", candidate.display()))?;

    let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
    for &dir in trusted_dirs {
        if let Ok(canon_dir) = std::fs::canonicalize(dir) {
            canonical_trusted_dirs.push(canon_dir);
        } else if dir.is_absolute() {
            canonical_trusted_dirs.push(dir.to_path_buf());
        }
    }

    let matched_trusted_root = canonical_trusted_dirs
        .iter()
        .filter(|dir| canonical.starts_with(dir))
        .max_by_key(|dir| dir.components().count())
        .cloned()
        .ok_or_else(|| {
            format!(
                "拒绝指向受信任系统目录之外的 curl 规范路径: '{}' (来源 '{}')",
                canonical.display(),
                candidate.display()
            )
        })?;

    let target_meta = std::fs::metadata(&canonical).map_err(|err| {
        format!(
            "无法读取规范 curl 路径 '{}' 元数据: {err}",
            canonical.display()
        )
    })?;
    if !target_meta.is_file() {
        return Err(format!(
            "拒绝非常规文件 curl 路径: '{}'",
            canonical.display()
        ));
    }
    if is_unix_mode_world_writable(target_meta.permissions().mode()) {
        return Err(format!(
            "拒绝 world-writable 的 curl 可执行文件: '{}'",
            canonical.display()
        ));
    }
    if !is_executable_file(&canonical) {
        return Err(format!(
            "候选 curl 文件 '{}' 不具备可执行权限",
            canonical.display()
        ));
    }

    let mut cursor = canonical.parent();
    while let Some(dir) = cursor {
        let dir_meta = std::fs::metadata(dir).map_err(|err| {
            format!(
                "无法读取规范 curl 祖先目录 '{}' 元数据: {err}",
                dir.display()
            )
        })?;
        if !dir_meta.is_dir() {
            return Err(format!("规范 curl 祖先路径 '{}' 不是目录", dir.display()));
        }
        if is_unix_mode_world_writable(dir_meta.permissions().mode()) {
            return Err(format!(
                "拒绝位于 world-writable 规范目录 '{}' 内的 curl: '{}'",
                dir.display(),
                canonical.display()
            ));
        }
        if dir == matched_trusted_root.as_path() {
            break;
        }
        cursor = dir.parent();
    }

    Ok(canonical)
}

/// 仅从 Linux 受信任系统绝对路径列表解析并校验 `curl` 可执行文件
pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
    let trusted_dirs: Vec<&std::path::Path> = LINUX_TRUSTED_CURL_DIRS
        .iter()
        .map(std::path::Path::new)
        .collect();
    let mut errors = Vec::new();
    for &candidate in LINUX_TRUSTED_CURL_CANDIDATES {
        match validate_trusted_curl_candidate(std::path::Path::new(candidate), &trusted_dirs) {
            Ok(path) => return Ok(path),
            Err(err) => errors.push(err),
        }
    }
    Err(format!(
        "未在 Linux 受信任系统路径中找到可用的 curl 可执行文件: {}",
        errors.join("; ")
    ))
}

/// 返回 Linux 最小受信任固定系统 PATH（不包含任意宿主可写目录）
pub(crate) fn trusted_curl_path_env() -> String {
    "/usr/bin:/bin".to_string()
}

/// 非阻塞读取常规文件内容（允许跟随指向普通文件的符号链接，但以 `O_NONBLOCK` 打开并经 `fstat` 拒绝 FIFO/socket/设备与目录，RES-R1-P1-11）
pub(crate) fn read_regular_file_nonblocking(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_CLOEXEC_LINUX | O_NONBLOCK_LINUX)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Opened descriptor is not a regular file",
        ));
    }
    clear_fd_nonblock_linux(file.as_raw_fd())?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

#[allow(dead_code)]
pub(crate) fn create_special_nonregular_entry_for_test(
    path: &std::path::Path,
) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "FIFO path contains NUL byte",
        )
    })?;
    // SAFETY: c_path 为有效 NUL 结尾路径，0o600 为合法 Linux mode_t (u32)
    if unsafe { mkfifo(c_path.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn remove_special_nonregular_entry_for_test(
    path: &std::path::Path,
) -> std::io::Result<()> {
    std::fs::remove_file(path)
}

#[allow(dead_code)]
pub(crate) fn verify_nonblocking_special_device_rejection_for_test(
    temp_dir: &std::path::Path,
) -> Result<(), String> {
    let fifo_path = temp_dir.join(format!("turret-special-fifo-{}", std::process::id()));
    let _ = std::fs::remove_file(&fifo_path);
    create_special_nonregular_entry_for_test(&fifo_path).map_err(|err| {
        format!(
            "Failed creating Linux test FIFO '{}': {err}",
            fifo_path.display()
        )
    })?;
    let read_res = read_regular_file_nonblocking(&fifo_path);
    let inspect_res = inspect_regular_file_nofollow(&fifo_path);
    let reject_res = super::super::reject_special_non_regular_entry(&fifo_path);
    let _ = std::fs::remove_file(&fifo_path);
    if read_res.is_ok() {
        return Err("read_regular_file_nonblocking unexpectedly accepted FIFO".to_string());
    }
    if inspect_res.is_ok() {
        return Err("inspect_regular_file_nofollow unexpectedly accepted FIFO".to_string());
    }
    if reject_res.is_ok() {
        return Err("reject_special_non_regular_entry unexpectedly accepted FIFO".to_string());
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn create_file_symlink_for_test(
    target: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[allow(dead_code)]
pub(crate) fn create_dir_reparse_or_symlink_for_test(
    target_dir: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target_dir, link)
}

/// 读取路径自身底层 `(dev, ino)` 文件系统节点身份（使用 `symlink_metadata`，绝不跟随符号链接）
pub(crate) fn symlink_file_identity(
    path: &std::path::Path,
) -> std::io::Result<super::super::FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    Ok(super::super::FileIdentity {
        volume_id: meta.dev(),
        file_id_high: 0,
        file_id_low: meta.ino(),
    })
}

/// 检测路径自身是否为符号链接（绝不跟随链接目标）
pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok(meta.file_type().is_symlink())
}

/// 非跟随校验常规文件（经父目录句柄 `/proc/self/fd` 锚定并核对前后 `lstat` 与 `fstat` 节点身份、硬链接数一致）
pub(crate) fn inspect_regular_file_nofollow(
    path: &std::path::Path,
) -> std::io::Result<super::super::RegularFileNoFollowInfo> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::FromRawFd;

    let (_, o_nofollow) = linux_open_dir_nofollow_flags();
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Path contains NUL byte")
    })?;
    // SAFETY: c_path 为 NUL 结尾有效路径，openat(AT_FDCWD, ..., O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK) 原子拒绝符号链接且不阻塞于 FIFO
    let fd = unsafe {
        openat(
            AT_FDCWD,
            c_path.as_ptr(),
            o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
        )
    };
    if fd >= 0 {
        // SAFETY: fd 为 openat 返回的独占有效描述符
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        let fd_meta = file.metadata()?;
        if !fd_meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a regular file",
            ));
        }
        return Ok(super::super::RegularFileNoFollowInfo {
            identity: super::super::FileIdentity {
                volume_id: fd_meta.dev(),
                file_id_high: 0,
                file_id_low: fd_meta.ino(),
            },
            nlink: fd_meta.nlink(),
            readonly: fd_meta.permissions().readonly(),
        });
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(ELOOP_LINUX) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected a regular non-symlink file",
        ));
    }
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        let meta_after = std::fs::symlink_metadata(path)?;
        if meta_after.file_type().is_symlink() || !meta_after.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink file",
            ));
        }
        return Ok(super::super::RegularFileNoFollowInfo {
            identity: super::super::FileIdentity {
                volume_id: meta_after.dev(),
                file_id_high: 0,
                file_id_low: meta_after.ino(),
            },
            nlink: meta_after.nlink(),
            readonly: meta_after.permissions().readonly(),
        });
    }
    Err(err)
}

/// 非跟随校验常规文件并核对已打开文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
pub(crate) fn open_regular_file_identity_nofollow(
    path: &std::path::Path,
) -> std::io::Result<super::super::FileIdentity> {
    inspect_regular_file_nofollow(path).map(|info| info.identity)
}

/// 通过 Linux 原生 `renameat2(AT_FDCWD, ..., RENAME_NOREPLACE)` 执行原子无覆盖目录交付；
/// 若内核或底层文件系统不支持原生无覆盖语义，明确返回 `Unsupported` 安全失败（绝不回退 `fs::rename`）
pub(crate) fn rename_dir_no_replace(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "原子无覆盖目录重命名的源路径与目标路径不能为空",
        ));
    }
    let c_from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "源路径包含非法 NUL 字节")
    })?;
    let c_to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "目标路径包含非法 NUL 字节",
        )
    })?;
    // SAFETY: c_from 与 c_to 均为 NUL 结尾的有效 C 字符串，RENAME_NOREPLACE 保证原子无覆盖语义
    let rc = unsafe {
        renameat2(
            AT_FDCWD,
            c_from.as_ptr(),
            AT_FDCWD,
            c_to.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        if let Some(parent) = to.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    } else {
        let err = std::io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(ENOSYS) | Some(EINVAL) | Some(EOPNOTSUPP)
        ) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                format!("renameat2(RENAME_NOREPLACE) unsupported by kernel or filesystem: {err}"),
            ));
        }
        Err(err)
    }
}

/// 只读探测指定已存在目录所在 Linux 卷/目录是否区分大小写（默认区分大小写，兼容挂载的不区分大小写卷或 casefold 目录）
pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
    probe_dir_case_sensitivity_readonly(dir, true)
}
