//! 本地 Git 写失败分类：识别外部锁、冲突诊断、提交与操作退出错误。

use super::commit_oid::{
    assemble_sanitized_hook_failure_detail, sanitize_hook_diagnostic, HookFailureEvidence,
};
use crate::env_fix::CommandOutput;
use crate::ipc::AppError;
use std::fs;
use std::path::{Path, PathBuf};

/// 从 `git_dir/commondir` 解析 linked worktree 对应的共享 `common_dir`（普通仓直接返回 `git_dir`）
fn resolve_git_common_dir_for_lock(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    let Ok(raw) = fs::read_to_string(&commondir_file) else {
        return git_dir.to_path_buf();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return git_dir.to_path_buf();
    }
    let rel_or_abs = PathBuf::from(trimmed);
    let candidate = if rel_or_abs.is_absolute() {
        rel_or_abs
    } else {
        git_dir.join(rel_or_abs)
    };
    fs::canonicalize(&candidate).unwrap_or(candidate)
}

/// 从 `could not lock config file <path>: ...` 错误输出中提取绝对配置文件路径并转为 `.lock` 路径
fn extract_config_lock_path_from_stderr(stderr: &str) -> Option<String> {
    const MARKER: &str = "could not lock config file ";
    let lower = stderr.to_ascii_lowercase();
    let idx = lower.find(MARKER)?;
    let tail = &stderr[idx + MARKER.len()..];
    let first_line = tail.lines().next()?.trim();
    let raw_target = first_line
        .rsplit_once(':')
        .map(|(lhs, _)| lhs.trim())
        .unwrap_or(first_line)
        .trim_matches(|ch| ch == '\'' || ch == '"');
    if raw_target.is_empty() {
        return None;
    }
    let target_path = Path::new(raw_target);
    if !target_path.is_absolute() {
        return None;
    }
    let lock_str = if raw_target.to_ascii_lowercase().ends_with(".lock") {
        raw_target.to_string()
    } else {
        format!("{raw_target}.lock")
    };
    Some(sanitize_hook_diagnostic(&lock_str))
}

/// 识别外部 Git 锁（兼容普通仓、linked worktree 共享 `common_dir/config.lock` 与 `extensions.worktreeConfig`）
pub(super) fn detect_external_lock_from_stderr_with_common_dir(
    stderr: &str,
    git_dir: &Path,
    common_dir: Option<&Path>,
) -> Option<Option<String>> {
    let lower = stderr.to_ascii_lowercase();
    let is_config_lock = lower.contains("could not lock config file")
        && (lower.contains("file exists")
            || lower.contains("already exists")
            || lower.contains("unable to lock"));
    let is_lock = is_config_lock
        || lower.contains("another git process seems to be running")
        || (lower.contains("unable to create")
            && lower.contains(".lock")
            && (lower.contains("file exists") || lower.contains("already exists")))
        || (lower.contains("could not lock") && lower.contains(".lock"))
        || (lower.contains("index.lock")
            && (lower.contains("file exists")
                || lower.contains("unable to create")
                || lower.contains("cannot lock")));

    if !is_lock {
        return None;
    }

    if let Some(quoted_lock) = extract_quoted_lock_path(stderr) {
        return Some(Some(quoted_lock));
    }
    if is_config_lock {
        if let Some(abs_config_lock) = extract_config_lock_path_from_stderr(stderr) {
            return Some(Some(abs_config_lock));
        }
        let resolved_common = common_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| resolve_git_common_dir_for_lock(git_dir));
        let worktree_cfg_lock = git_dir.join("config.worktree.lock");
        let common_cfg_lock = resolved_common.join("config.lock");
        let git_cfg_lock = git_dir.join("config.lock");
        let chosen = if lower.contains("config.worktree")
            || (resolved_common != git_dir
                && fs::symlink_metadata(&worktree_cfg_lock).is_ok()
                && fs::symlink_metadata(&common_cfg_lock).is_err())
        {
            worktree_cfg_lock
        } else if fs::symlink_metadata(&common_cfg_lock).is_ok() || resolved_common != git_dir {
            common_cfg_lock
        } else if fs::symlink_metadata(&git_cfg_lock).is_ok() {
            git_cfg_lock
        } else {
            common_cfg_lock
        };
        return Some(Some(sanitize_hook_diagnostic(&chosen.to_string_lossy())));
    }
    if lower.contains("index.lock") {
        return Some(Some(sanitize_hook_diagnostic(
            &git_dir.join("index.lock").to_string_lossy(),
        )));
    }
    Some(None)
}

pub(super) fn detect_external_lock_from_stderr(
    stderr: &str,
    git_dir: &Path,
) -> Option<Option<String>> {
    detect_external_lock_from_stderr_with_common_dir(stderr, git_dir, None)
}

pub(super) fn extract_quoted_lock_path(stderr: &str) -> Option<String> {
    for quote in ['\'', '"'] {
        let mut rest = stderr;
        while let Some(start) = rest.find(quote) {
            let after_start = &rest[start + 1..];
            let Some(end) = after_start.find(quote) else {
                break;
            };
            let candidate = &after_start[..end];
            if candidate.to_ascii_lowercase().ends_with(".lock") {
                return Some(sanitize_hook_diagnostic(candidate));
            }
            rest = &after_start[end + 1..];
        }
    }
    None
}

pub(super) fn is_conflict_diagnostic(lower_text: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "unmerged files",
        "committing is not possible because you have unmerged",
        "unresolved conflict",
        "resolve all conflicts manually",
        "fix conflicts and then run",
        "conflict (content)",
        "conflict (add/add)",
        "conflict (modify/delete)",
        "conflict (rename/",
        "could not apply",
        "after resolving the conflicts",
    ];
    PATTERNS.iter().any(|p| lower_text.contains(p))
}

fn is_non_hook_commit_failure(lower_stderr: &str, lower_stdout: &str) -> bool {
    const STDERR_PATTERNS: &[&str] = &[
        "author identity unknown",
        "committer identity unknown",
        "please tell me who you are",
        "unable to auto-detect email address",
        "unable to auto-detect name",
        "empty ident name",
        "gpg failed to sign",
        "failed to sign the data",
        "failed to write commit object",
        "cannot run gpg",
        "no secret key",
        "secret key not available",
        "error: load key",
        "ssh-keygen",
        "you are in the middle of a merge -- cannot amend",
        "you have nothing to amend",
        "aborting commit due to empty commit message",
        "cannot do a partial commit during a merge",
        "fatal: could not read",
        "fatal: cannot lock ref",
    ];
    const COMBINED_PATTERNS: &[&str] = &[
        "nothing to commit",
        "nothing added to commit",
        "no changes added to commit",
    ];

    STDERR_PATTERNS.iter().any(|p| lower_stderr.contains(p))
        || COMBINED_PATTERNS
            .iter()
            .any(|p| lower_stderr.contains(p) || lower_stdout.contains(p))
}

pub(super) fn classify_git_write_error_with_common_dir(
    output: &CommandOutput,
    git_dir: &Path,
    common_dir: Option<&Path>,
    operation_id: &str,
    context: &str,
) -> AppError {
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{context}: operation cancelled"),
            None,
            None,
        );
    }
    if !output.timed_out {
        let raw_stderr = output.stderr_lossy();
        if let Some(lock_path) =
            detect_external_lock_from_stderr_with_common_dir(&raw_stderr, git_dir, common_dir)
        {
            let detail = sanitize_hook_diagnostic(raw_stderr.trim());
            let msg = if detail.is_empty() {
                format!("{context}: blocked by external Git lock")
            } else {
                format!("{context}: {detail}")
            };
            let mut err = AppError::external_lock(msg, lock_path);
            err.operation_id = Some(operation_id.to_string());
            return err;
        }
    }
    output.to_git_error(context, Some(operation_id.to_string()))
}

pub(super) fn classify_git_write_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    context: &str,
) -> AppError {
    classify_git_write_error_with_common_dir(output, git_dir, None, operation_id, context)
}

pub(super) fn classify_commit_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    hook_evidence: &HookFailureEvidence,
) -> AppError {
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            "git commit cancelled",
            None,
            None,
        );
    }
    if output.timed_out {
        return output.to_git_error("git commit", Some(operation_id.to_string()));
    }

    let raw_stderr = output.stderr_lossy();
    let raw_stdout = output.stdout_lossy();

    if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, git_dir) {
        let detail = sanitize_hook_diagnostic(raw_stderr.trim());
        let msg = if detail.is_empty() {
            "External Git lock prevented commit".to_string()
        } else {
            format!("External Git lock prevented commit: {detail}")
        };
        let mut err = AppError::external_lock(msg, lock_path);
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    let lower_stderr = raw_stderr.to_ascii_lowercase();
    let lower_stdout = raw_stdout.to_ascii_lowercase();

    if is_conflict_diagnostic(&lower_stderr) || is_conflict_diagnostic(&lower_stdout) {
        let msg = match assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout) {
            Some(detail) => format!("Cannot commit due to unresolved conflicts: {detail}"),
            None => "Cannot commit while unresolved conflicts exist".to_string(),
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None);
    }

    match hook_evidence {
        HookFailureEvidence::VerifiedTrace2 {
            hook_name,
            exit_code,
        } => {
            let detail_text = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
            let hook_label = hook_name.as_deref().unwrap_or("commit");
            let effective_code = (*exit_code).or(output.status_code);
            let message = match &detail_text {
                Some(detail) => {
                    sanitize_hook_diagnostic(&format!("Git {hook_label} hook failed: {detail}"))
                }
                None => format!("Git {hook_label} hook failed with exit code {effective_code:?}"),
            };
            return AppError::hook_failed(
                message,
                effective_code,
                detail_text,
                Some(operation_id.to_string()),
                None,
                None,
            );
        }
        HookFailureEvidence::Trace2NoHookFailure => {
            // trace2 证实没有任何提交 Hook 进程失败：即使存在可执行 Hook，未知/本地化 Git 错误一律保留 GitCliFailed
            return output.to_git_error("git commit failed", Some(operation_id.to_string()));
        }
        HookFailureEvidence::Unavailable => {}
    }

    if is_non_hook_commit_failure(&lower_stderr, &lower_stdout) {
        return output.to_git_error("git commit failed", Some(operation_id.to_string()));
    }

    let explicit_hook_evidence = lower_stderr.contains("pre-commit hook")
        || lower_stderr.contains("commit-msg hook")
        || lower_stderr.contains("prepare-commit-msg hook")
        || lower_stderr.contains("hook declined")
        || lower_stderr.contains("hook failed");

    if explicit_hook_evidence {
        let detail_text = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
        let message = match &detail_text {
            Some(detail) => sanitize_hook_diagnostic(&format!("Git commit hook failed: {detail}")),
            None => format!(
                "Git commit hook failed with exit code {:?}",
                output.status_code
            ),
        };
        return AppError::hook_failed(
            message,
            output.status_code,
            detail_text,
            Some(operation_id.to_string()),
            None,
            None,
        );
    }

    output.to_git_error("git commit failed", Some(operation_id.to_string()))
}

pub(super) fn classify_operation_exit_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    subcommand: &str,
    flag: &str,
    post_conflict: bool,
) -> AppError {
    let context = format!("git {subcommand} {flag}");
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{context}: operation cancelled"),
            None,
            None,
        );
    }
    if output.timed_out {
        return output.to_git_error(&context, Some(operation_id.to_string()));
    }

    let raw_stderr = output.stderr_lossy();
    let raw_stdout = output.stdout_lossy();

    if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, git_dir) {
        let detail = sanitize_hook_diagnostic(raw_stderr.trim());
        let msg = if detail.is_empty() {
            format!("{context}: blocked by external Git lock")
        } else {
            format!("{context}: {detail}")
        };
        let mut err = AppError::external_lock(msg, lock_path);
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    let lower_stderr = raw_stderr.to_ascii_lowercase();
    let lower_stdout = raw_stdout.to_ascii_lowercase();
    if post_conflict
        || is_conflict_diagnostic(&lower_stderr)
        || is_conflict_diagnostic(&lower_stdout)
    {
        let msg = match assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout) {
            Some(detail) => format!("{context}: {detail}"),
            None => format!("{context}: unresolved conflicts remain"),
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None);
    }

    output.to_git_error(&context, Some(operation_id.to_string()))
}
