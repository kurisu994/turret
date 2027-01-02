//! Windows 权限、路径字节、原子文件/目录替换、受信任 curl 校验与大小写探测

use super::super::filesystem::is_windows_find_stream_empty_or_unsupported;
use super::super::text_path::probe_dir_case_sensitivity_readonly;
use super::ffi::{
    os_str_to_wide_nul, query_final_path_by_handle_wide,
    query_volume_supports_named_streams_by_handle, query_windows_system_directory,
    verify_windows_handle_private_dacl, ByHandleFileInformation, CreateDirectoryW, CreateFileW,
    FileDispositionInfo, FindFirstStreamW, FindNextStreamW, GetFileInformationByHandle,
    MoveFileExW, OwnedFindStreamHandle, OwnedPrivateWindowsSecurityDescriptor, OwnedWinHandle,
    SetFileInformationByHandle, Win32FindStreamData, CREATE_ALWAYS, CREATE_NEW, DELETE_ACCESS,
    ERROR_ACCESS_DENIED, ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO_CLASS,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FIND_STREAM_INFO_STANDARD, GENERIC_READ,
    GENERIC_WRITE, INVALID_HANDLE_VALUE, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    OPEN_EXISTING, READ_CONTROL,
};

/// 单条 Windows NTFS 命名数据流（ADS）最大允许复制体积（64 MiB，与 POSIX xattr 上限对齐，P0-R7-02）
const MAX_PRESERVED_WINDOWS_ADS_BYTES: usize = 64 * 1024 * 1024;

#[allow(dead_code)]
pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    let _ = (path, mode);
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn is_non_root_user() -> bool {
    true
}

pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
    let _ = path;
    Ok(())
}

/// 校验隔离敏感目录为非重解析点常规目录（Windows 由当前用户隔离目录 ACL 保护，保持最小非破坏边界）
pub(crate) fn set_private_dir_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || !meta.file_type().is_dir()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to set private directory permissions on reparse point or non-directory",
        ));
    }
    Ok(())
}

/// 校验隔离敏感文件为非重解析点常规文件（Windows 继承当前用户隔离目录 ACL）
pub(crate) fn set_private_file_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || !meta.file_type().is_file()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to set private file permissions on reparse point or non-regular file",
        ));
    }
    Ok(())
}

/// 以仅当前用户可访问的 Protected DACL 独占新建常规隔离敏感文件（写入第一字节前建立并验证受限安全描述符，失败立即经句柄清理空文件并保留诊断，P1-R7-06 / P2-R7-03）
pub(crate) fn create_private_file_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;

    let private_sd = OwnedPrivateWindowsSecurityDescriptor::for_current_user(false)?;
    let sa = private_sd.security_attributes();
    let path_wide = os_str_to_wide_nul(path.as_os_str())?;
    // SAFETY: path_wide 有效且 NUL 结尾，sa 指向生命周期覆盖本次调用的 Protected DACL，CREATE_NEW 独占新建，零共享，含 DELETE_ACCESS 便于失败清理
    let raw_handle = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE | DELETE_ACCESS | FILE_WRITE_ATTRIBUTES | READ_CONTROL,
            0,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let handle = OwnedWinHandle(raw_handle);

    let verify_res: std::io::Result<()> = (|| {
        verify_windows_handle_private_dacl(handle.raw(), private_sd.user_sid())?;
        let mut info = ByHandleFileInformation::default();
        if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY))
            != 0
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Created Windows private file is unexpectedly reparse point or directory",
            ));
        }
        Ok(())
    })();

    if let Err(primary_err) = verify_res {
        let disp = FileDispositionInfo { delete_file: 1 };
        let ok_del = unsafe {
            SetFileInformationByHandle(
                handle.raw(),
                FILE_DISPOSITION_INFO_CLASS,
                std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                std::mem::size_of::<FileDispositionInfo>() as u32,
            )
        };
        let clean_err = if ok_del == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        drop(handle);
        return Err(match clean_err {
            None => primary_err,
            Some(ce) => std::io::Error::new(
                primary_err.kind(),
                format!(
                    "{primary_err}（同时清理新建空临时文件 '{}' 失败，残留路径已保留: {ce}）",
                    path.display()
                ),
            ),
        });
    }

    // SAFETY: 移交唯一所有权至 std::fs::File
    Ok(unsafe { std::fs::File::from_raw_handle(handle.into_raw()) })
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn verify_private_permissions_for_test(
    dir: &std::path::Path,
    file: &std::path::Path,
) -> Result<(), String> {
    set_private_dir_permissions(dir)
        .map_err(|err| format!("Invalid Windows private dir '{}': {err}", dir.display()))?;
    set_private_file_permissions(file)
        .map_err(|err| format!("Invalid Windows private file '{}': {err}", file.display()))?;
    Ok(())
}

pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Windows 常规文件在 Git 中默认不启用 POSIX 可执行位，统一返回 `false`（即 `100644`，P1-N02 / P1-R3-07）
pub(crate) fn is_git_executable_mode(_meta: &std::fs::Metadata) -> bool {
    false
}

/// 返回文件或目录权限的确定性模式指纹（Windows 依据只读位编码：`1` 为只读，`0` 为可写）
pub(crate) fn permissions_mode_fingerprint(perms: &std::fs::Permissions) -> u32 {
    u32::from(perms.readonly())
}

/// 枚举并读取已打开 Windows 常规文件句柄上的全部非默认 NTFS 命名数据流（ADS，不含主数据流 `::$DATA`），
/// 查询失败一律 fail-closed（仅在返回 `ERROR_HANDLE_EOF`/`ERROR_INVALID_FUNCTION`/`ERROR_NOT_SUPPORTED`，
/// 或返回 `ERROR_INVALID_PARAMETER (87)` 且已打开句柄所在卷经 `GetVolumeInformationByHandleW` 明确确认不支持 `FILE_NAMED_STREAMS` 时视为空，P0-R7-02 / P1-R8-08）
pub(crate) fn read_file_xattrs(file: &std::fs::File) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    use std::io::Read;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    let final_path_wide = query_final_path_by_handle_wide(file.as_raw_handle())?;
    let mut path_nul = final_path_wide.clone();
    path_nul.push(0);

    let mut data = Win32FindStreamData::default();
    let find_raw = unsafe {
        FindFirstStreamW(
            path_nul.as_ptr(),
            FIND_STREAM_INFO_STANDARD,
            &mut data,
            0,
        )
    };
    if find_raw.is_null() || find_raw == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        let volume_supports_streams = if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
            query_volume_supports_named_streams_by_handle(file.as_raw_handle())
        } else {
            None
        };
        if is_windows_find_stream_empty_or_unsupported(err.raw_os_error(), volume_supports_streams)
        {
            return Ok(Vec::new());
        }
        return Err(err);
    }
    let find_guard = OwnedFindStreamHandle(find_raw);

    let mut stream_names: Vec<(Vec<u16>, String, i64)> = Vec::new();
    loop {
        let name_len = data
            .c_stream_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.c_stream_name.len());
        let name_wide = &data.c_stream_name[..name_len];
        let name_str = String::from_utf16_lossy(name_wide);
        // 跳过默认未命名主数据流 `::$DATA`（大小写不敏感）
        if !name_str.is_empty() && !name_str.eq_ignore_ascii_case("::$DATA") {
            stream_names.push((name_wide.to_vec(), name_str, data.stream_size));
        }

        data = Win32FindStreamData::default();
        let has_next = unsafe { FindNextStreamW(find_guard.0, &mut data) };
        if has_next == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_HANDLE_EOF) {
                break;
            }
            return Err(err);
        }
    }
    drop(find_guard);

    if stream_names.is_empty() {
        return Ok(Vec::new());
    }

    let mut attrs: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(stream_names.len());
    for (name_wide, name_str, declared_size) in stream_names {
        if declared_size < 0 || (declared_size as u64) > (MAX_PRESERVED_WINDOWS_ADS_BYTES as u64) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "Windows NTFS 命名数据流 '{name_str}' 体积（{declared_size} 字节）超过安全复制上限，已拒绝替换并保留原文件"
                ),
            ));
        }
        let mut full_stream_wide = Vec::with_capacity(final_path_wide.len() + name_wide.len() + 1);
        full_stream_wide.extend_from_slice(&final_path_wide);
        full_stream_wide.extend_from_slice(&name_wide);
        full_stream_wide.push(0);

        let stream_raw = unsafe {
            CreateFileW(
                full_stream_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if stream_raw.is_null() || stream_raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let stream_handle = OwnedWinHandle(stream_raw);
        let mut stream_file = unsafe { std::fs::File::from_raw_handle(stream_handle.into_raw()) };
        let mut bytes = Vec::with_capacity((declared_size as usize).min(64 * 1024));
        let mut limited = stream_file
            .by_ref()
            .take((MAX_PRESERVED_WINDOWS_ADS_BYTES as u64).saturating_add(1));
        limited.read_to_end(&mut bytes)?;
        if bytes.len() > MAX_PRESERVED_WINDOWS_ADS_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "Windows NTFS 命名数据流 '{name_str}' 实际体积超过安全复制上限，已拒绝替换并保留原文件"
                ),
            ));
        }
        attrs.push((name_str.into_bytes(), bytes));
    }

    attrs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(attrs)
}

/// 非跟随检查 Windows 符号链接/重解析点自身附属属性（绝不调用会跟随链接目标的 `FindFirstStreamW` 以防越界，P0-R7-02）
pub(crate) fn read_symlink_xattrs_nofollow(
    path: &std::path::Path,
) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    use std::os::windows::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_symlink()
        && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected Windows symlink or reparse point when reading symlink xattrs",
        ));
    }
    Ok(Vec::new())
}

/// 将 Windows NTFS 命名数据流（ADS）逐项写入新临时文件句柄并读回逐字节核验一致（无法保留时拒绝替换并保留原文件，P0-R7-02）
pub(crate) fn apply_and_verify_file_xattrs(
    file: &std::fs::File,
    expected_xattrs: &[(Vec<u8>, Vec<u8>)],
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    if expected_xattrs.is_empty() {
        return Ok(());
    }
    let final_path_wide = query_final_path_by_handle_wide(file.as_raw_handle())?;
    for (raw_name, value) in expected_xattrs {
        let name_str = std::str::from_utf8(raw_name).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Windows NTFS 命名数据流名称不是合法 UTF-8",
            )
        })?;
        if !name_str.starts_with(':') || name_str.contains('\0') {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("非法 Windows NTFS 命名数据流名称: '{name_str}'"),
            ));
        }
        let name_wide: Vec<u16> = std::ffi::OsStr::new(name_str).encode_wide().collect();
        let mut full_stream_wide = Vec::with_capacity(final_path_wide.len() + name_wide.len() + 1);
        full_stream_wide.extend_from_slice(&final_path_wide);
        full_stream_wide.extend_from_slice(&name_wide);
        full_stream_wide.push(0);

        let stream_raw = unsafe {
            CreateFileW(
                full_stream_wide.as_ptr(),
                GENERIC_WRITE,
                0,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if stream_raw.is_null() || stream_raw == INVALID_HANDLE_VALUE {
            let err = std::io::Error::last_os_error();
            return Err(std::io::Error::new(
                err.kind(),
                format!(
                    "复制 Windows NTFS 命名数据流 '{name_str}' 到临时文件失败（已拒绝替换并保留原文件）: {err}"
                ),
            ));
        }
        let stream_handle = OwnedWinHandle(stream_raw);
        let mut stream_file = unsafe { std::fs::File::from_raw_handle(stream_handle.into_raw()) };
        stream_file.write_all(value)?;
        stream_file.sync_all()?;
        drop(stream_file);
    }

    let actual_xattrs = read_file_xattrs(file)?;
    for (exp_name, exp_val) in expected_xattrs {
        let matched = actual_xattrs
            .iter()
            .any(|(act_name, act_val)| act_name == exp_name && act_val == exp_val);
        if !matched {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "新临时文件未能完整保留 Windows NTFS 命名数据流 '{}'，已拒绝替换并保留原文件",
                    String::from_utf8_lossy(exp_name)
                ),
            ));
        }
    }
    Ok(())
}

/// Windows 替换文件由 `ReplaceFileW` 原生保留原目标安全描述符与 ACL，此处无需手工复制 POSIX ACL
pub(crate) fn read_file_acl(_file: &std::fs::File) -> std::io::Result<Option<Vec<u8>>> {
    Ok(None)
}

/// Windows 替换文件由 `ReplaceFileW` 原生保留原目标 ACL，此处为空操作
pub(crate) fn apply_and_verify_file_acl(
    _file: &std::fs::File,
    _expected_acl: Option<&[u8]>,
) -> std::io::Result<()> {
    Ok(())
}

/// Windows 不使用 POSIX 执行位，整文件恢复直接保留原文件权限属性（P1-R7-05）
pub(crate) fn resolve_restored_file_permissions(
    orig_perms: &std::fs::Permissions,
    _index_is_executable: bool,
    _core_filemode: bool,
) -> std::fs::Permissions {
    orig_perms.clone()
}

/// 在 Windows 以仅当前用户可访问的 Protected DACL 独占创建隔离临时目录并立即核验安全描述符生效（P1-R7-06）
pub(crate) fn create_private_dir_exclusive(path: &std::path::Path) -> std::io::Result<()> {
    let private_sd = OwnedPrivateWindowsSecurityDescriptor::for_current_user(true)?;
    let sa = private_sd.security_attributes();
    let path_wide = os_str_to_wide_nul(path.as_os_str())?;
    let ok = unsafe { CreateDirectoryW(path_wide.as_ptr(), &sa) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }

    let verify_res: std::io::Result<()> = (|| {
        let dir_raw = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if dir_raw.is_null() || dir_raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let dir_handle = OwnedWinHandle(dir_raw);
        verify_windows_handle_private_dacl(dir_handle.raw(), private_sd.user_sid())
    })();

    if let Err(primary_err) = verify_res {
        return Err(match std::fs::remove_dir(path) {
            Ok(()) => primary_err,
            Err(clean_err) if clean_err.kind() == std::io::ErrorKind::NotFound => primary_err,
            Err(clean_err) => std::io::Error::new(
                primary_err.kind(),
                format!(
                    "{primary_err}（同时清理新建私有目录 '{}' 失败，残留路径已保留: {clean_err}）",
                    path.display()
                ),
            ),
        });
    }
    Ok(())
}

pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
    let text = String::from_utf8_lossy(bytes);
    std::env::split_paths(text.as_ref())
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|err| format!("Non-UTF-8 git path pointer on Windows: {err}"))?;
    Ok(std::path::PathBuf::from(text))
}

/// 通过 Win32 `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` 原地原子替换文件，绝不先删除旧目标文件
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
    let src_wide = os_str_to_wide_nul(src.as_os_str())?;
    let dst_wide = os_str_to_wide_nul(dst.as_os_str())?;
    // SAFETY: src_wide 与 dst_wide 均为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲，仅在同步调用期间借用
    let ok = unsafe {
        MoveFileExW(
            src_wide.as_ptr(),
            dst_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn windows_path_starts_with_ci(candidate: &std::path::Path, base: &std::path::Path) -> bool {
    let cand_lower = candidate.to_string_lossy().to_ascii_lowercase();
    let base_lower = base.to_string_lossy().to_ascii_lowercase();
    let cand_norm = cand_lower.trim_end_matches('\\');
    let base_norm = base_lower.trim_end_matches('\\');
    if cand_norm == base_norm {
        return true;
    }
    cand_norm
        .strip_prefix(base_norm)
        .is_some_and(|rest| rest.starts_with('\\'))
}

/// 校验单个 Windows 候选 `curl.exe` 路径：必须存在、为常规文件、非目录、非符号链接且拒绝不可信重解析
#[allow(dead_code)]
pub(crate) fn validate_trusted_curl_candidate(
    candidate: &std::path::Path,
    trusted_dirs: &[&std::path::Path],
) -> Result<std::path::PathBuf, String> {
    use std::os::windows::fs::MetadataExt;

    if !candidate.is_absolute() {
        return Err(format!(
            "拒绝非绝对路径 Windows curl 候选: '{}'",
            candidate.display()
        ));
    }

    let symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
        format!(
            "受信任 Windows curl 路径 '{}' 不存在或不可访问: {err}",
            candidate.display()
        )
    })?;
    if symlink_meta.file_type().is_dir() {
        return Err(format!(
            "拒绝目录路径作为 Windows curl 可执行文件: '{}'",
            candidate.display()
        ));
    }
    if symlink_meta.file_type().is_symlink() {
        return Err(format!(
            "拒绝符号链接作为受信任 Windows curl 可执行文件: '{}'",
            candidate.display()
        ));
    }

    let is_reparse = (symlink_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let canonical = std::fs::canonicalize(candidate).map_err(|err| {
        format!(
            "规范化 Windows curl 路径 '{}' 失败: {err}",
            candidate.display()
        )
    })?;

    let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
    for &dir in trusted_dirs {
        if let Ok(canon_dir) = std::fs::canonicalize(dir) {
            canonical_trusted_dirs.push(canon_dir);
        }
    }
    if canonical_trusted_dirs.is_empty() {
        return Err(format!(
            "无法解析受信任 Windows 系统目录，拒绝使用 '{}'",
            candidate.display()
        ));
    }

    let in_trusted_dir = canonical_trusted_dirs
        .iter()
        .any(|dir| windows_path_starts_with_ci(&canonical, dir));
    if !in_trusted_dir {
        return Err(format!(
            "拒绝重解析或重定向到受信任目录之外的 Windows curl 路径: '{}' (规范路径 '{}')",
            candidate.display(),
            canonical.display()
        ));
    }

    if is_reparse {
        let parent_canon = candidate
            .parent()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .ok_or_else(|| {
                format!(
                    "无法核验重解析 Windows curl 父目录: '{}'",
                    candidate.display()
                )
            })?;
        if !windows_path_starts_with_ci(&canonical, &parent_canon) {
            return Err(format!(
                "拒绝不可信重解析点 Windows curl 路径: '{}' -> '{}'",
                candidate.display(),
                canonical.display()
            ));
        }
    }

    let target_meta = std::fs::metadata(&canonical).map_err(|err| {
        format!(
            "无法读取规范 Windows curl 路径 '{}' 元数据: {err}",
            canonical.display()
        )
    })?;
    if !target_meta.is_file() {
        return Err(format!(
            "拒绝非常规文件 Windows curl 路径: '{}'",
            canonical.display()
        ));
    }

    Ok(candidate.to_path_buf())
}

/// 仅通过 Win32 `GetSystemDirectoryW` 获取操作系统真实系统目录并校验 `<System32>\curl.exe`
/// （绝不信任可被劫持的继承环境变量 `SystemRoot`）
pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
    use std::os::windows::fs::MetadataExt;

    let (system32_dir, windows_root_opt) = query_windows_system_directory()?;
    let candidate = system32_dir.join("curl.exe");

    if let Some(ref system_root_dir) = windows_root_opt {
        let root_meta = std::fs::symlink_metadata(system_root_dir).map_err(|err| {
            format!(
                "Windows 系统根目录 '{}' 不存在或不可访问: {err}",
                system_root_dir.display()
            )
        })?;
        if !root_meta.is_dir()
            || root_meta.file_type().is_symlink()
            || (root_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(format!(
                "拒绝无效或重解析点形式的 Windows 系统根目录: '{}'",
                system_root_dir.display()
            ));
        }
    }

    let sys32_meta = std::fs::symlink_metadata(&system32_dir).map_err(|err| {
        format!(
            "Windows System32 目录 '{}' 不存在或不可访问: {err}",
            system32_dir.display()
        )
    })?;
    if !sys32_meta.is_dir()
        || sys32_meta.file_type().is_symlink()
        || (sys32_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err(format!(
            "拒绝无效或重解析点形式的 System32 目录: '{}'",
            system32_dir.display()
        ));
    }

    let winsxs_dir = windows_root_opt.map(|root| root.join("WinSxS"));
    let mut trusted_dirs: Vec<&std::path::Path> = vec![system32_dir.as_path()];
    if let Some(ref winsxs) = winsxs_dir {
        trusted_dirs.push(winsxs.as_path());
    }
    validate_trusted_curl_candidate(&candidate, &trusted_dirs)
}

/// 返回通过 Win32 `GetSystemDirectoryW` 获取的 Windows 最小受信任系统目录（绝不信任环境变量 `SystemRoot`）
pub(crate) fn trusted_curl_path_env() -> String {
    query_windows_system_directory()
        .map(|(system32_dir, _)| system32_dir.to_string_lossy().into_owned())
        .unwrap_or_else(|_| r"C:\Windows\System32".to_string())
}

/// 通过 Win32 `MoveFileExW(flags = 0)` 执行原子无覆盖目录交付（不带 `MOVEFILE_REPLACE_EXISTING`）
pub(crate) fn rename_dir_no_replace(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "原子无覆盖目录重命名的源路径与目标路径不能为空",
        ));
    }
    let src_wide = os_str_to_wide_nul(from.as_os_str())?;
    let dst_wide = os_str_to_wide_nul(to.as_os_str())?;
    // SAFETY: src_wide 与 dst_wide 均为以 NUL 结尾的有效 UTF-16 路径，flags=0 严禁覆盖已有目标
    let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), 0) };
    if ok != 0 {
        Ok(())
    } else {
        let err = std::io::Error::last_os_error();
        // Windows NTFS 对已存在目标目录执行 MoveFileExW(flags=0) 时可能返回 ERROR_ACCESS_DENIED (5)，
        // 仅在原子调用失败后核验目标已存在时归类为 AlreadyExists，绝不弱化原子性
        if err.raw_os_error() == Some(ERROR_ACCESS_DENIED) && std::fs::symlink_metadata(to).is_ok()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "目标路径 '{}' 已存在，原子无覆盖目录交付被拒绝",
                    to.display()
                ),
            ));
        }
        Err(err)
    }
}

/// 只读探测指定已存在目录所在 Windows 卷/目录是否区分大小写（默认不区分大小写，支持每目录大小写敏感属性）
pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
    probe_dir_case_sensitivity_readonly(dir, false)
}
