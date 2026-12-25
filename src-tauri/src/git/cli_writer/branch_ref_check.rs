//! 本地分支引用与工作树占用探测：精确读取 ref、上游关系、祖先判定及 post-checkout Hook 失败分类。

use super::commit_oid::{
    assemble_sanitized_hook_failure_detail, extract_path_basename, is_shell_program_basename,
};
use super::write_errors::{classify_git_write_error, detect_external_lock_from_stderr};
use super::write_support::{build_readonly_aux_git_command, probe_state_async};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::git::state;
use crate::ipc::{AppError, HeadKind};
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::WriteContext;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// 本地分支完整引用（`refs/heads/<short>`）的精确只读探测状态（C-R2-P0-01）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LocalBranchRefState {
    Missing,
    Symbolic(String),
    Direct(String),
}

/// 纯只读探测 `refs/heads/<short>` 是缺失、符号引用还是直接提交引用（显式禁用可选锁，C-R2-P0-01）
pub(super) async fn probe_local_branch_ref_state(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<LocalBranchRefState, AppError> {
    let sym_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from(full_ref),
    ];
    let sym_cmd = build_readonly_aux_git_command(runner, ctx, &sym_args, extra_envs);
    let sym_out = runner
        .run_command(sym_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if sym_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git symbolic-ref cancelled",
            None,
            None,
        ));
    }
    if sym_out.success {
        let target = sym_out.stdout_lossy().trim().to_string();
        return Ok(LocalBranchRefState::Symbolic(target));
    }
    // 退出码 1 表示该引用不是符号引用（或不存在）；其他非 1 错误上报失败以防静默跳过
    if sym_out.status_code != Some(1) {
        return Err(classify_git_write_error(
            &sym_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git symbolic-ref",
        ));
    }

    match read_exact_ref_oid(runner, ctx, full_ref, extra_envs).await? {
        Some(oid) => Ok(LocalBranchRefState::Direct(oid)),
        None => Ok(LocalBranchRefState::Missing),
    }
}

/// 纯只读精确读取指定完整引用（如 `refs/heads/<short>`）当前指向的对象 OID（不存在返回 `Ok(None)`）
pub(super) async fn read_exact_ref_oid(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("show-ref"),
        OsString::from("--verify"),
        OsString::from(full_ref),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git show-ref cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        if output.status_code == Some(1) {
            return Ok(None);
        }
        // 新版 Git（如 2.54）对不存在的引用执行 show-ref --verify（未加 --quiet）时
        // 以 128 退出并提示 "not a valid ref"；此处按"引用不存在"处理，交由调用方继续解析标签/提交。
        if output.status_code == Some(128) && output.stderr_lossy().contains("not a valid ref") {
            return Ok(None);
        }
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git show-ref",
        ));
    }
    let stdout = output.stdout_lossy();
    let Some(first_line) = stdout.lines().next() else {
        return Ok(None);
    };
    let Some((oid_str, _)) = first_line.trim_end_matches('\r').split_once(' ') else {
        return Ok(None);
    };
    let oid = oid_str.trim();
    if matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(oid.to_ascii_lowercase()))
    } else {
        Ok(None)
    }
}

/// 检查单个工作树对应的 per-worktree `git_dir` 是否正通过 HEAD、Rebase（含 Detached HEAD 阶段）或 Bisect 占用目标分支（RES-R1-P1-10）
fn worktree_git_dir_occupies_branch(wt_git_dir: &Path, full_ref: &str, short_name: &str) -> bool {
    if let Ok(head_raw) = fs::read_to_string(wt_git_dir.join("HEAD")) {
        if let Some(sym) = head_raw.trim().strip_prefix("ref:") {
            if sym.trim() == full_ref {
                return true;
            }
        }
    }
    for rel in ["rebase-merge/head-name", "rebase-apply/head-name"] {
        if let Ok(raw) = fs::read_to_string(wt_git_dir.join(rel)) {
            let val = raw.trim();
            if val == full_ref || val == short_name {
                return true;
            }
        }
    }
    if let Ok(raw) = fs::read_to_string(wt_git_dir.join("BISECT_START")) {
        let val = raw.trim();
        if val == short_name || val == full_ref {
            return true;
        }
    }
    false
}

/// 从 `git worktree list --porcelain` 输出中查找直接检出目标分支的工作树路径（供单测与历史调用方兼容）
#[cfg(test)]
pub(super) fn parse_worktree_porcelain_branch_owner(
    stdout: &str,
    full_ref: &str,
) -> Option<String> {
    parse_worktree_porcelain_entries(stdout, full_ref).0
}

/// 从 `git worktree list --porcelain` 输出中提取所有工作树路径，并在已检出目标分支时直接命中
fn parse_worktree_porcelain_entries(stdout: &str, full_ref: &str) -> (Option<String>, Vec<String>) {
    let mut owner: Option<String> = None;
    let mut all_worktrees: Vec<String> = Vec::new();
    let mut current_worktree: Option<String> = None;
    let mut current_branch: Option<&str> = None;
    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(wt) = current_worktree.take() {
                if current_branch == Some(full_ref) && owner.is_none() {
                    owner = Some(wt.clone());
                }
                all_worktrees.push(wt);
            }
            current_branch = None;
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            current_worktree = Some(path.to_string());
        } else if let Some(branch_ref) = line.strip_prefix("branch ") {
            current_branch = Some(branch_ref.trim());
        }
    }
    if let Some(wt) = current_worktree.take() {
        if current_branch == Some(full_ref) && owner.is_none() {
            owner = Some(wt.clone());
        }
        all_worktrees.push(wt);
    }
    (owner, all_worktrees)
}

/// 只读检查目标本地分支是否正被主工作树或任一 linked worktree 占用（涵盖检出、Detached 阶段 Rebase 与 Bisect，对齐 Git `branch.c` 保护，RES-R1-P1-10）
pub(super) async fn find_worktree_using_branch(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<String>, AppError> {
    let short_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("worktree"),
        OsString::from("list"),
        OsString::from("--porcelain"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git worktree list cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git worktree list",
        ));
    }
    let (direct_owner, all_worktrees) =
        parse_worktree_porcelain_entries(&output.stdout_lossy(), full_ref);
    if direct_owner.is_some() {
        return Ok(direct_owner);
    }

    // 扫描主仓 common_dir、全部 common_dir/worktrees/* 与各工作树 git_dir 的进行中操作（Rebase / Bisect Detached 态）
    let common_dir = ctx.common_dir.clone();
    let git_dir = ctx.git_dir.clone();
    let full_ref_owned = full_ref.to_string();
    let short_owned = short_name.to_string();
    let occupied = tokio::task::spawn_blocking(move || {
        if worktree_git_dir_occupies_branch(&common_dir, &full_ref_owned, &short_owned) {
            return Some(common_dir.to_string_lossy().into_owned());
        }
        if git_dir != common_dir
            && worktree_git_dir_occupies_branch(&git_dir, &full_ref_owned, &short_owned)
        {
            return Some(git_dir.to_string_lossy().into_owned());
        }
        let worktrees_meta_dir = common_dir.join("worktrees");
        if let Ok(entries) = fs::read_dir(&worktrees_meta_dir) {
            for entry in entries.flatten() {
                let wt_gd = entry.path();
                if worktree_git_dir_occupies_branch(&wt_gd, &full_ref_owned, &short_owned) {
                    let display = fs::read_to_string(wt_gd.join("gitdir"))
                        .ok()
                        .and_then(|s| {
                            let p = PathBuf::from(s.trim());
                            p.parent()
                                .map(|parent| parent.to_string_lossy().into_owned())
                        })
                        .unwrap_or_else(|| wt_gd.to_string_lossy().into_owned());
                    return Some(display);
                }
            }
        }
        for wt_str in all_worktrees {
            let wt_path = PathBuf::from(&wt_str);
            if let Ok(resolved) = state::resolve_git_paths(&wt_path) {
                if worktree_git_dir_occupies_branch(
                    &resolved.git_dir,
                    &full_ref_owned,
                    &short_owned,
                ) {
                    return Some(wt_str);
                }
            }
        }
        None
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining worktree branch occupation check: {err}"
        ))
    })?;

    Ok(occupied)
}

/// 只读读取指定本地分支（`refs/heads/<short>`）配置的上游跟踪完整引用名（避免短名 `@{upstream}` 与标签冲突）
pub(super) async fn read_branch_upstream_ref(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("for-each-ref"),
        OsString::from("--format=%(upstream)"),
        OsString::from(full_ref),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git for-each-ref cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git for-each-ref",
        ));
    }
    let trimmed = output.stdout_lossy().trim().to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

/// 只读检查 `ancestor_oid` 是否为 `descendant_rev` 的祖先提交（等价于 `git branch -d` 合并安全判定）
pub(super) async fn is_commit_ancestor(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    ancestor_oid: &str,
    descendant_rev: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("merge-base"),
        OsString::from("--is-ancestor"),
        OsString::from(ancestor_oid),
        OsString::from(descendant_rev),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git merge-base cancelled",
            None,
            None,
        ));
    }
    if output.success {
        return Ok(true);
    }
    if output.status_code == Some(1) {
        return Ok(false);
    }
    Err(classify_git_write_error(
        &output,
        &ctx.git_dir,
        &ctx.operation_id,
        "git merge-base --is-ancestor",
    ))
}

/// 可取消地将任意分支、标签、远端引用或提交 OID 解析为完整提交 OID（自动剥离附注标签，拒绝范围表达式与非提交对象）
pub(super) async fn resolve_commit_oid_cancellable(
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
        OsString::from("--quiet"),
        OsString::from(spec),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git rev-parse cancelled",
            None,
            None,
        ));
    }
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

/// 为分支检出类命令分配独立排他临时目录与 `trace2.jsonl` 路径（用于可靠检测 `post-checkout` Hook 失败）
pub(super) async fn create_branch_trace2_path(
    prefix: &str,
) -> Result<(ExclusiveTempDir, PathBuf), AppError> {
    let prefix_owned = prefix.to_string();
    tokio::task::spawn_blocking(move || -> Result<(ExclusiveTempDir, PathBuf), AppError> {
        let dir = ExclusiveTempDir::new(&prefix_owned).map_err(|err| {
            AppError::io_error(format!(
                "Failed creating temporary trace2 directory for branch operation: {err}"
            ))
        })?;
        let trace2_path = dir.path().join("trace2.jsonl");
        Ok((dir, trace2_path))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("Failed joining branch trace2 setup: {err}")))?
}

/// 解析 Git trace2 JSONL 事件流，严格判定顶层检出命令的 `post-checkout` Hook 是否以非零退出码失败
pub(super) fn trace2_post_checkout_hook_failure(raw: &[u8]) -> Option<Option<i32>> {
    let mut root_sid: Option<String> = None;
    let mut post_checkout_ids: HashSet<i64> = HashSet::new();
    let mut failed_exit: Option<Option<i32>> = None;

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
        if root_sid.as_deref() != Some(sid) {
            continue;
        }

        match event {
            "child_start" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                let child_class = val.get("child_class").and_then(serde_json::Value::as_str);
                let hook_name = val.get("hook_name").and_then(serde_json::Value::as_str);
                let argv: Vec<&str> = val
                    .get("argv")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();

                let argv_targets_post_checkout = argv.first().is_some_and(|first| {
                    let first_base = extract_path_basename(first);
                    first_base == "post-checkout"
                        || (is_shell_program_basename(first_base)
                            && argv
                                .get(1)
                                .is_some_and(|sec| extract_path_basename(sec) == "post-checkout"))
                });
                let is_post_checkout_hook = match child_class {
                    Some("hook") => {
                        hook_name == Some("post-checkout") || argv_targets_post_checkout
                    }
                    None => argv_targets_post_checkout,
                    Some(_) => false,
                };
                if is_post_checkout_hook {
                    post_checkout_ids.insert(child_id);
                }
            }
            "child_exit" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                if post_checkout_ids.contains(&child_id) {
                    if let Some(code_i64) = val.get("code").and_then(serde_json::Value::as_i64) {
                        if code_i64 != 0 {
                            failed_exit = Some(i32::try_from(code_i64).ok());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    failed_exit
}

/// 当检出命令返回非零但 `post_probe` 证实 HEAD 已切换到目标（且 trace2 或 HEAD 变化证实 `post-checkout` 失败）时，
/// 构造携带 `writeSucceeded: true`、`hookFailed: true`、`hookName: "post-checkout"` 的 `HookFailed` 错误
#[allow(clippy::too_many_arguments)]
pub(super) async fn classify_post_checkout_hook_failure_if_applicable(
    ctx: &WriteContext,
    output: &CommandOutput,
    trace2_path: &Path,
    op_label: &str,
    pre_head_kind: HeadKind,
    pre_head_branch: Option<&str>,
    pre_head_oid: Option<&str>,
    expected_head_branch: Option<&str>,
    expected_head_oid: &str,
) -> Option<AppError> {
    if output.cancelled || output.timed_out {
        return None;
    }
    let raw_stderr = output.stderr_lossy();
    if detect_external_lock_from_stderr(&raw_stderr, &ctx.git_dir).is_some() {
        return None;
    }

    let trace2_path_owned = trace2_path.to_path_buf();
    let trace2_hook_exit =
        tokio::task::spawn_blocking(move || match fs::read(&trace2_path_owned) {
            Ok(raw) => trace2_post_checkout_hook_failure(&raw),
            Err(_) => None,
        })
        .await
        .unwrap_or(None);

    let Ok(post_probe) =
        probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides).await
    else {
        return None;
    };
    let head_matches_target = match expected_head_branch {
        Some(exp_branch) => {
            post_probe.head_kind == HeadKind::Normal
                && post_probe.head_branch.as_deref() == Some(exp_branch)
                && post_probe.head_oid.as_deref() == Some(expected_head_oid)
        }
        None => {
            post_probe.head_kind == HeadKind::Detached
                && post_probe.head_oid.as_deref() == Some(expected_head_oid)
        }
    };
    if !head_matches_target {
        return None;
    }

    let head_changed = post_probe.head_kind != pre_head_kind
        || post_probe.head_branch.as_deref() != pre_head_branch
        || post_probe.head_oid.as_deref() != pre_head_oid;
    if trace2_hook_exit.is_none() && !head_changed {
        return None;
    }

    let raw_stdout = output.stdout_lossy();
    let clean_detail = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
    let exit_code = trace2_hook_exit.flatten().or(output.status_code);
    let msg = match &clean_detail {
        Some(detail) => {
            format!("{op_label} 已生效（HEAD 已切换），但 post-checkout Hook 执行失败：{detail}")
        }
        None => format!("{op_label} 已生效（HEAD 已切换），但 post-checkout Hook 返回非零退出码"),
    };
    Some(
        AppError::hook_failed(
            msg,
            exit_code,
            clean_detail.clone(),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "exitCode": exit_code,
            "stderr": clean_detail,
            "writeSucceeded": true,
            "hookFailed": true,
            "hookName": "post-checkout",
            "headChanged": head_changed,
            "headBranch": post_probe.head_branch,
            "headOid": post_probe.head_oid,
        })),
    )
}

/// 判定诊断输出是否属于本地脏工作区、未跟踪文件或忽略文件将被覆盖而触发的 Git 安全拒绝
pub(super) fn is_dirty_worktree_overwrite_diagnostic(lower_text: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "would be overwritten by checkout",
        "would be overwritten by switch",
        "would be overwritten by merge",
        "would be overwritten by rebase",
        "your local changes to the following files would be overwritten",
        "untracked working tree files would be overwritten",
        "ignored working tree files would be overwritten",
        "updating the following directories would lose untracked files",
        "please move or remove them before you switch",
        "please move or remove them before you merge",
        "please commit your changes or stash them",
        "cannot rebase: you have unstaged changes",
        "cannot rebase: your index contains uncommitted changes",
        "you need to resolve your current index first",
        "cannot switch branches while",
    ];
    PATTERNS.iter().any(|p| lower_text.contains(p))
}
