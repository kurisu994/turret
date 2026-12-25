//! 仓库工作区与 Git 元数据目录解析及路径词法规整。

use super::RepoGitPaths;
use crate::ipc::AppError;
use crate::platform;
use std::fs;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// 解析仓库工作区 `.git` 目录或 linked worktree `.git` 文件，定位 `git_dir` 与 `common_dir`
pub fn resolve_git_paths(repo_path: &Path) -> Result<RepoGitPaths, AppError> {
    if !repo_path.exists() {
        return Err(AppError::invalid_input(format!(
            "Repository path does not exist: {}",
            repo_path.display()
        )));
    }
    if !repo_path.is_dir() {
        return Err(AppError::invalid_input(format!(
            "Repository path is not a directory: {}",
            repo_path.display()
        )));
    }

    let worktree_root = repo_path.to_path_buf();
    let dot_git = worktree_root.join(".git");
    if !dot_git.exists() {
        return Err(AppError::invalid_input(format!(
            "Missing .git directory or gitdir file in: {}",
            worktree_root.display()
        )));
    }

    if dot_git.is_dir() {
        let git_dir = clean_lexical_path(&dot_git);
        let common_dir = resolve_optional_commondir(&git_dir)?;
        return Ok(RepoGitPaths {
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree: false,
        });
    }

    if dot_git.is_file() {
        let raw_content = fs::read(&dot_git).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read .git pointer file {}: {err}",
                dot_git.display()
            ))
        })?;
        let gitdir_target = parse_gitdir_pointer_bytes(&raw_content).ok_or_else(|| {
            AppError::invalid_input(format!(
                "Invalid .git pointer file format in {}",
                dot_git.display()
            ))
        })?;

        let raw_git_dir = platform::path_buf_from_raw_bytes(gitdir_target).map_err(|err| {
            AppError::invalid_input(format!(
                "Invalid .git pointer path in {}: {err}",
                dot_git.display()
            ))
        })?;
        let resolved_git_dir = if raw_git_dir.is_absolute() {
            clean_lexical_path(&raw_git_dir)
        } else {
            clean_lexical_path(&worktree_root.join(&raw_git_dir))
        };

        if !resolved_git_dir.is_dir() {
            return Err(AppError::invalid_input(format!(
                "Resolved gitdir is not a directory: {}",
                resolved_git_dir.display()
            )));
        }

        let common_dir = resolve_optional_commondir(&resolved_git_dir)?;
        // 仅当存在独立 common_dir 且 git_dir/gitdir 反向指针文件存在时才判定为 linked worktree，
        // 从而正确区分 `--separate-git-dir` 与子模块
        let is_linked_worktree =
            resolved_git_dir != common_dir && resolved_git_dir.join("gitdir").is_file();
        return Ok(RepoGitPaths {
            worktree_root,
            git_dir: resolved_git_dir,
            common_dir,
            is_linked_worktree,
        });
    }

    Err(AppError::invalid_input(format!(
        "Unsupported .git entry type at: {}",
        dot_git.display()
    )))
}

/// 词法规范化路径（消除 `.` 与可消解的 `..`，避免引入平台特定前缀）
pub(super) fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.iter().collect()
    }
}

/// 剥离可选的 UTF-8 BOM（`\xEF\xBB\xBF`）
pub(super) fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// 仅剥离末尾的 `\r` 与 `\n`（绝不剥离目录名中合法的尾随空格或制表符，严格对齐 Git `setup.c`）
pub(super) fn strip_trailing_crlf(mut bytes: &[u8]) -> &[u8] {
    while let Some(&last) = bytes.last() {
        if last == b'\n' || last == b'\r' {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

/// 按原始字节解析 `.git` 指针文件中的 `gitdir: <path>` 目标路径：
/// 严格对齐 Git `setup.c` 语义，仅剥离首行末尾的 `\r`/`\n`，绝不剥离目录名中合法的尾随空格，
/// 完整保留 `gitdir: ` 之后的真实路径字节（支持可选 UTF-8 BOM 与大小写不敏感前缀）。
pub(super) fn parse_gitdir_pointer_bytes(raw_content: &[u8]) -> Option<&[u8]> {
    let stripped_bom = strip_utf8_bom(raw_content);
    let line = strip_trailing_crlf(stripped_bom);
    let prefix = line.get(..8)?;
    if !prefix.eq_ignore_ascii_case(b"gitdir: ") {
        return None;
    }
    let target = &line[8..];
    if target.is_empty() || target.contains(&0) {
        return None;
    }
    Some(target)
}

/// 读取可选的 `git_dir/commondir` 文件（按原始字节）并解析为公共目录，缺失或为空时回退至 `git_dir`
pub(super) fn resolve_optional_commondir(git_dir: &Path) -> Result<PathBuf, AppError> {
    let commondir_file = git_dir.join("commondir");
    if !commondir_file.is_file() {
        return Ok(git_dir.to_path_buf());
    }

    let raw = fs::read(&commondir_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read commondir file {}: {err}",
            commondir_file.display()
        ))
    })?;
    let without_bom = strip_utf8_bom(&raw);
    let crlf_trimmed = strip_trailing_crlf(without_bom);
    if crlf_trimmed.is_empty() {
        return Ok(git_dir.to_path_buf());
    }

    let resolve_candidate = |raw_bytes: &[u8]| -> Result<PathBuf, AppError> {
        let raw_path = platform::path_buf_from_raw_bytes(raw_bytes).map_err(|err| {
            AppError::invalid_input(format!(
                "Invalid commondir path in {}: {err}",
                commondir_file.display()
            ))
        })?;
        Ok(if raw_path.is_absolute() {
            clean_lexical_path(&raw_path)
        } else {
            clean_lexical_path(&git_dir.join(&raw_path))
        })
    };

    // 优先按仅剥离 `\r`/`\n` 的原始字节解析，完整保留目录名中的尾随空格；
    // 若该精确目录不存在且首尾含兼容空白，再回退修剪首尾 ASCII 空白。
    let exact_resolved = resolve_candidate(crlf_trimmed)?;
    if exact_resolved.is_dir() {
        return Ok(exact_resolved);
    }

    let ascii_trimmed = trim_ascii_bytes(crlf_trimmed);
    if ascii_trimmed.is_empty() {
        return Ok(git_dir.to_path_buf());
    }
    if ascii_trimmed != crlf_trimmed {
        let fallback_resolved = resolve_candidate(ascii_trimmed)?;
        if fallback_resolved.is_dir() {
            return Ok(fallback_resolved);
        }
    }

    Err(AppError::invalid_input(format!(
        "Resolved commondir is not a directory: {}",
        exact_resolved.display()
    )))
}

/// 仅修剪首尾 ASCII 空白字节，绝不误伤分支名中的 Unicode 空白（如全角空格 `U+3000`）
pub(super) fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

/// 校验十六进制 OID 字节序列（仅接受 40 位 SHA-1 或 64 位 SHA-256）
pub(super) fn is_valid_oid_bytes(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

/// 校验引用相对路径安全性，避免绝对路径或父目录越界
pub(super) fn is_safe_ref_name(target: &str) -> bool {
    if target.is_empty()
        || target.starts_with('/')
        || target.starts_with('\\')
        || target.contains('\0')
        || target.contains('\\')
    {
        return false;
    }
    target
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// 解析 `ref: <target>` 前缀字节（仅修剪 ASCII 空白，保留 Unicode 空格）
pub(super) fn parse_symbolic_ref_target_bytes(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii_bytes(raw);
    let is_ref_prefix = trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ref:"));
    if !is_ref_prefix {
        return None;
    }
    let target = trim_ascii_bytes(&trimmed[4..]);
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

pub(super) fn is_invalid_ref_placeholder(target: &[u8]) -> bool {
    target == b"refs/heads/.invalid" || target.ends_with(b"/.invalid")
}
