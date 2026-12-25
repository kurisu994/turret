//! Windows 权限、路径字节、原子文件/目录替换、受信任 curl 校验与大小写探测

use super::super::text_path::probe_dir_case_sensitivity_readonly;
use super::ffi::{
    os_str_to_wide_nul, query_windows_system_directory, MoveFileExW, ERROR_ACCESS_DENIED,
    FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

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

/// 以独占新建语义创建隔离敏感文件（绝不覆盖已有目标或跟随既有符号链接）
pub(crate) fn create_private_file_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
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
