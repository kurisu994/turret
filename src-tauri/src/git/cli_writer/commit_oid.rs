//! 提交后 OID 解析、Hook 失败证据分类、Trace2 读取与诊断脱敏。

use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::repo_manager::WriteContext;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;

/// 提交失败时可验证的 Hook 失败证据（优先基于 Git trace2 事件，绝不凭 Hook 文件存在误判普通 Git 错误）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HookFailureEvidence {
    /// 通过 Git trace2 事件直接观测到指定提交 Hook 进程非零退出
    VerifiedTrace2 {
        hook_name: Option<String>,
        exit_code: Option<i32>,
    },
    /// Git trace2 已完整记录本次执行，未观测到任何提交 Hook 进程失败
    Trace2NoHookFailure,
    /// trace2 不可用（例如老版本 Git 或追踪文件缺失），仅凭明确诊断证据分类
    Unavailable,
}

pub(super) fn extract_path_basename(raw: &str) -> &str {
    raw.rsplit(['/', '\\']).next().unwrap_or(raw)
}

pub(super) fn is_shell_program_basename(base: &str) -> bool {
    matches!(
        base.to_ascii_lowercase().as_str(),
        "sh" | "sh.exe" | "bash" | "bash.exe" | "dash" | "zsh" | "cmd" | "cmd.exe"
    )
}

fn recognize_commit_blocking_hook_name(base: &str) -> Option<&'static str> {
    match base {
        "pre-commit" => Some("pre-commit"),
        "prepare-commit-msg" => Some("prepare-commit-msg"),
        "commit-msg" => Some("commit-msg"),
        _ => None,
    }
}

fn is_non_blocking_post_hook(base: &str) -> bool {
    matches!(base, "post-commit" | "post-rewrite" | "post-index-change")
}

/// 判定 trace2 的 `child_start` 事件是否属于 `git commit` 的阻塞型 Hook 子进程
fn classify_trace2_commit_hook(child_class: Option<&str>, argv: &[&str]) -> Option<Option<String>> {
    if child_class == Some("hook") {
        let mut matched_name: Option<String> = None;
        for arg in argv {
            let base = extract_path_basename(arg);
            if is_non_blocking_post_hook(base) {
                return None;
            }
            if let Some(name) = recognize_commit_blocking_hook_name(base) {
                matched_name = Some(name.to_string());
                break;
            }
        }
        return Some(matched_name);
    }

    // 兼容较老 Git 版本（无 `child_class == "hook"`）：仅严格核对首参或 shell 次参的精确 Hook 基名
    let first = argv.first().copied()?;
    let first_base = extract_path_basename(first);
    if let Some(name) = recognize_commit_blocking_hook_name(first_base) {
        return Some(Some(name.to_string()));
    }
    if is_shell_program_basename(first_base) {
        if let Some(second) = argv.get(1).copied() {
            let second_base = extract_path_basename(second);
            if let Some(name) = recognize_commit_blocking_hook_name(second_base) {
                return Some(Some(name.to_string()));
            }
        }
    }
    None
}

pub(super) fn parse_trace2_hook_failure_evidence(raw: &[u8]) -> HookFailureEvidence {
    let mut root_sid: Option<String> = None;
    let mut saw_any_root_event = false;
    let mut hook_children: HashMap<i64, Option<String>> = HashMap::new();
    let mut failed_hook: Option<(Option<String>, Option<i32>)> = None;

    for line in raw.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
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

        // 顶层 `git commit` 的 trace2 sid 不含 `/`（嵌套子进程如 Hook 内部调用的 `git add` 会带 `/`）
        if root_sid.is_none() && !sid.contains('/') {
            root_sid = Some(sid.to_string());
        }
        if root_sid.as_deref() != Some(sid) {
            continue;
        }
        saw_any_root_event = true;

        match event {
            "child_start" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                let child_class = val.get("child_class").and_then(serde_json::Value::as_str);
                let argv: Vec<&str> = val
                    .get("argv")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(hook_name) = classify_trace2_commit_hook(child_class, &argv) {
                    hook_children.insert(child_id, hook_name);
                }
            }
            "child_exit" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                if let Some(hook_name) = hook_children.get(&child_id) {
                    let code_i64 = val.get("code").and_then(serde_json::Value::as_i64);
                    if code_i64 != Some(0) {
                        failed_hook = Some((
                            hook_name.clone(),
                            code_i64.and_then(|c| i32::try_from(c).ok()),
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    if let Some((hook_name, exit_code)) = failed_hook {
        HookFailureEvidence::VerifiedTrace2 {
            hook_name,
            exit_code,
        }
    } else if saw_any_root_event {
        HookFailureEvidence::Trace2NoHookFailure
    } else {
        HookFailureEvidence::Unavailable
    }
}

/// 面向 `git revert` / `git revert --continue` 等 sequencer 命令的 trace2 阻塞型 Hook 失败解析：
/// 同时追踪顶层 sequencer 进程（0 级 `/`）与其直接派生的内部 `git commit` 子进程（1 级 `/`），
/// 避免漏检 `git revert -> git commit -> prepare-commit-msg/commit-msg` 链路上的 Hook 拒绝，同时忽略更深层 Hook 内部嵌套命令。
pub(super) fn parse_trace2_sequencer_hook_failure_evidence(raw: &[u8]) -> HookFailureEvidence {
    let mut root_sid: Option<String> = None;
    let mut saw_any_root_event = false;
    let mut hook_children: HashMap<(String, i64), Option<String>> = HashMap::new();
    let mut failed_hook: Option<(Option<String>, Option<i32>)> = None;

    for line in raw.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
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

        if root_sid.is_none() && !sid.contains('/') {
            root_sid = Some(sid.to_string());
        }
        let Some(root) = root_sid.as_deref() else {
            continue;
        };
        let is_root = sid == root;
        let is_direct_child = !is_root
            && sid
                .strip_prefix(root)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|child_part| !child_part.is_empty() && !child_part.contains('/'));
        if !is_root && !is_direct_child {
            continue;
        }
        if is_root {
            saw_any_root_event = true;
        }

        match event {
            "child_start" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                let child_class = val.get("child_class").and_then(serde_json::Value::as_str);
                let argv: Vec<&str> = val
                    .get("argv")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(hook_name) = classify_trace2_commit_hook(child_class, &argv) {
                    hook_children.insert((sid.to_string(), child_id), hook_name);
                }
            }
            "child_exit" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                if let Some(hook_name) = hook_children.get(&(sid.to_string(), child_id)) {
                    let code_i64 = val.get("code").and_then(serde_json::Value::as_i64);
                    if code_i64 != Some(0) {
                        failed_hook = Some((
                            hook_name.clone(),
                            code_i64.and_then(|c| i32::try_from(c).ok()),
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    if let Some((hook_name, exit_code)) = failed_hook {
        HookFailureEvidence::VerifiedTrace2 {
            hook_name,
            exit_code,
        }
    } else if saw_any_root_event {
        HookFailureEvidence::Trace2NoHookFailure
    } else {
        HookFailureEvidence::Unavailable
    }
}

pub(super) async fn read_trace2_hook_failure_evidence_async(
    trace2_path: &Path,
) -> HookFailureEvidence {
    let path = trace2_path.to_path_buf();
    tokio::task::spawn_blocking(move || match fs::read(&path) {
        Ok(raw) => parse_trace2_hook_failure_evidence(&raw),
        Err(_) => HookFailureEvidence::Unavailable,
    })
    .await
    .unwrap_or(HookFailureEvidence::Unavailable)
}

fn parse_commit_object_parents(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let mut parents = Vec::new();
    for line in text.lines() {
        let clean = line.strip_suffix('\r').unwrap_or(line);
        if clean.is_empty() {
            break;
        }
        if let Some(oid) = clean.strip_prefix("parent ") {
            let trimmed = oid.trim();
            if !trimmed.is_empty() {
                parents.push(trimmed.to_ascii_lowercase());
            }
        }
    }
    parents
}

pub(super) async fn read_commit_object_parents(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    commit_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--no-replace-objects"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("cat-file"),
        OsString::from("commit"),
        OsString::from(commit_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if !output.success {
        return Err(output.to_git_error("git cat-file commit", Some(ctx.operation_id.clone())));
    }
    Ok(parse_commit_object_parents(&output.stdout))
}

async fn resolve_commit_oid_verified(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    rev: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<String>, AppError> {
    let spec = format!("{rev}^{{commit}}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--no-replace-objects"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from(spec),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if !output.success {
        return Ok(None);
    }
    let text = output.stdout_lossy();
    let trimmed = text.trim();
    if matches!(trimmed.len(), 40 | 64) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(trimmed.to_ascii_lowercase()))
    } else {
        Ok(None)
    }
}

/// 从 `git commit` 标准输出逆序提取提交摘要行 `[<branch> <short_oid>]` 中的短 OID 候选列表
fn extract_commit_summary_oid_candidates(stdout: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    for line in stdout.lines().rev() {
        let trimmed = line.trim_end_matches('\r');
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        for (close_idx, _) in rest.match_indices(']') {
            let inside = &rest[..close_idx];
            if let Some(last_tok) = inside.split_ascii_whitespace().last() {
                if (4..=64).contains(&last_tok.len())
                    && last_tok.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    let lower = last_tok.to_ascii_lowercase();
                    if !candidates.contains(&lower) {
                        candidates.push(lower);
                    }
                }
            }
        }
    }
    candidates
}

fn matches_expected_commit_parents(
    actual_parents: &[String],
    pre_head_oid: Option<&str>,
    pre_head_parents: &[String],
    amend: bool,
) -> bool {
    if amend {
        actual_parents == pre_head_parents
    } else {
        match pre_head_oid {
            Some(prev) => actual_parents.first().map(String::as_str) == Some(prev),
            None => actual_parents.is_empty(),
        }
    }
}

pub(super) async fn resolve_created_commit_oid(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_stdout: &str,
    pre_head_oid: Option<&str>,
    pre_head_parents: &[String],
    amend: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<(Option<String>, Option<String>), AppError> {
    // 1. 优先解析 `git commit` 摘要行输出的新建提交短 OID（即使 post-commit Hook 随后移动了 HEAD，
    //    `print_commit_summary` 输出的仍是本次实际创建的提交对象 OID），并用父提交链二次校验
    for short_oid in extract_commit_summary_oid_candidates(raw_stdout) {
        if let Some(full_oid) =
            resolve_commit_oid_verified(runner, ctx, &short_oid, extra_envs).await?
        {
            if let Ok(parents) =
                read_commit_object_parents(runner, ctx, &full_oid, extra_envs).await
            {
                if matches_expected_commit_parents(&parents, pre_head_oid, pre_head_parents, amend)
                {
                    return Ok((Some(full_oid), None));
                }
            }
        }
    }

    // 2. 若摘要行未能解析，则检查命令结束瞬间的 HEAD 是否匹配预期父提交链，并在重扫后复核无漂移
    if let Some(head_oid) = resolve_commit_oid_verified(runner, ctx, "HEAD", extra_envs).await? {
        let progressed = amend || pre_head_oid != Some(head_oid.as_str());
        if progressed {
            if let Ok(parents) =
                read_commit_object_parents(runner, ctx, &head_oid, extra_envs).await
            {
                if matches_expected_commit_parents(&parents, pre_head_oid, pre_head_parents, amend)
                {
                    return Ok((None, Some(head_oid)));
                }
            }
        }
    }

    Ok((None, None))
}

pub(super) fn format_hook_stream_incomplete_note(
    forward_timed_out: bool,
    dropped_lines: usize,
) -> Option<String> {
    match (forward_timed_out, dropped_lines > 0) {
        (true, true) => Some(format!(
            "[turret] hook output streaming incomplete: callback drain timed out and {dropped_lines} queued lines were dropped"
        )),
        (true, false) => Some(
            "[turret] hook output streaming incomplete: callback drain timed out and was terminated"
                .to_string(),
        ),
        (false, true) => Some(format!(
            "[turret] hook output streaming incomplete: {dropped_lines} queued lines were dropped due to bounded queue capacity"
        )),
        (false, false) => None,
    }
}

/// 统一对提交 Hook 实时输出与成功/失败诊断文本执行凭据脱敏（复用 `crate::ipc::sanitize_diagnostic`）
pub(super) fn sanitize_hook_diagnostic(raw: &str) -> String {
    sanitize_diagnostic(raw)
}

/// 统一组装并脱敏提交 Hook / 冲突诊断文本（优先 stderr，stderr 为空时回退 stdout，绝不绕过脱敏）
pub(super) fn assemble_sanitized_hook_failure_detail(
    raw_stderr: &str,
    raw_stdout: &str,
) -> Option<String> {
    let clean_stderr = sanitize_hook_diagnostic(raw_stderr);
    let trimmed_stderr = clean_stderr.trim();
    if !trimmed_stderr.is_empty() {
        return Some(trimmed_stderr.to_string());
    }
    let clean_stdout = sanitize_hook_diagnostic(raw_stdout);
    let trimmed_stdout = clean_stdout.trim();
    if !trimmed_stdout.is_empty() {
        return Some(trimmed_stdout.to_string());
    }
    None
}

pub(super) fn append_stream_incomplete_note_to_error(err: &mut AppError, note: &str) {
    let clean_note = sanitize_hook_diagnostic(note);
    match &mut err.details {
        Some(serde_json::Value::Object(map)) => {
            map.insert(
                "hookStreamIncomplete".to_string(),
                serde_json::Value::Bool(true),
            );
            map.insert(
                "hookStreamNote".to_string(),
                serde_json::Value::String(clean_note),
            );
        }
        _ => {
            err.details = Some(serde_json::json!({
                "hookStreamIncomplete": true,
                "hookStreamNote": clean_note,
            }));
        }
    }
}
