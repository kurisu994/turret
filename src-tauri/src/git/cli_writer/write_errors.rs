//! 本地 Git 写失败分类：识别外部锁、冲突诊断、提交与操作退出错误。

use super::commit_oid::{
    assemble_sanitized_hook_failure_detail, sanitize_hook_diagnostic, HookFailureEvidence,
};
use crate::env_fix::CommandOutput;
use crate::ipc::AppError;
use std::path::Path;

pub(super) fn detect_external_lock_from_stderr(
    stderr: &str,
    git_dir: &Path,
) -> Option<Option<String>> {
    let lower = stderr.to_ascii_lowercase();
    let is_lock = lower.contains("another git process seems to be running")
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
    if lower.contains("index.lock") {
        return Some(Some(sanitize_hook_diagnostic(
            &git_dir.join("index.lock").to_string_lossy(),
        )));
    }
    Some(None)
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

pub(super) fn classify_git_write_error(
    output: &CommandOutput,
    git_dir: &Path,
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
    }
    output.to_git_error(context, Some(operation_id.to_string()))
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
