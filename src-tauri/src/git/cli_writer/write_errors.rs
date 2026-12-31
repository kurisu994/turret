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

/// 判断单行是否为承载提交主题、冲突文件名或进度说明的非锁诊断行（W3A-R3-P1-03：绝不可被提交主题或文件名中的锁关键词误触发）
fn is_non_lock_progress_or_subject_line(lower_trimmed: &str) -> bool {
    lower_trimmed.starts_with("error: could not apply ")
        || lower_trimmed.starts_with("error: could not revert ")
        || lower_trimmed.starts_with("error: could not cherry-pick ")
        || lower_trimmed.starts_with("auto-merging ")
        || lower_trimmed.starts_with("conflict (")
        || lower_trimmed.starts_with("merge conflict in ")
        || lower_trimmed.starts_with("removing ")
        || lower_trimmed.starts_with("hint:")
        || lower_trimmed.starts_with("warning:")
}

/// 判定单行是否包含常见锁文件竞争原因后缀（排除 CAS 期望值失配等普通引用冲突）
fn line_has_lock_contention_reason(lower_line: &str) -> bool {
    lower_line.contains("file exists")
        || lower_line.contains("already exists")
        || lower_line.contains("unable to create")
        || lower_line.contains("unable to lock")
        || lower_line.contains("resource temporarily unavailable")
}

/// 检查磁盘上是否存在真实的 Git 内部锁文件证据（W3A-R3-P1-03）
pub(super) fn has_live_git_lock_evidence(
    git_dir: &Path,
    common_dir: Option<&Path>,
    candidate_lock_path: Option<&str>,
) -> bool {
    let resolved_common = common_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| resolve_git_common_dir_for_lock(git_dir));
    let canonical_git = fs::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    let canonical_common =
        fs::canonicalize(&resolved_common).unwrap_or_else(|_| resolved_common.clone());

    if let Some(raw_path) = candidate_lock_path {
        let trimmed = raw_path.trim();
        if !trimmed.is_empty() && trimmed.to_ascii_lowercase().ends_with(".lock") {
            let p = Path::new(trimmed);
            let candidates = if p.is_absolute() {
                vec![p.to_path_buf()]
            } else {
                vec![git_dir.join(p), resolved_common.join(p)]
            };
            for cand in candidates {
                if fs::symlink_metadata(&cand).is_ok() {
                    let parent_ok = cand.parent().is_some_and(|parent| {
                        let c_parent =
                            fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
                        c_parent.starts_with(&canonical_git)
                            || c_parent.starts_with(&canonical_common)
                    });
                    if parent_ok {
                        return true;
                    }
                }
            }
        }
    }

    const CORE_LOCKS_IN_GIT_DIR: &[&str] = &["index.lock", "HEAD.lock", "config.worktree.lock"];
    for rel in CORE_LOCKS_IN_GIT_DIR {
        if fs::symlink_metadata(git_dir.join(rel)).is_ok() {
            return true;
        }
    }
    const CORE_LOCKS_IN_COMMON_DIR: &[&str] = &[
        "packed-refs.lock",
        "config.lock",
        "refs/stash.lock",
        "logs/refs/stash.lock",
    ];
    for rel in CORE_LOCKS_IN_COMMON_DIR {
        if fs::symlink_metadata(resolved_common.join(rel)).is_ok() {
            return true;
        }
    }
    false
}

/// 检查提取出的候选锁路径在词法/物理上是否明确位于仓库 `git_dir` 或 `common_dir` 内（而非工作区同名普通文件）
fn lock_path_belongs_to_git_admin_dir(
    git_dir: &Path,
    common_dir: Option<&Path>,
    candidate_lock_path: Option<&str>,
) -> bool {
    let Some(raw) = candidate_lock_path else {
        return false;
    };
    let p = Path::new(raw.trim());
    if !p.is_absolute() {
        return false;
    }
    let resolved_common = common_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| resolve_git_common_dir_for_lock(git_dir));
    let canonical_git = fs::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    let canonical_common =
        fs::canonicalize(&resolved_common).unwrap_or_else(|_| resolved_common.clone());
    if p.starts_with(git_dir)
        || p.starts_with(&resolved_common)
        || p.starts_with(&canonical_git)
        || p.starts_with(&canonical_common)
    {
        return true;
    }
    p.parent().is_some_and(|parent| {
        let c_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        c_parent.starts_with(&canonical_git) || c_parent.starts_with(&canonical_common)
    })
}

/// 联合“结构化锁诊断行 + 未合并 Index 冲突状态 + 实际锁证据”判定是否应按外部锁拦截（W3A-R3-P1-03）：
/// - 未检测到未合并冲突时：只要命中严格逐行结构化锁诊断即返回 `Some(lock_path)`；
/// - 已检测到未合并 Index 冲突时：仅当同时满足磁盘实测存在 Git 锁文件或锁路径明确指向 `git_dir`/`common_dir` 内才返回 `Some`，
///   彻底防止含锁关键词的提交主题或冲突文件名压过真实合并冲突！
pub(super) fn detect_external_lock_considering_conflicts(
    stderr: &str,
    git_dir: &Path,
    common_dir: Option<&Path>,
    has_unmerged_index_conflicts: bool,
) -> Option<Option<String>> {
    let detected = detect_external_lock_from_stderr_with_common_dir(stderr, git_dir, common_dir)?;
    if !has_unmerged_index_conflicts {
        return Some(detected);
    }
    let cand = detected.as_deref();
    if has_live_git_lock_evidence(git_dir, common_dir, cand)
        || lock_path_belongs_to_git_admin_dir(git_dir, common_dir, cand)
    {
        Some(detected)
    } else {
        None
    }
}

/// 识别外部 Git 锁（严格逐行结构化诊断行解析，兼容普通仓、linked worktree 共享 `common_dir/config.lock` 与 `extensions.worktreeConfig`，W3A-R3-P1-03）
pub(super) fn detect_external_lock_from_stderr_with_common_dir(
    stderr: &str,
    git_dir: &Path,
    common_dir: Option<&Path>,
) -> Option<Option<String>> {
    let mut matched_lock_line: Option<&str> = None;
    let mut matched_is_config_lock = false;
    let mut matched_is_index_lock = false;
    let mut saw_another_git_process_line = false;

    for raw_line in stderr.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if is_non_lock_progress_or_subject_line(&lower) {
            continue;
        }
        if lower.starts_with("another git process seems to be running") {
            saw_another_git_process_line = true;
            continue;
        }
        let has_diag_prefix = lower.starts_with("fatal:") || lower.starts_with("error:");
        let body = if has_diag_prefix {
            lower
                .split_once(':')
                .map(|(_, rest)| rest.trim())
                .unwrap_or(lower.as_str())
        } else {
            lower.as_str()
        };

        // 1. 配置文件锁：`[error:|fatal:] could not lock config file <path>: File exists / ...`
        if body.starts_with("could not lock config file ") && line_has_lock_contention_reason(&lower)
        {
            matched_lock_line = Some(trimmed);
            matched_is_config_lock = true;
            break;
        }

        // 以下均要求标准 Git 错误行头 `fatal:` 或 `error:`，杜绝提交说明/正文/文件名行误匹配
        if !has_diag_prefix {
            continue;
        }

        // 2. 通用 lockfile.c 错误：`fatal:/error: Unable to create '<path>.lock': File exists.`
        let has_quoted_lock = extract_quoted_lock_path(trimmed).is_some();
        if body.starts_with("unable to create ")
            && has_quoted_lock
            && (lower.contains("file exists") || lower.contains("already exists"))
        {
            matched_lock_line = Some(trimmed);
            matched_is_index_lock = lower.contains("index.lock");
            break;
        }

        // 3. 引用/索引锁：`fatal:/error: (cannot lock ref |could not lock |unable to lock )...` 且同行含 `.lock`（或 `index.lock`）与锁竞争原因
        let is_lock_verb = body.starts_with("cannot lock ref ")
            || body.starts_with("could not lock ")
            || body.starts_with("unable to lock ");
        if is_lock_verb
            && (has_quoted_lock || lower.contains("index.lock"))
            && line_has_lock_contention_reason(&lower)
            && !lower.contains("but expected")
        {
            matched_lock_line = Some(trimmed);
            matched_is_index_lock = lower.contains("index.lock");
            break;
        }
    }

    if matched_lock_line.is_none() {
        // 仅当存在明确行首 `Another git process seems to be running` 且磁盘实测存在 Git 锁文件时才兜底判定
        if saw_another_git_process_line && has_live_git_lock_evidence(git_dir, common_dir, None) {
            let idx_lock = git_dir.join("index.lock");
            if fs::symlink_metadata(&idx_lock).is_ok() {
                return Some(Some(sanitize_hook_diagnostic(&idx_lock.to_string_lossy())));
            }
            return Some(None);
        }
        return None;
    }

    let lock_line = matched_lock_line.expect("checked Some above");
    let lock_line_lower = lock_line.to_ascii_lowercase();

    if let Some(quoted_lock) = extract_quoted_lock_path(lock_line) {
        return Some(Some(quoted_lock));
    }
    if matched_is_config_lock {
        if let Some(abs_config_lock) = extract_config_lock_path_from_stderr(lock_line) {
            return Some(Some(abs_config_lock));
        }
        let resolved_common = common_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| resolve_git_common_dir_for_lock(git_dir));
        let worktree_cfg_lock = git_dir.join("config.worktree.lock");
        let common_cfg_lock = resolved_common.join("config.lock");
        let git_cfg_lock = git_dir.join("config.lock");
        let chosen = if lock_line_lower.contains("config.worktree")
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
    if matched_is_index_lock || lock_line_lower.contains("index.lock") {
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
