//! Remotes 网络 Prune 写操作（12D.1 / Q12，对应 c08）：
//! - 写锁内强校验 `expectedConfigFingerprint`（W4A-R1-P1-01）；
//! - 写锁内解析该远端全部有效 fetch refspec，仅允许可证明清理范围完全属于目标远端专属追踪分支的配置，
//!   遇标签映射（如 `refs/tags/*:refs/tags/*`）、跨远端映射或嵌套远端重叠一律拒绝（W4A-R1-P0-01）；
//! - 临写前零 `.await` 复核全源配置快照未漂移，完整接入 `SyncStreamFrame` 流式进度与取消监管；
//! - 写后元数据复读失败绝不以空集求差误报全部清理，明确置 `prunedTrackingBranchesUnknown = true` 与 `refreshFailed = true`（W4A-R1-P1-07）。

use super::remotes_guard::{
    read_remote_tracking_refs_in_write_lock, verify_remote_config_fingerprint,
    verify_remote_fetch_refspecs_safe_for_prune,
};
use super::sync_command::build_sync_git_command;
use super::sync_error::{assemble_sync_diagnostic_output, classify_sync_error};
use super::sync_exec::run_sync_git_command_with_pre_spawn;
use super::sync_force_push_target::capture_effective_config_lock_snapshot;
use super::sync_progress::SyncFrameEmitter;
use super::sync_registry::{CancelBridgeGuard, SyncSessionRegistrationGuard, SyncTerminalOutcome};
use super::sync_response::{assemble_sync_response_in_write_lock, finalize_sync_error};
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, ensure_active_wave3a_session, verify_handle_live_identity_async,
    verify_handle_live_identity_sync,
};
use super::write_support::{
    check_cancelled, ensure_no_external_index_lock, merge_git_env_overrides, verify_request_repo_id,
};
use super::SYNC_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{
    read_detailed_remotes_snapshot_readonly_for_binding, read_remotes_snapshot_readonly_for_binding,
    GitRepoBinding,
};
use crate::ipc::{
    sanitize_diagnostic, validate_remote_prune_request, AppError, RemoteEntry, RemotePruneRequest,
    RemotePruneResponse, SyncStreamFrame,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteOpRequest};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::Arc;

/// 测试专用确定性钩子（用于在 Prune 写后元数据复读前制造受控故障，复现 W4A-R1-P1-07）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct RemotePruneTestHooks {
    pub before_post_write_metadata_read: Option<Box<dyn FnOnce() + Send>>,
    pub inject_post_write_metadata_read_error: Option<String>,
}

#[cfg(not(test))]
#[derive(Default)]
struct RemotePruneTestHooks {}

/// Prune 主写完成后传递给 post_publish 的结构化内部结果
struct RemotePruneWriteOutcome {
    diagnostic_output: String,
    pruned_tracking_branches: Vec<String>,
    pruned_tracking_branches_unknown: bool,
    after_remotes: Vec<RemoteEntry>,
    metadata_refresh_err: Option<String>,
}

/// 清理指定远端失效追踪分支（便捷入口，默认捕获当前活跃会话令牌）
pub async fn remote_prune<F>(
    handle: &RepoHandle,
    request: RemotePruneRequest,
    on_frame: F,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    remote_prune_for_session_with_env(handle, &session_token, request, on_frame, &[], None).await
}

/// 支持注入测试环境变量与外部取消令牌的远端 Prune 入口
pub async fn remote_prune_with_env<F>(
    handle: &RepoHandle,
    request: RemotePruneRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    remote_prune_for_session_with_env(
        handle,
        &session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
    )
    .await
}

/// 测试专用入口：支持在 Prune 写后复读前注入受控故障
#[cfg(test)]
pub(crate) async fn remote_prune_for_session_with_hooks<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemotePruneRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: RemotePruneTestHooks,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    remote_prune_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        hooks,
    )
    .await
}

/// 在不可变会话令牌与单仓同步写队列约束下执行 `git remote prune -- <name>`（12D.1 / Q12）
pub async fn remote_prune_for_session_with_env<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemotePruneRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    remote_prune_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        RemotePruneTestHooks::default(),
    )
    .await
}

async fn remote_prune_internal<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemotePruneRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: RemotePruneTestHooks,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    validate_remote_prune_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "清理远端失效追踪分支",
    )?;

    let operation_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let remote_name = request.name.clone();
    let expected_config_fingerprint = request.expected_config_fingerprint.clone();
    let auth_mode = request.auth_mode;
    let expected_state_version = request.expected_state_version;
    let extra_envs_owned = merge_git_env_overrides(handle.git_env_overrides(), extra_envs);

    let (mut session_guard, reg_cancel, pre_cancelled) = SyncSessionRegistrationGuard::register(
        &operation_id,
        &repo_id,
        session_token.session_generation(),
        cancel,
    )?;
    let mut bridge_guard = CancelBridgeGuard::link(
        cancel,
        Some(session_token),
        &reg_cancel,
        session_guard.bridge_disarmed_flag(),
    );
    let emitter = Arc::new(SyncFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || reg_cancel.is_cancelled() {
        let (cur_state, cur_index) = handle.current_versions();
        let err = AppError::cancelled(
            Some(operation_id),
            "远端 Prune 在执行前已取消",
            Some(cur_state),
            Some(cur_index),
        );
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    emitter.emit_progress(
        "Pruning",
        None,
        Some(format!("正在清理远端 '{remote_name}' 的失效追踪分支")),
    );

    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), None);
    let emitter_for_write = Arc::clone(&emitter);
    let emitter_for_post = Arc::clone(&emitter);
    let reg_cancel_for_write = reg_cancel.clone();
    let finalizer_for_write = session_guard.finalizer();
    let finalizer_for_post = session_guard.finalizer();
    let op_id_for_post = operation_id.clone();
    let remote_name_for_post = remote_name.clone();
    let session_token_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let hook_before_post_read = hooks.before_post_write_metadata_read;
    #[cfg(test)]
    let injected_post_read_err = hooks.inject_post_write_metadata_read_error;
    #[cfg(not(test))]
    let _ = hooks;

    let write_res = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            Some(&reg_cancel),
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "远端 Prune 已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "清理远端失效追踪分支",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                // 先采集全源配置锁定快照，确保校验通过后至子进程启动前任何配置改动都会被 pre-spawn 阻断
                let config_lock =
                    capture_effective_config_lock_snapshot(&runner, &ctx, &extra_envs_owned)
                        .await?;

                let binding = GitRepoBinding::from_write_context(&ctx);
                let detailed =
                    read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await?;
                let Some(target_remote) =
                    detailed.remotes.iter().find(|r| r.entry.name == remote_name)
                else {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{remote_name}' 不存在，无法执行 Prune"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_not_found",
                        "remoteName": remote_name,
                    })));
                };

                // W4A-R1-P1-01：配置与影响范围指纹强校验
                verify_remote_config_fingerprint(
                    &ctx,
                    &remote_name,
                    &target_remote.entry.config_fingerprint,
                    &expected_config_fingerprint,
                )?;

                // W4A-R1-P0-01 / W4A-R4-P0-01：写锁内解析全部有效 fetch refspec，严格证明清理范围仅属目标远端追踪分支（兼容 files 与 reftable）
                let (_before_all_direct, before_symrefs) =
                    read_remote_tracking_refs_in_write_lock(&runner, &ctx, &extra_envs_owned)
                        .await?;
                verify_remote_fetch_refspecs_safe_for_prune(
                    &runner,
                    &ctx,
                    &detailed,
                    &remote_name,
                    &before_symrefs,
                    &extra_envs_owned,
                )
                .await?;

                let before_tracking: BTreeSet<String> = target_remote
                    .entry
                    .tracking_branches
                    .iter()
                    .cloned()
                    .collect();

                // Q12 红线：固定仅调用 `git remote prune -- <name>`，绝不传 `--prune-tags` 或作用于其他远端
                let args = [
                    OsString::from("remote"),
                    OsString::from("prune"),
                    OsString::from("--"),
                    OsString::from(&remote_name),
                ];
                let cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &args,
                    auth_mode,
                    true,
                    &extra_envs_owned,
                )?;
                let exec = run_sync_git_command_with_pre_spawn(
                    &ctx.env_state,
                    cmd,
                    emitter_for_write,
                    auth_mode,
                    &reg_cancel_for_write,
                    SYNC_GIT_TIMEOUT,
                    || {
                        check_cancelled(
                            Some(&reg_cancel_for_write),
                            &ctx.operation_id,
                            "远端 Prune 已取消",
                        )?;
                        verify_handle_live_identity_sync(handle_ref, &ctx)?;
                        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                        config_lock.verify_unchanged_sync(
                            &ctx.operation_id,
                            ctx.base_state_version,
                            ctx.base_index_version,
                        )?;
                        acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "远端 Prune")
                    },
                )
                .await?;

                if exec.cleanup_outcome.is_unconfirmed()
                    || exec.output.cancelled
                    || !exec.output.success
                {
                    return Err(classify_sync_error(
                        &exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git remote prune",
                    ));
                }

                let diagnostic_output = assemble_sync_diagnostic_output(
                    &exec.output.stderr_lossy(),
                    &exec.output.stdout_lossy(),
                );

                #[cfg(test)]
                if let Some(h) = hook_before_post_read {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 remote_prune 写后复读前测试钩子失败: {err}"
                        ))
                    })?;
                }

                // W4A-R1-P1-07：绝不使用 unwrap_or_default() 把读取失败伪装成全部清理；
                // 失败时明确返回 pruned_tracking_branches = []、pruned_tracking_branches_unknown = true 与 refresh_failed = true
                #[cfg(test)]
                let post_read_res = if let Some(err_msg) = injected_post_read_err {
                    Err(AppError::io_error(err_msg))
                } else {
                    read_remotes_snapshot_readonly_for_binding(&runner, &binding).await
                };
                #[cfg(not(test))]
                let post_read_res =
                    read_remotes_snapshot_readonly_for_binding(&runner, &binding).await;
                let (
                    after_remotes,
                    pruned_tracking_branches,
                    pruned_tracking_branches_unknown,
                    metadata_refresh_err,
                ) = match post_read_res {
                    Ok(after_list) => {
                        if let Some(after_remote) =
                            after_list.iter().find(|r| r.name == remote_name)
                        {
                            let after_tracking: BTreeSet<String> =
                                after_remote.tracking_branches.iter().cloned().collect();
                            let pruned: Vec<String> = before_tracking
                                .difference(&after_tracking)
                                .cloned()
                                .collect();
                            (after_list, pruned, false, None)
                        } else {
                            (
                                after_list,
                                Vec::new(),
                                true,
                                Some(format!(
                                    "远端 Prune 已执行，但写后未能在最新远端列表中找到 '{remote_name}'，清理明细未知"
                                )),
                            )
                        }
                    }
                    Err(err) => {
                        let clean = sanitize_diagnostic(&err.message);
                        let msg = if clean.trim().is_empty() {
                            "远端 Prune 已成功执行，但写后复读远端元数据失败，实际清理明细未知"
                                .to_string()
                        } else {
                            format!(
                                "远端 Prune 已成功执行，但写后复读远端元数据失败，实际清理明细未知：{clean}"
                            )
                        };
                        (Vec::new(), Vec::new(), true, Some(msg))
                    }
                };

                finalizer_for_write.mark_finalizing();
                Ok(RemotePruneWriteOutcome {
                    diagnostic_output,
                    pruned_tracking_branches,
                    pruned_tracking_branches_unknown,
                    after_remotes,
                    metadata_refresh_err,
                })
            },
            move |prune_out: RemotePruneWriteOutcome, snapshot, rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                let (sync_resp, aligned_snapshot) = assemble_sync_response_in_write_lock(
                    handle,
                    &session_token_for_post,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                    false,
                    false,
                    prune_out.diagnostic_output,
                    &emitter_for_post,
                )
                .await?;

                let combined_refresh_failed =
                    sync_resp.refresh_failed || prune_out.metadata_refresh_err.is_some();
                let combined_refresh_error =
                    match (sync_resp.refresh_error, prune_out.metadata_refresh_err) {
                        (Some(a), Some(b)) => Some(format!("{a}；{b}")),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };

                let resp = RemotePruneResponse {
                    operation_id: sync_resp.operation_id,
                    remote_name: remote_name_for_post,
                    snapshot: sync_resp.snapshot,
                    refs: sync_resp.refs,
                    remotes: prune_out.after_remotes,
                    pruned_tracking_branches: prune_out.pruned_tracking_branches,
                    pruned_tracking_branches_unknown: prune_out.pruned_tracking_branches_unknown,
                    diagnostic_output: sync_resp.diagnostic_output,
                    refresh_failed: combined_refresh_failed,
                    refresh_error: combined_refresh_error,
                };
                Ok((resp, aligned_snapshot))
            },
        )
        .await;

    bridge_guard.disarm();
    match write_res {
        Ok(outcome) => {
            session_guard.finish(SyncTerminalOutcome::Completed);
            Ok(outcome.value)
        }
        Err(err) => Err(finalize_sync_error(err, &emitter, &mut session_guard)),
    }
}
