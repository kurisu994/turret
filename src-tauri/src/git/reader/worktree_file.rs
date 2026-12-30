//! 工作区常规文件安全打开与身份复核。

use super::ensure_leaf_not_escaping_symlink;
use crate::ipc::AppError;
use crate::platform;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// 经逐级符号链接核验与打开后元数据身份复核的安全工作区普通文件句柄（P1-01：纯标准库跨平台防 TOCTOU）
pub(super) struct SafeOpenedWorktreeFile {
    pub(super) file: fs::File,
    pub(super) canonical_path: PathBuf,
    pub(super) opened_meta: fs::Metadata,
    pub(super) mode: u32,
}

/// 比较两次 `fs::Metadata` 是否仍指向同一普通文件身份（类型、大小、只读标志与修改时间一致）
pub(super) fn metadata_identity_matches(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && !a.file_type().is_symlink()
        && !b.file_type().is_symlink()
        && a.len() == b.len()
        && a.permissions().readonly() == b.permissions().readonly()
        && a.modified().ok() == b.modified().ok()
}

/// 逐级校验工作区相对路径的父目录与叶节点（严禁穿越符号链接目录或逃逸出工作区根目录）
pub(super) fn verify_worktree_path_chain(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    reject_symlink_as_error: bool,
) -> Result<Option<(PathBuf, fs::Metadata, PathBuf)>, AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    let mut cursor = canonical_worktree_root.to_path_buf();
    for seg in &components[..components.len() - 1] {
        cursor.push(seg);
        let dir_meta = match fs::symlink_metadata(&cursor) {
            Ok(m) => m,
            Err(err)
                if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::NotADirectory =>
            {
                return Ok(None);
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to inspect worktree parent directory {}: {err}",
                    cursor.display()
                )));
            }
        };
        if dir_meta.file_type().is_symlink() {
            return Err(AppError::invalid_input(
                "Repository path traverses a symbolic link directory",
            ));
        }
        if !dir_meta.is_dir() {
            return Err(AppError::invalid_input(
                "Repository path parent segment is not a directory",
            ));
        }
        let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize worktree parent directory {}: {err}",
                cursor.display()
            ))
        })?;
        if !canon_dir.starts_with(canonical_worktree_root) {
            return Err(AppError::invalid_input(
                "Repository path escapes worktree root",
            ));
        }
    }

    ensure_leaf_not_escaping_symlink(canonical_worktree_root, rel_path)?;
    cursor.push(components[components.len() - 1]);

    let leaf_meta = match fs::symlink_metadata(&cursor) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::NotADirectory => {
            return Ok(None);
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to inspect worktree file {}: {err}",
                cursor.display()
            )));
        }
    };

    if leaf_meta.file_type().is_symlink() {
        if reject_symlink_as_error {
            return Err(AppError::invalid_input(format!(
                "Refusing to follow symbolic link for worktree file: {}",
                rel_path.display()
            )));
        }
        return Ok(None);
    }
    if !leaf_meta.is_file() {
        if reject_symlink_as_error {
            return Err(AppError::invalid_input(format!(
                "Target path is not a regular worktree file: {}",
                rel_path.display()
            )));
        }
        return Ok(None);
    }

    let canonical_file = fs::canonicalize(&cursor).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree file {}: {err}",
            cursor.display()
        ))
    })?;
    if !canonical_file.starts_with(canonical_worktree_root) {
        return Err(AppError::invalid_input(
            "Target file escapes repository worktree root",
        ));
    }

    Ok(Some((cursor, leaf_meta, canonical_file)))
}

/// 安全打开工作区普通文件并在打开后核验描述符元数据与路径归属，缩小并检测符号链接替换 TOCTOU 窗口（P1-01）
pub(super) fn open_regular_worktree_file_safely(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    reject_symlink_as_error: bool,
) -> Result<Option<SafeOpenedWorktreeFile>, AppError> {
    let Some((full_path, meta_before, canonical_before)) =
        verify_worktree_path_chain(canonical_worktree_root, rel_path, reject_symlink_as_error)?
    else {
        return Ok(None);
    };

    let file = match fs::File::open(&full_path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(AppError::stale_state(
                format!(
                    "Worktree file '{}' disappeared while opening; refresh repository snapshot",
                    rel_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to open worktree file {}: {err}",
                full_path.display()
            )));
        }
    };

    let fd_meta = file.metadata().map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect opened worktree file descriptor {}: {err}",
            full_path.display()
        ))
    })?;
    if fd_meta.file_type().is_symlink() || !fd_meta.is_file() {
        return Err(AppError::invalid_input(format!(
            "Opened worktree target '{}' is not a regular file",
            rel_path.display()
        )));
    }

    // 打开后再次逐级校验父目录、叶节点符号链接与规范归属，并与已打开描述符元数据比对
    let Some((_, meta_after, canonical_after)) =
        verify_worktree_path_chain(canonical_worktree_root, rel_path, true)?
    else {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' changed or disappeared immediately after opening",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    };

    if canonical_after != canonical_before
        || !metadata_identity_matches(&fd_meta, &meta_before)
        || !metadata_identity_matches(&fd_meta, &meta_after)
    {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' changed concurrently while opening; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    }

    // P1-R3-07 / P1-N02：直接按已打开文件句柄的 POSIX 元数据所有者执行位（0o100）判定可执行模式，
    // 不调用 access(X_OK) 避免受组/其他执行位或特权账户影响；Windows 固定为 0o100644
    let mode = if platform::is_git_executable_mode(&fd_meta) {
        0o100755
    } else {
        0o100644
    };

    Ok(Some(SafeOpenedWorktreeFile {
        file,
        canonical_path: canonical_after,
        opened_meta: fd_meta,
        mode,
    }))
}

/// 在文件字节读取完成后复核已打开描述符与工作区规范路径未发生符号链接替换或内容漂移（P1-01）
pub(super) fn verify_opened_worktree_file_identity(
    file: &fs::File,
    canonical_worktree_root: &Path,
    rel_path: &Path,
    expected_canonical: &Path,
    expected_meta: &fs::Metadata,
) -> Result<(), AppError> {
    let fd_meta_post = file.metadata().map_err(|err| {
        AppError::io_error(format!(
            "Failed to re-verify opened worktree file descriptor {}: {err}",
            expected_canonical.display()
        ))
    })?;
    if !metadata_identity_matches(&fd_meta_post, expected_meta) {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' changed while reading; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    }

    let Some((_, meta_now, canonical_now)) =
        verify_worktree_path_chain(canonical_worktree_root, rel_path, true)?
    else {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' was removed while reading; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    };

    if canonical_now != expected_canonical || !metadata_identity_matches(&fd_meta_post, &meta_now) {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' was replaced while reading; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    }

    Ok(())
}
