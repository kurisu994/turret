//! 同步错误诊断装配：Push 非快进解析、Hook 失败与统一错误分类。

use super::commit_oid::{extract_path_basename, is_shell_program_basename};
use super::sync_command::SyncGitExecOutcome;
use super::write_errors::detect_external_lock_from_stderr;
use crate::ipc::{sanitize_diagnostic, AppError};
use std::collections::HashSet;
use std::path::Path;

/// 组装并脱敏同步操作诊断输出（合并非空 stderr 与 stdout，过滤所有凭据与敏感信息）
pub(super) fn assemble_sync_diagnostic_output(raw_stderr: &str, raw_stdout: &str) -> String {
    let clean_stderr = sanitize_diagnostic(raw_stderr);
    let clean_stdout = sanitize_diagnostic(raw_stdout);
    let err_trim = clean_stderr.trim();
    let out_trim = clean_stdout.trim();
    match (err_trim.is_empty(), out_trim.is_empty()) {
        (true, true) => String::new(),
        (false, true) => err_trim.to_string(),
        (true, false) => out_trim.to_string(),
        (false, false) => format!("{err_trim}\n{out_trim}"),
    }
}

/// 严格解析 `git push --porcelain` 结构化 stdout 判断是否为目标引用的非快进拒推（R1-P2-06）：
/// - 仅信任 porcelain 的 `<flag>\t<from>:<to>\t<summary>` 三列结构，完全不依赖任意 stderr/hook 自由文本；
/// - 要求 `<flag> == "!"`、目标引用 `<to>` 精确等于 `expected_dst_ref`；
/// - 要求 `<summary>` 以 `[rejected]` 开头（排除 `[remote rejected]` 等远端 Hook/权限拒收），
///   且括号内原因为 Git 非快进拒推（`(non-fast-forward)` / `(fetch first)`）；
/// - 若本次推送存在任何非目标或非 NFF 的 `!` 拒绝行，一律返回 `false`，绝不错发 `Completed`。
pub(super) fn parse_push_porcelain_non_fast_forward(
    raw_stdout: &str,
    expected_dst_ref: &str,
) -> bool {
    let mut matched_target_nff = false;

    for raw_line in raw_stdout.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let mut cols = line.split('\t');
        let (Some(flag), Some(ref_pair), Some(summary)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if flag != "!" {
            continue;
        }
        let Some((_src, dst)) = ref_pair.split_once(':') else {
            return false;
        };
        let summary_trimmed = summary.trim();
        let Some(after_tag) = summary_trimmed.strip_prefix("[rejected]") else {
            return false;
        };
        let reason_lower = after_tag.trim().to_ascii_lowercase();
        let is_nff_reason = reason_lower == "(non-fast-forward)"
            || reason_lower == "(fetch first)"
            || reason_lower.starts_with("(non-fast-forward,")
            || reason_lower.starts_with("(fetch first,");
        if !is_nff_reason {
            return false;
        }
        if dst.trim() == expected_dst_ref {
            matched_target_nff = true;
        } else {
            return false;
        }
    }

    matched_target_nff
}

/// 通过 Git trace2 事件严格判定本次 `git push` 的本地 `pre-push` Hook 是否非零退出（C-R1-P2-01）：
/// - 严格要求 `child_class == "hook"` 且（`hook_name == "pre-push"` 或 `argv[0]` basename 为 `pre-push`），绝不匹配非 Hook 子进程任意参数；
/// - `child_exit` 严格要求存在明确整数 `code` 且 `code != 0`（缺失 `code` 字段绝不视为失败）。
pub(super) fn trace2_pre_push_hook_failed(raw: &[u8]) -> bool {
    let mut hook_children: HashSet<i64> = HashSet::new();
    for line in raw.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(&b"\r"[..]).unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(event) = val.get("event").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(sid) = val.get("sid").and_then(serde_json::Value::as_str) else {
            continue;
        };
        // 仅统计顶层 `git push` 直接启动的 Hook 子进程
        if sid.contains('/') {
            continue;
        }
        let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        match event {
            "child_start" => {
                let is_hook =
                    val.get("child_class").and_then(serde_json::Value::as_str) == Some("hook");
                if !is_hook {
                    continue;
                }
                let hook_name = val.get("hook_name").and_then(serde_json::Value::as_str);
                let named_pre_push = hook_name == Some("pre-push");
                let argv: Vec<&str> = val
                    .get("argv")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                let argv_targets_pre_push = argv.first().is_some_and(|first| {
                    let first_base = extract_path_basename(first);
                    first_base == "pre-push"
                        || (hook_name.is_none()
                            && is_shell_program_basename(first_base)
                            && argv
                                .get(1)
                                .is_some_and(|sec| extract_path_basename(sec) == "pre-push"))
                });
                if named_pre_push || argv_targets_pre_push {
                    hook_children.insert(child_id);
                }
            }
            "child_exit"
                if hook_children.contains(&child_id)
                    && val
                        .get("code")
                        .and_then(serde_json::Value::as_i64)
                        .is_some_and(|code| code != 0) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

pub(super) fn classify_sync_error(
    exec: &SyncGitExecOutcome,
    git_dir: &Path,
    operation_id: &str,
    context: &str,
) -> AppError {
    // R1-P1-09 最高优先级：进程树终止失败或退出未确认绝不可被取消/超时/正常退出掩盖
    if exec.cleanup_outcome.is_unconfirmed() {
        let detail = sanitize_diagnostic(
            exec.cleanup_outcome
                .detail()
                .unwrap_or("process tree exit could not be confirmed"),
        );
        let state_label = exec.cleanup_outcome.state_label();
        let trigger = if exec.output.cancelled {
            "取消后"
        } else if exec.output.timed_out {
            "超时后"
        } else if exec.root_succeeded {
            "主进程退出后"
        } else {
            "执行失败后"
        };
        let mut err = AppError::io_error(format!(
            "{context}: {trigger}进程树退出未确认（{state_label}），已保留后台监管并拒绝提前结算: {detail}"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "process_exit_unconfirmed",
            "terminationState": state_label,
            "detail": detail,
            "cancelled": exec.output.cancelled,
            "timedOut": exec.output.timed_out,
            "rootSucceeded": exec.root_succeeded,
        }));
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    let output = &exec.output;
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{context}: operation cancelled"),
            None,
            None,
        );
    }
    if output.timed_out {
        return output.to_git_error(context, Some(operation_id.to_string()));
    }

    let raw_stderr = output.stderr_lossy();
    let raw_stdout = output.stdout_lossy();

    if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, git_dir) {
        let detail = sanitize_diagnostic(raw_stderr.trim());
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
    let combined_lower = format!("{lower_stderr}\n{lower_stdout}");

    const AUTH_FAILURE_PATTERNS: &[&str] = &[
        "authentication failed",
        "authorization failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied (publickey",
        "permission denied (keyboard-interactive",
        "permission denied (password",
        "host key verification failed",
        "http basic: access denied",
        "invalid username or password",
        "invalid username or token",
        "the requested url returned error: 401",
        "the requested url returned error: 403",
        "unable to get password",
        "askpass",
    ];
    if AUTH_FAILURE_PATTERNS
        .iter()
        .any(|p| combined_lower.contains(p))
    {
        let clean_diag = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);
        let msg = if clean_diag.is_empty() {
            format!("Remote authentication failed during {context}")
        } else {
            format!("Remote authentication failed during {context}: {clean_diag}")
        };
        let mut err = AppError::auth_failed(
            msg,
            if clean_diag.is_empty() {
                None
            } else {
                Some(clean_diag)
            },
        );
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    const HOOK_FAILURE_PATTERNS: &[&str] = &[
        "pre-push hook",
        "pre-receive hook",
        "hook declined",
        "[remote rejected]",
    ];
    if combined_lower.contains("remote rejected")
        || HOOK_FAILURE_PATTERNS
            .iter()
            .any(|p| combined_lower.contains(p))
    {
        let clean_diag = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);
        let msg = if clean_diag.is_empty() {
            format!("Git hook rejected {context}")
        } else {
            format!("Git hook rejected {context}: {clean_diag}")
        };
        return AppError::hook_failed(
            msg,
            output.status_code,
            if clean_diag.is_empty() {
                None
            } else {
                Some(clean_diag)
            },
            Some(operation_id.to_string()),
            None,
            None,
        );
    }

    output.to_git_error(context, Some(operation_id.to_string()))
}
