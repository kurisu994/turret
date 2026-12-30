//! F1 远端跟踪分支配置写入与写后强核验：写前预存配置拦截、显式上游配置与远端引用有效性核验（回滚委托 `branch_remote_rollback`）。

use super::branch_errors::classify_branch_write_error_with_common_dir;
use super::branch_ref_check::{
    probe_local_branch_ref_state_with_cancel, read_branch_upstream_ref_with_cancel,
    read_exact_ref_oid_with_cancel, resolve_commit_oid_with_cancel, LocalBranchRefState,
};
use super::branch_remote_rollback::{finalize_upstream_config_failure, FinalProbeState};
use super::branch_remote_track::ResolvedTrackableRemoteRef;
use super::write_errors::classify_git_write_error_with_common_dir;
use super::write_support::{
    build_readonly_aux_git_command, build_write_git_command_with_auth_and_envs, probe_state_async,
};
use super::{AUX_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::IndexFingerprint;
use crate::git::state::RepoStateProbe;
use crate::ipc::{AppError, HeadKind};
use crate::platform::AuthMode;
use crate::repo_manager::WriteContext;
use std::ffi::OsString;
#[cfg(test)]
use std::sync::Arc;

/// 测试专用配置写入间钩子（用于确定性复现首键写入后外部改写/失败或取消竞态）
#[cfg(test)]
pub(super) type TrackedConfigStepHook = Arc<dyn Fn() + Send + Sync>;

/// 按 `git config --get-all --null` 协议无损解析退出码为 0 时的原始输出字节（R3-P0-01）：
/// - 每条记录以单个 `0x00` 结尾，仅剥离末尾单个 `0x00` 后按 `0x00` 切分；
/// - 完整保留单个空值（`[0x00]` -> `[""]`）、双空值（`[0x00, 0x00]` -> `["", ""]`）及首尾空白，不做有损 `trim()`；
/// - 退出码 0 却为空输出或未以 `0x00` 结尾属于协议异常，返回 `Err`。
pub(super) fn parse_git_config_get_all_null_output(stdout: &[u8]) -> Result<Vec<String>, String> {
    let Some(stripped) = stdout.strip_suffix(&[0]) else {
        return Err(format!(
            "git config --get-all --null 退出码为 0 但输出不符合 NUL 终止协议（字节长度 {}）",
            stdout.len()
        ));
    };
    Ok(stripped
        .split(|&b| b == 0)
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect())
}

/// 纯只读读取本地仓库配置键 `branch.<branch_name>.<key>` 的全部值（支持多值与空值，不做有损裁剪，可指定独立取消令牌，R3-P0-01）
pub(super) async fn read_local_branch_config_all_values_with_cancel(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    key_suffix: &str,
    cancel: Option<&CancellationToken>,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let config_key = format!("branch.{branch_name}.{key_suffix}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--get-all"),
        OsString::from("--null"),
        OsString::from("--"),
        OsString::from(&config_key),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("git config --local --get-all {config_key} cancelled"),
            None,
            None,
        ));
    }
    if output.success {
        return parse_git_config_get_all_null_output(&output.stdout).map_err(|reason| {
            AppError::git_error(
                format!("{reason}（key={config_key}）"),
                output.status_code,
                Some(output.sanitized_stderr()),
                Some(ctx.operation_id.clone()),
                None,
                None,
            )
        });
    }
    if output.status_code == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() {
        return Ok(Vec::new());
    }
    Err(classify_git_write_error_with_common_dir(
        &output,
        &ctx.git_dir,
        Some(&ctx.common_dir),
        &ctx.operation_id,
        &format!("git config --local --get-all {config_key}"),
    ))
}

/// 写前检查本地配置中是否已存在残留/冲突的 `branch.<name>.remote` 或 `branch.<name>.merge`（R2-P0-01）：
/// - 覆盖单值、多值与目标冲突场景，只要本地已存在任一预存配置即写前拒绝，绝不覆盖或破坏用户原有配置。
pub(super) async fn ensure_no_preexisting_branch_tracking_config(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let existing_remotes = read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        "remote",
        ctx.cancel.as_ref(),
        extra_envs,
    )
    .await?;
    let existing_merges = read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        "merge",
        ctx.cancel.as_ref(),
        extra_envs,
    )
    .await?;

    if !existing_remotes.is_empty() || !existing_merges.is_empty() {
        let mut conflicts = Vec::new();
        if !existing_remotes.is_empty() {
            conflicts.push(format!(
                "branch.{branch_name}.remote（{} 条）",
                existing_remotes.len()
            ));
        }
        if !existing_merges.is_empty() {
            conflicts.push(format!(
                "branch.{branch_name}.merge（{} 条）",
                existing_merges.len()
            ));
        }
        return Err(AppError::invalid_input(format!(
            "本地仓库配置中已存在分支 '{branch_name}' 的残留或冲突上游配置（{}），为保护原有配置已拒绝创建跟踪分支，请先清理冲突配置或更换分支名",
            conflicts.join("、")
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "preexisting_branch_tracking_config",
            "branchName": branch_name,
            "existingRemoteCount": existing_remotes.len(),
            "existingMergeCount": existing_merges.len(),
        })));
    }
    Ok(())
}

/// 写入单个本地仓库配置键 `branch.<branch_name>.<key>`（仅 `--local`，独立 argv + `--` 隔断）
async fn set_local_branch_config_value(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    key_suffix: &str,
    value: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let config_key = format!("branch.{branch_name}.{key_suffix}");
    let args = [
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--"),
        OsString::from(&config_key),
        OsString::from(value),
    ];
    let cmd = build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &args,
        false,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    )?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("git config --local {config_key} cancelled"),
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_branch_write_error_with_common_dir(
            &output,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            &format!("git config --local {config_key}"),
            None,
        ));
    }
    Ok(())
}

/// 写后强核验纯判定结果（统一覆盖分支存在、配置残留、HEAD 变更与写后探针失败，R3-P1-04）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PostWriteVerificationOutcome {
    pub verified_ok: bool,
    pub partial_write: bool,
    pub state_unknown: bool,
    pub reason: &'static str,
}

/// 根据写后各项独立探针结果计算终态分类（供生产与纯函数单测共用，R3-P1-04）：
/// - 任意写后探针失败时，必为 `state_unknown = true`、`partial_write = true`；
/// - 任一核验项不匹配时，`partial_write` 同时综合「分支存在」或「本次写入的 remote/merge 配置仍残留」或「HEAD 发生变更」。
#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_post_write_tracking_verification(
    any_probe_failed: bool,
    oid_ok: bool,
    config_ok: bool,
    upstream_ok: bool,
    head_ok: bool,
    upstream_ref_valid: bool,
    branch_exists: bool,
    has_config_residue: bool,
    head_changed: bool,
) -> PostWriteVerificationOutcome {
    if !any_probe_failed && oid_ok && config_ok && upstream_ok && head_ok && upstream_ref_valid {
        return PostWriteVerificationOutcome {
            verified_ok: true,
            partial_write: false,
            state_unknown: false,
            reason: "verified_ok",
        };
    }
    let partial_write = any_probe_failed || branch_exists || has_config_residue || head_changed;
    let reason = if any_probe_failed {
        "post_write_tracking_verification_state_unknown"
    } else {
        "post_write_tracking_verification_failed"
    };
    PostWriteVerificationOutcome {
        verified_ok: false,
        partial_write,
        state_unknown: any_probe_failed,
        reason,
    }
}

/// 在按锁定 OID 创建本地分支后，显式写入 `branch.<name>.remote` 与 `branch.<name>.merge`，
/// 并执行写后强核验（分支 OID、config remote/merge、`%(upstream)`、HEAD 状态与远端目标引用有效性，R2-P1-02 / R3-P1-04）。
#[allow(clippy::too_many_arguments)]
pub(super) async fn configure_and_verify_tracked_branch(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    full_new_ref: &str,
    resolved: &ResolvedTrackableRemoteRef,
    checkout_after_create: bool,
    pre_probe: &RepoStateProbe,
    pre_index_fp: &IndexFingerprint,
    extra_envs: &[(OsString, OsString)],
    #[cfg(test)] after_remote_config_hook: Option<TrackedConfigStepHook>,
    #[cfg(test)] after_merge_config_hook: Option<TrackedConfigStepHook>,
) -> Result<(), AppError> {
    if let Err(remote_err) = set_local_branch_config_value(
        runner,
        ctx,
        branch_name,
        "remote",
        &resolved.remote_name,
        extra_envs,
    )
    .await
    {
        return Err(finalize_upstream_config_failure(
            runner,
            ctx,
            branch_name,
            full_new_ref,
            resolved,
            checkout_after_create,
            false,
            pre_probe,
            pre_index_fp,
            remote_err,
            extra_envs,
        )
        .await);
    }

    #[cfg(test)]
    if let Some(hook) = after_remote_config_hook {
        tokio::task::spawn_blocking(move || hook())
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining after_remote_config test hook: {err}"
                ))
            })?;
    }

    if let Err(merge_err) = set_local_branch_config_value(
        runner,
        ctx,
        branch_name,
        "merge",
        &resolved.merge_ref,
        extra_envs,
    )
    .await
    {
        return Err(finalize_upstream_config_failure(
            runner,
            ctx,
            branch_name,
            full_new_ref,
            resolved,
            checkout_after_create,
            true,
            pre_probe,
            pre_index_fp,
            merge_err,
            extra_envs,
        )
        .await);
    }

    #[cfg(test)]
    if let Some(hook) = after_merge_config_hook {
        tokio::task::spawn_blocking(move || hook())
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining after_merge_config test hook: {err}"
                ))
            })?;
    }

    // 写后强核验（R2-P1-02 / R3-P1-04）：全程使用独立未取消上下文，绝不以 `await?` 绕过终态分类；
    // 任意探针异常都记入 `probe_errors` 并纳入 `stateUnknown` / `partialWrite` 统一判定。
    let mut probe_errors: Vec<String> = Vec::new();

    let branch_state =
        match read_exact_ref_oid_with_cancel(runner, ctx, full_new_ref, None, extra_envs).await {
            Ok(Some(oid)) => FinalProbeState::ConfirmedPresent(oid),
            Ok(None) => FinalProbeState::ConfirmedAbsent,
            Err(err) => {
                probe_errors.push(format!("branch_oid_probe: {}", err.message));
                FinalProbeState::ProbeFailed(err.message)
            }
        };
    let remote_cfg_state = match read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        "remote",
        None,
        extra_envs,
    )
    .await
    {
        Ok(vals) if vals.is_empty() => FinalProbeState::ConfirmedAbsent,
        Ok(vals) => FinalProbeState::ConfirmedPresent(vals),
        Err(err) => {
            probe_errors.push(format!("remote_config_probe: {}", err.message));
            FinalProbeState::ProbeFailed(err.message)
        }
    };
    let merge_cfg_state = match read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        "merge",
        None,
        extra_envs,
    )
    .await
    {
        Ok(vals) if vals.is_empty() => FinalProbeState::ConfirmedAbsent,
        Ok(vals) => FinalProbeState::ConfirmedPresent(vals),
        Err(err) => {
            probe_errors.push(format!("merge_config_probe: {}", err.message));
            FinalProbeState::ProbeFailed(err.message)
        }
    };
    let upstream_state =
        match read_branch_upstream_ref_with_cancel(runner, ctx, full_new_ref, None, extra_envs)
            .await
        {
            Ok(val) => FinalProbeState::ConfirmedPresent(val),
            Err(err) => {
                probe_errors.push(format!("upstream_probe: {}", err.message));
                FinalProbeState::ProbeFailed(err.message)
            }
        };
    let post_probe_res =
        probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides).await;
    if let Err(err) = &post_probe_res {
        probe_errors.push(format!("head_probe: {}", err.message));
    }

    // R2-P1-02：再次核验目标远端引用本身在写后（含成功退出的 post-checkout Hook 之后）仍然有效且非符号引用
    let (upstream_ref_valid, upstream_ref_state_label, upstream_ref_detail) =
        match probe_local_branch_ref_state_with_cancel(
            runner,
            ctx,
            &resolved.full_remote_ref,
            None,
            extra_envs,
        )
        .await
        {
            Ok(LocalBranchRefState::Missing) => (
                false,
                "missing",
                format!("上游远端引用 '{}' 在写后已不存在", resolved.full_remote_ref),
            ),
            Ok(LocalBranchRefState::Symbolic(target)) => (
                false,
                "symbolic",
                format!(
                    "上游远端引用 '{}' 在写后已变为符号引用（指向 '{}'）",
                    resolved.full_remote_ref, target
                ),
            ),
            Ok(LocalBranchRefState::Direct(_)) => {
                match resolve_commit_oid_with_cancel(
                    runner,
                    ctx,
                    &resolved.full_remote_ref,
                    None,
                    extra_envs,
                )
                .await
                {
                    Ok(Some(_)) => (true, "direct_commit", String::new()),
                    Ok(None) => (
                        false,
                        "invalid_object",
                        format!(
                            "上游远端引用 '{}' 在写后无法解析为有效提交对象",
                            resolved.full_remote_ref
                        ),
                    ),
                    Err(err) => {
                        probe_errors.push(format!("upstream_commit_probe: {}", err.message));
                        (
                            false,
                            "probe_failed",
                            format!(
                                "上游远端引用 '{}' 提交解析探针失败：{}",
                                resolved.full_remote_ref, err.message
                            ),
                        )
                    }
                }
            }
            Err(err) => {
                probe_errors.push(format!("upstream_ref_state_probe: {}", err.message));
                (
                    false,
                    "probe_failed",
                    format!(
                        "上游远端引用 '{}' 状态探针失败：{}",
                        resolved.full_remote_ref, err.message
                    ),
                )
            }
        };

    let actual_branch_oid = match &branch_state {
        FinalProbeState::ConfirmedPresent(oid) => Some(oid.clone()),
        _ => None,
    };
    let branch_exists_opt: Option<bool> = match &branch_state {
        FinalProbeState::ConfirmedPresent(_) => Some(true),
        FinalProbeState::ConfirmedAbsent => Some(false),
        FinalProbeState::ProbeFailed(_) => None,
    };
    let actual_remote_vals: Option<&[String]> = match &remote_cfg_state {
        FinalProbeState::ConfirmedPresent(vals) => Some(vals.as_slice()),
        FinalProbeState::ConfirmedAbsent => Some(&[]),
        FinalProbeState::ProbeFailed(_) => None,
    };
    let actual_merge_vals: Option<&[String]> = match &merge_cfg_state {
        FinalProbeState::ConfirmedPresent(vals) => Some(vals.as_slice()),
        FinalProbeState::ConfirmedAbsent => Some(&[]),
        FinalProbeState::ProbeFailed(_) => None,
    };
    let actual_upstream = match &upstream_state {
        FinalProbeState::ConfirmedPresent(val) => val.clone(),
        _ => None,
    };

    let oid_ok = actual_branch_oid.as_deref() == Some(resolved.target_oid.as_str());
    let config_ok = actual_remote_vals
        .is_some_and(|vals| vals.len() == 1 && vals[0] == resolved.remote_name)
        && actual_merge_vals.is_some_and(|vals| vals.len() == 1 && vals[0] == resolved.merge_ref);
    let upstream_ok = matches!(
        &upstream_state,
        FinalProbeState::ConfirmedPresent(Some(up)) if up == &resolved.full_remote_ref
    );
    let head_ok = post_probe_res.as_ref().is_ok_and(|post_probe| {
        if checkout_after_create {
            post_probe.head_kind == HeadKind::Normal
                && post_probe.head_branch.as_deref() == Some(branch_name)
                && post_probe.head_oid.as_deref() == Some(resolved.target_oid.as_str())
        } else {
            post_probe.head_kind == pre_probe.head_kind
                && post_probe.head_branch == pre_probe.head_branch
                && post_probe.head_oid == pre_probe.head_oid
        }
    });
    let head_changed = post_probe_res.as_ref().is_ok_and(|post_probe| {
        post_probe.head_kind != pre_probe.head_kind
            || post_probe.head_branch != pre_probe.head_branch
            || post_probe.head_oid != pre_probe.head_oid
    });
    let has_config_residue = matches!(remote_cfg_state, FinalProbeState::ConfirmedPresent(_))
        || matches!(merge_cfg_state, FinalProbeState::ConfirmedPresent(_));
    let any_probe_failed = !probe_errors.is_empty();

    let verification = evaluate_post_write_tracking_verification(
        any_probe_failed,
        oid_ok,
        config_ok,
        upstream_ok,
        head_ok,
        upstream_ref_valid,
        branch_exists_opt.unwrap_or(false),
        has_config_residue,
        head_changed,
    );

    if !verification.verified_ok {
        let mut mismatches = Vec::new();
        if !oid_ok {
            mismatches.push(format!(
                "分支目标提交不一致（预期 {}，实际 {}）",
                resolved.target_oid,
                actual_branch_oid.as_deref().unwrap_or("<missing>")
            ));
        }
        if !config_ok || !upstream_ok {
            mismatches.push(format!(
                "上游跟踪关系不一致（预期 {} [remote={}, merge={}]，实际 {} [remote={:?}, merge={:?}]）",
                resolved.full_remote_ref,
                resolved.remote_name,
                resolved.merge_ref,
                actual_upstream.as_deref().unwrap_or("<none>"),
                actual_remote_vals,
                actual_merge_vals,
            ));
        }
        if !upstream_ref_valid {
            mismatches.push(upstream_ref_detail);
        }
        if !head_ok {
            match &post_probe_res {
                Ok(post_probe) => mismatches.push(format!(
                    "HEAD 状态与检出选项（checkoutAfterCreate={}）不一致（当前 {:?} / {:?} / {:?}）",
                    checkout_after_create,
                    post_probe.head_kind,
                    post_probe.head_branch,
                    post_probe.head_oid
                )),
                Err(err) => mismatches.push(format!("HEAD 状态探针失败：{}", err.message)),
            }
        }
        let message = if verification.state_unknown {
            format!(
                "本地跟踪分支 '{branch_name}' 写后核验发生探针异常导致部分状态未知（{}），请刷新后核对仓库状态",
                probe_errors.join("；")
            )
        } else {
            format!(
                "本地跟踪分支 '{branch_name}' 写后核验发现状态不一致（{}），请刷新后核对仓库状态",
                mismatches.join("；")
            )
        };
        let mut details = serde_json::json!({
            "reason": verification.reason,
            "writeSucceeded": verification.partial_write,
            "partialWrite": verification.partial_write,
            "stateUnknown": verification.state_unknown,
            "verificationFailed": true,
            "branchCreated": branch_exists_opt.unwrap_or(false),
            "branchExists": branch_exists_opt,
            "configResidue": has_config_residue,
            "headChanged": head_changed,
            "expectedOid": resolved.target_oid,
            "actualOid": actual_branch_oid,
            "expectedUpstream": resolved.full_remote_ref,
            "actualUpstream": actual_upstream,
            "upstreamRefValid": upstream_ref_valid,
            "upstreamRefState": upstream_ref_state_label,
            "expectedRemote": resolved.remote_name,
            "actualRemote": actual_remote_vals,
            "expectedMerge": resolved.merge_ref,
            "actualMerge": actual_merge_vals,
            "checkoutAfterCreate": checkout_after_create,
            "headKind": post_probe_res.as_ref().ok().map(|p| p.head_kind),
            "headBranch": post_probe_res.as_ref().ok().and_then(|p| p.head_branch.clone()),
            "headOid": post_probe_res.as_ref().ok().and_then(|p| p.head_oid.clone()),
        });
        if !probe_errors.is_empty() {
            if let Some(obj) = details.as_object_mut() {
                obj.insert("probeErrors".to_string(), serde_json::json!(probe_errors));
            }
        }
        return Err(AppError::stale_state(
            message,
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(details));
    }

    Ok(())
}
