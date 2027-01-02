//! macOS 文件权限、路径字节、原子替换、受信任 curl、非阻塞读取与非跟随文件探测

use super::super::filesystem::{classify_darwin_acl_entry_probe, compute_restored_posix_mode};
use super::super::process_probe::is_unix_mode_world_writable;
use super::super::text_path::probe_dir_case_sensitivity_readonly;
use super::ffi::{
    access, acl_copy_ext_native, acl_copy_int_native, acl_free, acl_get_entry, acl_get_fd_np,
    acl_init, acl_set_fd_np, acl_size, acl_to_text, clear_fd_nonblock_darwin, fchmod, fgetxattr,
    flistxattr, fsetxattr, geteuid, mkfifo, open, pathconf, renamex_np, ACL_FIRST_ENTRY_DARWIN,
    ACL_TYPE_EXTENDED_DARWIN, ENOATTR_DARWIN, ENOENT_DARWIN, ERANGE_DARWIN, O_CLOEXEC_DARWIN,
    O_DIRECTORY_DARWIN, O_NOFOLLOW_DARWIN, O_NONBLOCK_DARWIN, O_SYMLINK_DARWIN, PC_CASE_SENSITIVE,
    RENAME_EXCL, X_OK,
};

/// 单条扩展属性/资源分支最大允许复制体积（64 MiB，超限时拒绝静默丢失并保留原文件，P0-R4-02）
const MAX_PRESERVED_XATTR_VALUE_BYTES: usize = 64 * 1024 * 1024;

/// 可测试的 `flistxattr` 名称列表读取核心（严格区分“零扩展属性”与任何查询错误；绝不将 `ENOTSUP`/`EINVAL` 静默转为空集合，P1-R5-01）
fn read_xattr_name_list_with<F>(mut list_call: F) -> std::io::Result<Vec<u8>>
where
    F: FnMut(Option<&mut [u8]>) -> std::io::Result<usize>,
{
    let mut name_buf: Vec<u8> = Vec::new();
    for _attempt in 0..4 {
        let needed = list_call(None)?;
        if needed == 0 {
            return Ok(Vec::new());
        }
        name_buf.resize(needed, 0);
        match list_call(Some(name_buf.as_mut_slice())) {
            Ok(got) => {
                name_buf.truncate(got);
                return Ok(name_buf);
            }
            Err(err) if err.raw_os_error() == Some(ERANGE_DARWIN) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::other(
        "多次重试仍无法稳定读取 macOS 扩展属性列表（ERANGE），已拒绝替换以防丢失附属内容",
    ))
}

/// 基于已打开的 macOS 常规文件描述符读取全部扩展属性与资源分支（含 `com.apple.ResourceFork`，P0-R4-02 / P1-R5-01）
///
/// 安全保证：仅当 `flistxattr` 明确返回 `0` 时表示文件确实没有扩展属性；
/// 任何错误（包含 `ENOTSUP` / `EINVAL` 等）一律 fail-closed 向上传播，绝不静默视为空集合。
pub(crate) fn read_file_xattrs(file: &std::fs::File) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    use std::os::unix::io::AsRawFd;

    let fd = file.as_raw_fd();
    let name_buf = read_xattr_name_list_with(|buf_opt| {
        // SAFETY: fd 为有效已打开文件描述符，options = 0 包含用户 xattr 与 com.apple.ResourceFork
        let rc = match buf_opt {
            None => unsafe { flistxattr(fd, std::ptr::null_mut(), 0, 0) },
            Some(buf) => unsafe {
                flistxattr(fd, buf.as_mut_ptr().cast::<std::ffi::c_char>(), buf.len(), 0)
            },
        };
        if rc < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(rc as usize)
        }
    })?;
    if name_buf.is_empty() {
        return Ok(Vec::new());
    }

    let mut attrs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for raw_name in name_buf.split(|&b| b == 0).filter(|n| !n.is_empty()) {
        let c_name = std::ffi::CString::new(raw_name).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "macOS 扩展属性名包含非法 NUL 字节",
            )
        })?;
        let mut value = Vec::new();
        let mut fetched = false;
        for attempt in 0..4 {
            let needed = unsafe { fgetxattr(fd, c_name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
            if needed < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOATTR_DARWIN) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "读取 macOS 扩展属性 '{}' 时属性并发消失，已拒绝替换以防丢失附属内容",
                            String::from_utf8_lossy(raw_name)
                        ),
                    ));
                }
                return Err(err);
            }
            let val_len = needed as usize;
            if val_len > MAX_PRESERVED_XATTR_VALUE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "文件扩展属性或资源分支 '{}' 体积（{val_len} 字节）超过安全复制上限，已拒绝替换并保留原文件",
                        String::from_utf8_lossy(raw_name)
                    ),
                ));
            }
            if val_len == 0 {
                value.clear();
                fetched = true;
                break;
            }
            value.resize(val_len, 0);
            let got = unsafe {
                fgetxattr(
                    fd,
                    c_name.as_ptr(),
                    value.as_mut_ptr().cast::<std::ffi::c_void>(),
                    value.len(),
                    0,
                    0,
                )
            };
            if got < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ERANGE_DARWIN) && attempt < 3 {
                    continue;
                }
                return Err(err);
            }
            value.truncate(got as usize);
            fetched = true;
            break;
        }
        if !fetched {
            return Err(std::io::Error::other(format!(
                "多次重试仍无法稳定读取 macOS 扩展属性 '{}'",
                String::from_utf8_lossy(raw_name)
            )));
        }
        attrs.push((raw_name.to_vec(), value));
    }

    attrs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(attrs)
}

/// 以 macOS `O_SYMLINK` 非跟随打开符号链接自身描述符并读取其自身扩展属性与资源分支（绝不跟随链接目标，查询失败 fail-closed，P0-R7-02）
pub(crate) fn read_symlink_xattrs_nofollow(
    path: &std::path::Path,
) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Symlink path contains NUL byte",
        )
    })?;
    // SAFETY: O_SYMLINK 打开符号链接自身（不传 O_NOFOLLOW，macOS 上同时传会返回 ELOOP），随后通过 fstat 严格确认是符号链接
    let fd = unsafe { open(c_path.as_ptr(), O_SYMLINK_DARWIN | O_CLOEXEC_DARWIN) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected symlink descriptor when reading symlink xattrs",
        ));
    }
    read_file_xattrs(&file)
}

/// 将原文件的扩展属性与资源分支逐项复制到新临时文件句柄并读回逐字节核验一致（P0-R4-02）
pub(crate) fn apply_and_verify_file_xattrs(
    file: &std::fs::File,
    expected_xattrs: &[(Vec<u8>, Vec<u8>)],
) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;

    if expected_xattrs.is_empty() {
        return Ok(());
    }
    let fd = file.as_raw_fd();
    let empty_anchor: u8 = 0;

    for (raw_name, value) in expected_xattrs {
        let c_name = std::ffi::CString::new(raw_name.as_slice()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "macOS 扩展属性名包含非法 NUL 字节",
            )
        })?;
        let ptr = if value.is_empty() {
            std::ptr::from_ref(&empty_anchor).cast::<std::ffi::c_void>()
        } else {
            value.as_ptr().cast::<std::ffi::c_void>()
        };
        // SAFETY: fd 为有效临时文件描述符，c_name 与 ptr/len 有效
        let rc = unsafe { fsetxattr(fd, c_name.as_ptr(), ptr, value.len(), 0, 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(std::io::Error::new(
                err.kind(),
                format!(
                    "复制 macOS 扩展属性/资源分支 '{}' 到临时文件失败（已拒绝替换并保留原文件）: {err}",
                    String::from_utf8_lossy(raw_name)
                ),
            ));
        }
    }

    // 读回新临时文件句柄核验每项原扩展属性与资源分支逐字节一致
    let actual_xattrs = read_file_xattrs(file)?;
    for (exp_name, exp_val) in expected_xattrs {
        let matched = actual_xattrs
            .iter()
            .any(|(act_name, act_val)| act_name == exp_name && act_val == exp_val);
        if !matched {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "新临时文件未能完整保留 macOS 扩展属性/资源分支 '{}'，已拒绝替换并保留原文件",
                    String::from_utf8_lossy(exp_name)
                ),
            ));
        }
    }
    Ok(())
}

/// RAII 托管 Darwin `acl_t` 句柄，离开作用域自动调用 `acl_free`
struct OwnedDarwinAcl(*mut std::ffi::c_void);

impl Drop for OwnedDarwinAcl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = acl_free(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

/// 基于已打开的 macOS 常规文件或目录描述符读取扩展文件级 ACL（`ACL_TYPE_EXTENDED`，P1-R6-06 / P1-R7-04）：
/// - 仅当 `acl_get_fd_np` 返回 `NULL` 且 `errno == ENOENT`，或 `acl_get_entry` 非零且 `acl_to_text` 确认该 `acl_t` 合法且不含任何条目行时才返回 `Ok(None)`；
/// - 任何查询错误或异常状态一律 fail-closed 向上传播，绝不静默丢弃或视为空 ACL。
pub(crate) fn read_file_acl(file: &std::fs::File) -> std::io::Result<Option<Vec<u8>>> {
    use std::os::unix::io::AsRawFd;

    let fd = file.as_raw_fd();
    // SAFETY: fd 为有效已打开文件描述符，ACL_TYPE_EXTENDED 为 Darwin 原生扩展 ACL 类型
    let raw = unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED_DARWIN) };
    if raw.is_null() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ENOENT_DARWIN) {
            return Ok(None);
        }
        return Err(err);
    }
    let acl = OwnedDarwinAcl(raw);

    let mut entry: *mut std::ffi::c_void = std::ptr::null_mut();
    let has_entry = unsafe { acl_get_entry(acl.0, ACL_FIRST_ENTRY_DARWIN, &mut entry) };
    if has_entry != 0 {
        // P1-R7-04：绝不把 `acl_get_entry` 的任意非零返回盲目视为空 ACL，须经 `acl_to_text` 交叉确认其确实是合法空 ACL
        let mut text_len: isize = 0;
        let text_ptr = unsafe { acl_to_text(acl.0, &mut text_len) };
        let parsed_text = if text_ptr.is_null() || text_len < 0 {
            None
        } else {
            let slice = unsafe { std::slice::from_raw_parts(text_ptr.cast::<u8>(), text_len as usize) };
            let owned = String::from_utf8(slice.to_vec()).ok();
            unsafe {
                let _ = acl_free(text_ptr.cast::<std::ffi::c_void>());
            }
            owned
        };
        let has_entries = classify_darwin_acl_entry_probe(has_entry, parsed_text.as_deref())?;
        if !has_entries {
            return Ok(None);
        }
    }

    let size = unsafe { acl_size(acl.0) };
    if size <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut ext_buf = vec![0u8; size as usize];
    let copied = unsafe {
        acl_copy_ext_native(
            ext_buf.as_mut_ptr().cast::<std::ffi::c_void>(),
            acl.0,
            size,
        )
    };
    if copied <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    ext_buf.truncate(copied as usize);
    Ok(Some(ext_buf))
}

/// 清除已打开 macOS 文件或目录描述符上可能从父目录继承的全部扩展 ACL，并读回核验确实无扩展 ACL（P1-R7-04 / P1-R7-06）
pub(crate) fn clear_and_verify_file_acl(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;

    let empty_raw = unsafe { acl_init(0) };
    if empty_raw.is_null() {
        let err = std::io::Error::last_os_error();
        return Err(std::io::Error::new(
            err.kind(),
            format!("初始化空 macOS 扩展 ACL 失败（已拒绝继续写入/替换）: {err}"),
        ));
    }
    let empty_acl = OwnedDarwinAcl(empty_raw);
    let rc = unsafe { acl_set_fd_np(file.as_raw_fd(), empty_acl.0, ACL_TYPE_EXTENDED_DARWIN) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(std::io::Error::new(
            err.kind(),
            format!("清除 macOS 文件继承 ACL 失败（已拒绝扩大访问权限）: {err}"),
        ));
    }

    if read_file_acl(file)?.is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "清除 macOS 文件继承 ACL 后读回核验仍存在扩展 ACL，已按 fail-closed 拒绝继续",
        ));
    }
    Ok(())
}

/// 将原文件的 macOS 扩展 ACL 状态（含 `None` 无扩展 ACL 状态）精确同步到新临时文件句柄并读回核验一致（P1-R6-06 / P1-R7-04）
pub(crate) fn apply_and_verify_file_acl(
    file: &std::fs::File,
    expected_acl: Option<&[u8]>,
) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;

    let Some(expected_bytes) = expected_acl else {
        return clear_and_verify_file_acl(file);
    };

    let raw = unsafe { acl_copy_int_native(expected_bytes.as_ptr().cast::<std::ffi::c_void>()) };
    if raw.is_null() {
        let err = std::io::Error::last_os_error();
        return Err(std::io::Error::new(
            err.kind(),
            format!("反序列化 macOS 文件级 ACL 失败（已拒绝替换并保留原文件）: {err}"),
        ));
    }
    let acl = OwnedDarwinAcl(raw);
    let rc = unsafe { acl_set_fd_np(file.as_raw_fd(), acl.0, ACL_TYPE_EXTENDED_DARWIN) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(std::io::Error::new(
            err.kind(),
            format!("写入 macOS 文件级 ACL 到临时文件失败（已拒绝替换并保留原文件）: {err}"),
        ));
    }

    let actual_acl = read_file_acl(file)?;
    if actual_acl.as_deref() != Some(expected_bytes) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "新临时文件读回核验 macOS 文件级 ACL 与原文件不一致，已拒绝替换并保留原文件",
        ));
    }
    Ok(())
}

/// 按 Git 语义基于原文件权限计算整文件恢复后的最终 POSIX 权限（保留 `0600`/`0640` 等非 Git 位，P1-R7-05）
pub(crate) fn resolve_restored_file_permissions(
    orig_perms: &std::fs::Permissions,
    index_is_executable: bool,
    core_filemode: bool,
) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    let next_mode = compute_restored_posix_mode(orig_perms.mode(), index_is_executable, core_filemode);
    std::fs::Permissions::from_mode(next_mode)
}

/// 经已打开文件描述符强制设为 `mode` 并清除一切从共享父目录继承的扩展 ACL，确认私有权限已生效（写入第一字节前调用，P1-R7-06）
pub(crate) fn enforce_private_fd_isolation(
    file: &std::fs::File,
    expected_mode: u16,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;

    let rc = unsafe { fchmod(file.as_raw_fd(), expected_mode) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    clear_and_verify_file_acl(file)?;
    let meta = file.metadata()?;
    let actual_mode = (meta.mode() & 0o777) as u16;
    if actual_mode != expected_mode {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "新建私有临时对象权限核验失败（期望 0o{expected_mode:o}，实际 0o{actual_mode:o}），已拒绝继续写入"
            ),
        ));
    }
    Ok(())
}

/// 以私有权限 `0o700` 原子独占创建隔离临时目录，并在返回前立即清除任何从共享父目录继承的扩展 ACL（P1-R6-08 / P1-R7-06）
pub(crate) fn create_private_dir_exclusive(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::io::FromRawFd;

    std::fs::DirBuilder::new().mode(0o700).create(path)?;
    let harden_res: std::io::Result<()> = (|| {
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path contains NUL byte",
            )
        })?;
        let fd = unsafe {
            open(
                c_path.as_ptr(),
                O_DIRECTORY_DARWIN | O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let dir_file = unsafe { std::fs::File::from_raw_fd(fd) };
        enforce_private_fd_isolation(&dir_file, 0o700)?;
        Ok(())
    })();
    if let Err(err) = harden_res {
        return Err(match std::fs::remove_dir(path) {
            Ok(()) => err,
            Err(clean_err) => std::io::Error::new(
                err.kind(),
                format!(
                    "{err}（同时清理新建私有目录 '{}' 失败，残留路径已保留: {clean_err}）",
                    path.display()
                ),
            ),
        });
    }
    Ok(())
}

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

/// 强制设置隔离敏感目录为仅当前用户可访问的私有权限（macOS `0o700`）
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

/// 强制设置隔离敏感文件为仅当前用户可读写权限（macOS `0o600`）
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

/// 以私有权限（macOS `0o600`）与非跟随语义独占创建常规新文件，并在写入第一字节前清除一切共享父目录继承 ACL；
/// 创建成功后若权限隔离或校验失败，立即清理空文件并保留清理失败诊断（P1-R7-06 / P2-R7-03）
pub(crate) fn create_private_file_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN)
        .open(path)?;
    if let Err(err) = enforce_private_fd_isolation(&file, 0o600) {
        drop(file);
        return Err(match std::fs::remove_file(path) {
            Ok(()) => err,
            Err(clean_err) if clean_err.kind() == std::io::ErrorKind::NotFound => err,
            Err(clean_err) => std::io::Error::new(
                err.kind(),
                format!(
                    "{err}（同时清理新建空临时文件 '{}' 失败，残留路径已保留: {clean_err}）",
                    path.display()
                ),
            ),
        });
    }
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

/// 按 Git `create_ce_mode` 规范依据已打开常规文件的 POSIX 元数据所有者执行位（`0o100`）判定是否记录为 `100755`（P1-R3-07）
pub(crate) fn is_git_executable_mode(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.file_type().is_file() && (meta.mode() & 0o100) != 0
}

/// 返回文件或目录权限的确定性模式指纹（POSIX 为低 12 位八进制权限 `0o7777`）
pub(crate) fn permissions_mode_fingerprint(perms: &std::fs::Permissions) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    perms.mode() & 0o7777
}

/// 在当前平台创建指向指定目标的符号链接（不验证目标存在性，支持悬空链接）
pub(crate) fn create_symlink_entry(
    target: &std::path::Path,
    link: &std::path::Path,
    _target_is_dir: bool,
) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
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

const MACOS_TRUSTED_CURL_CANDIDATES: &[&str] = &[
    "/usr/bin/curl",
    "/opt/homebrew/bin/curl",
    "/usr/local/bin/curl",
];
const MACOS_TRUSTED_CURL_DIRS: &[&str] = &["/usr/bin", "/bin", "/opt/homebrew", "/usr/local"];

/// 校验单个 macOS 候选 `curl` 路径：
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

/// 仅从 macOS 受信任系统绝对路径列表解析并校验 `curl` 可执行文件
pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
    let trusted_dirs: Vec<&std::path::Path> = MACOS_TRUSTED_CURL_DIRS
        .iter()
        .map(std::path::Path::new)
        .collect();
    let mut errors = Vec::new();
    for &candidate in MACOS_TRUSTED_CURL_CANDIDATES {
        match validate_trusted_curl_candidate(std::path::Path::new(candidate), &trusted_dirs) {
            Ok(path) => return Ok(path),
            Err(err) => errors.push(err),
        }
    }
    Err(format!(
        "未在 macOS 受信任系统路径中找到可用的 curl 可执行文件: {}",
        errors.join("; ")
    ))
}

/// 返回 macOS 最小受信任固定系统 PATH（不包含任意宿主可写目录）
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
        .custom_flags(O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Opened descriptor is not a regular file",
        ));
    }
    clear_fd_nonblock_darwin(file.as_raw_fd())?;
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
    // SAFETY: c_path 为有效 NUL 结尾路径，0o600 为合法 Darwin mode_t (u16)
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
            "Failed creating macOS test FIFO '{}': {err}",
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

/// 以 macOS 内核 `O_NOFOLLOW` 标志打开常规文件并核对文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
pub(crate) fn inspect_regular_file_nofollow(
    path: &std::path::Path,
) -> std::io::Result<super::super::RegularFileNoFollowInfo> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let meta_before = std::fs::symlink_metadata(path)?;
    if meta_before.file_type().is_symlink() || !meta_before.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected a regular non-symlink file",
        ));
    }
    let id_before = super::super::FileIdentity {
        volume_id: meta_before.dev(),
        file_id_high: 0,
        file_id_low: meta_before.ino(),
    };
    match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_DARWIN | O_NONBLOCK_DARWIN)
        .open(path)
    {
        Ok(file) => {
            let fd_meta = file.metadata()?;
            if !fd_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Opened descriptor is not a regular file",
                ));
            }
            let fd_id = super::super::FileIdentity {
                volume_id: fd_meta.dev(),
                file_id_high: 0,
                file_id_low: fd_meta.ino(),
            };
            if fd_id != id_before {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "File identity changed between lstat and open(O_NOFOLLOW)",
                ));
            }
            let meta_after = std::fs::symlink_metadata(path)?;
            if meta_after.file_type().is_symlink()
                || !meta_after.file_type().is_file()
                || meta_after.dev() != id_before.volume_id
                || meta_after.ino() != id_before.file_id_low
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Path replaced or became symlink during identity verification",
                ));
            }
            Ok(super::super::RegularFileNoFollowInfo {
                identity: fd_id,
                nlink: fd_meta.nlink(),
                readonly: fd_meta.permissions().readonly(),
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            // 只读或无读权限文件允许在二次 lstat 严格一致且仍为非链接普通文件时返回身份，交由上层只读校验分类
            let meta_after = std::fs::symlink_metadata(path)?;
            if meta_after.file_type().is_symlink()
                || !meta_after.file_type().is_file()
                || meta_after.dev() != id_before.volume_id
                || meta_after.ino() != id_before.file_id_low
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Unreadable path changed or became symlink during verification",
                ));
            }
            Ok(super::super::RegularFileNoFollowInfo {
                identity: id_before,
                nlink: meta_after.nlink(),
                readonly: meta_after.permissions().readonly(),
            })
        }
        Err(err) => Err(err),
    }
}

/// 非跟随校验常规文件并核对已打开文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
pub(crate) fn open_regular_file_identity_nofollow(
    path: &std::path::Path,
) -> std::io::Result<super::super::FileIdentity> {
    inspect_regular_file_nofollow(path).map(|info| info.identity)
}

/// 通过 macOS 原生 `renamex_np(..., RENAME_EXCL)` 执行原子无覆盖目录交付（目标存在哪怕为空目录亦原子失败，绝不回退 `fs::rename`）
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
    // SAFETY: c_from 与 c_to 均为 NUL 结尾的有效 C 字符串，RENAME_EXCL 保证内核级原子无覆盖语义
    let rc = unsafe { renamex_np(c_from.as_ptr(), c_to.as_ptr(), RENAME_EXCL) };
    if rc == 0 {
        if let Some(parent) = to.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// 通过 macOS `pathconf(_PC_CASE_SENSITIVE)` 探测目标目录所在卷的实际大小写敏感性（异常时降级只读节点比对）
pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if let Ok(c_path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
        // SAFETY: c_path 为有效 NUL 结尾路径，PC_CASE_SENSITIVE (=11) 为 Darwin 标准常量
        let rc = unsafe { pathconf(c_path.as_ptr(), PC_CASE_SENSITIVE) };
        if rc == 1 {
            return true;
        }
        if rc == 0 {
            return false;
        }
    }
    probe_dir_case_sensitivity_readonly(dir, false)
}

#[cfg(test)]
mod tests {
    use super::super::ffi::{EINVAL_DARWIN, ENOTSUP_DARWIN};
    use super::*;

    #[test]
    fn macos_flistxattr_fail_closed_on_einval_and_enotsup_while_allowing_zero_attrs() {
        // 1. 确实没有扩展属性（返回 0）-> 正常允许返回空列表
        let empty = read_xattr_name_list_with(|buf| {
            assert!(buf.is_none());
            Ok(0)
        })
        .expect("zero xattrs must succeed");
        assert!(empty.is_empty());

        // 2. 初次查询返回 ENOTSUP / EINVAL -> 必须传播错误，绝不静默视为空集合（P1-R5-01）
        for errno in [ENOTSUP_DARWIN, EINVAL_DARWIN] {
            let err = read_xattr_name_list_with(|_| Err(std::io::Error::from_raw_os_error(errno)))
                .expect_err("initial flistxattr error must fail closed");
            assert_eq!(err.raw_os_error(), Some(errno));
        }

        // 3. 已取得非零列表长度后第二次实际读取返回 EINVAL / ENOTSUP -> 同样必须传播错误
        for errno in [ENOTSUP_DARWIN, EINVAL_DARWIN] {
            let mut calls = 0usize;
            let err = read_xattr_name_list_with(|buf| {
                calls += 1;
                if buf.is_none() {
                    Ok(16)
                } else {
                    Err(std::io::Error::from_raw_os_error(errno))
                }
            })
            .expect_err("second flistxattr error after non-zero size must fail closed");
            assert_eq!(calls, 2);
            assert_eq!(err.raw_os_error(), Some(errno));
        }

        // 4. 连续 ERANGE 重试耗尽 -> 必须报错而非返回截断/空列表
        let err_erange = read_xattr_name_list_with(|buf| {
            if buf.is_none() {
                Ok(8)
            } else {
                Err(std::io::Error::from_raw_os_error(ERANGE_DARWIN))
            }
        })
        .expect_err("exhausted ERANGE retries must fail closed");
        assert!(err_erange.to_string().contains("ERANGE"));
    }
}
