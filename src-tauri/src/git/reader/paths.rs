//! 仓库路径语法校验、安全解析与 Git 管理路径防护。

use super::{decode_repo_path_bytes, encode_repo_path_bytes};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::GitRawPath;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// 经严格仓内相对路径校验的解码路径
#[derive(Debug, Clone)]
pub(super) struct ValidatedRepoPath {
    pub(super) raw_bytes: Vec<u8>,
    pub(super) rel_path: PathBuf,
    pub(super) os_path_spec: OsString,
}

/// 解码并纯词法校验 `repo_path` 是否为仓内合法相对路径（拒绝空路径、NUL、绝对路径、盘符前缀与 `..`/`.` 段）
pub(super) fn validate_repo_path_syntax(
    encoded_repo_path: &str,
) -> Result<(Vec<u8>, PathBuf), AppError> {
    if encoded_repo_path.is_empty() {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    let raw_bytes = decode_repo_path_bytes(encoded_repo_path)?;
    if raw_bytes.is_empty() {
        return Err(AppError::invalid_input(
            "Decoded repository path cannot be empty",
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "Repository path cannot contain NUL bytes",
        ));
    }
    let is_windows = platform::current_platform() == platform::PlatformTarget::Windows;
    if raw_bytes[0] == b'/' || (is_windows && raw_bytes[0] == b'\\') {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }
    if is_windows && raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return Err(AppError::invalid_input(
            "Repository path cannot contain a drive letter prefix",
        ));
    }

    // 校验按 `/` 拆分的路径段；仅 Windows 将 `\` 视为路径分隔符（P1-R5-05：POSIX 允许 `\draft.txt`、`cache\..\empty`）
    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(AppError::invalid_input(
                "Repository path contains invalid or parent-traversal segment",
            ));
        }
    }
    if is_windows
        && raw_bytes
            .split(|&b| b == b'/' || b == b'\\')
            .any(|seg| seg.is_empty() || seg == b"." || seg == b"..")
    {
        return Err(AppError::invalid_input(
            "Repository path cannot contain parent-directory traversal segment",
        ));
    }

    let rel_path = platform::path_buf_from_raw_bytes(&raw_bytes).map_err(|err| {
        AppError::invalid_input(format!("Invalid repository path encoding: {err}"))
    })?;
    if rel_path.is_absolute() {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }

    let mut comp_count = 0usize;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) => {
                comp_count += 1;
            }
            Component::ParentDir
            | Component::CurDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(AppError::invalid_input(
                    "Repository path must contain only normal relative path segments",
                ));
            }
        }
    }
    if comp_count == 0 {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    Ok((raw_bytes, rel_path))
}

/// 解码 `repo_path` 并严格校验为仓内合法相对路径（拒绝空路径、NUL、绝对路径、盘符前缀、`..` 段、以及穿过符号链接目录越界）
pub(super) fn validate_and_resolve_repo_path(
    canonical_worktree_root: &Path,
    encoded_repo_path: &str,
) -> Result<ValidatedRepoPath, AppError> {
    let (raw_bytes, rel_path) = validate_repo_path_syntax(encoded_repo_path)?;

    // 检查祖先目录段是否存在指向仓外的符号链接穿越（Git 中符号链接只能作为叶节点，不能作为目录前缀穿越）
    ensure_no_symlink_parent_traversal(canonical_worktree_root, &rel_path)?;
    // 检查叶节点自身若为工作区符号链接，不得指向工作区根之外
    ensure_leaf_not_escaping_symlink(canonical_worktree_root, &rel_path)?;

    let os_path_spec = rel_path.as_os_str().to_os_string();
    Ok(ValidatedRepoPath {
        raw_bytes,
        rel_path,
        os_path_spec,
    })
}

/// 纯词法路径归一化（用于判断悬空符号链接目标是否逃逸出工作区根目录）
pub(super) fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else {
                    out.push("..");
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
                normal_depth += 1;
            }
        }
    }
    out
}

/// 校验目标路径末端若为工作区符号链接，不得指向工作区根目录之外（拒绝绝对越界与相对 `..` 逃逸）
pub(super) fn ensure_leaf_not_escaping_symlink(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<(), AppError> {
    let full_path = canonical_worktree_root.join(rel_path);
    let Ok(meta) = fs::symlink_metadata(&full_path) else {
        return Ok(());
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }

    let link_target = fs::read_link(&full_path).map_err(|err| {
        AppError::invalid_input(format!(
            "Failed to inspect symbolic link target for '{}': {err}",
            rel_path.display()
        ))
    })?;

    // 目标存在时以真实 OS canonicalize 为准；目标悬空时以词法解析路径判定是否逃出工作区
    let stays_inside = match fs::canonicalize(&full_path) {
        Ok(canon_target) => canon_target.starts_with(canonical_worktree_root),
        Err(_) => {
            let resolved_lexical = if link_target.is_absolute() {
                normalize_lexical_path(&link_target)
            } else {
                let base_dir = full_path.parent().unwrap_or(canonical_worktree_root);
                normalize_lexical_path(&base_dir.join(&link_target))
            };
            let canon_root_lexical = normalize_lexical_path(canonical_worktree_root);
            resolved_lexical.starts_with(canonical_worktree_root)
                || resolved_lexical.starts_with(&canon_root_lexical)
        }
    };

    if !stays_inside {
        return Err(AppError::invalid_input(format!(
            "Symbolic link '{}' points outside repository worktree root",
            rel_path.display()
        )));
    }

    Ok(())
}

/// 校验 `rel_path` 的所有父目录段均不是符号链接且不逃出 `canonical_worktree_root`
pub(super) fn ensure_no_symlink_parent_traversal(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<(), AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.len() <= 1 {
        return Ok(());
    }

    let mut cursor = canonical_worktree_root.to_path_buf();
    for seg in &components[..components.len() - 1] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AppError::invalid_input(
                        "Repository path traverses a symbolic link directory",
                    ));
                }
                if meta.is_dir() {
                    if let Ok(canon_dir) = fs::canonicalize(&cursor) {
                        if !canon_dir.starts_with(canonical_worktree_root) {
                            return Err(AppError::invalid_input(
                                "Repository path escapes worktree root",
                            ));
                        }
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => break,
            Err(_) => break,
        }
    }
    Ok(())
}

/// 由原始路径字节同时生成无碰撞 `repo_path` 与当前平台展示路径 `display_path`
pub(super) fn format_repo_and_display_path(bytes: &[u8]) -> (String, String) {
    let target = platform::current_platform();
    let repo_path = encode_repo_path_bytes(bytes);
    let display_path = match std::str::from_utf8(bytes) {
        Ok(utf8) => platform::format_display_path(utf8, target),
        Err(_) => {
            let raw = GitRawPath::from_bytes(bytes);
            platform::format_display_path(&raw.display_lossy, target)
        }
    };
    (repo_path, display_path)
}

/// 拒绝指向 Git 管理目录（`.git` 或任意 `.git/...` 子路径，大小写不敏感；仅 Windows 将 `\` 视为路径分隔符）的 Diff 请求
pub(super) fn ensure_not_git_admin_path(raw_bytes: &[u8]) -> Result<(), AppError> {
    let is_windows = platform::current_platform() == platform::PlatformTarget::Windows;
    let is_admin = if is_windows {
        raw_bytes
            .split(|&b| b == b'/' || b == b'\\')
            .any(|seg| seg.eq_ignore_ascii_case(b".git"))
    } else {
        raw_bytes
            .split(|&b| b == b'/')
            .any(|seg| seg.eq_ignore_ascii_case(b".git"))
    };
    if is_admin {
        return Err(AppError::invalid_input(
            "Refusing to read diff for Git administrative directory path (.git)",
        ));
    }
    Ok(())
}
