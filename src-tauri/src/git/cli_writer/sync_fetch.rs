//! Fetch 公共入口与带环境变量执行。

use super::sync_command::build_sync_git_command;
use super::sync_error::{assemble_sync_diagnostic_output, classify_sync_error};
use super::sync_exec::run_sync_git_command;
use super::sync_progress::SyncFrameEmitter;
use super::sync_registry::{CancelBridgeGuard, SyncSessionRegistrationGuard, SyncTerminalOutcome};
use super::sync_remote::validate_sync_remote_name_final;
use super::sync_response::{assemble_sync_response_in_write_lock, finalize_sync_error};
use super::write_support::{
    check_cancelled, ensure_no_external_index_lock, merge_git_env_overrides,
    verify_request_repo_id, verify_write_context_identity_async,
};
use super::SYNC_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::{
    validate_fetch_request, AppError, FetchRequest, SyncOperationResponse, SyncStreamFrame,
};
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;
use std::sync::Arc;

/// 在单仓串行写队列内执行远端 Fetch（不修改工作区与 HEAD，流式解析 stderr 推送进度与前台认证等待帧，同写锁内组装快照与引用）
pub async fn fetch_remote<F>(
    handle: &RepoHandle,
    request: FetchRequest,
    on_frame: F,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    fetch_remote_with_env(handle, request, on_frame, &[], None).await
}

/// 支持注入受控测试环境变量与外部取消令牌的远端 Fetch 入口（与生产 `fetch_remote` 共用全部策略与写队列）
pub async fn fetch_remote_with_env<F>(
    handle: &RepoHandle,
    request: FetchRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    validate_fetch_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let session_token = handle.session_token();
    if !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库 '{}' 的会话已关闭或过期，拒绝执行远程 Fetch",
                request.repo_id
            ),
            Some(request.operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let operation_id = request.operation_id.trim().to_string();
    let repo_id = request.repo_id.clone();
    let remote_name = request.remote_name.clone();
    let prune = request.prune;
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
        Some(&session_token),
        &reg_cancel,
        session_guard.bridge_disarmed_flag(),
    );
    let emitter = Arc::new(SyncFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || reg_cancel.is_cancelled() {
        let (cur_state, cur_index) = handle.current_versions();
        let err = AppError::cancelled(
            Some(operation_id),
            "git fetch cancelled before execution",
            Some(cur_state),
            Some(cur_index),
        );
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    emitter.emit_progress(
        "Fetching",
        None,
        Some("Fetching remote references".to_string()),
    );

    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), None);
    let emitter_for_write = Arc::clone(&emitter);
    let emitter_for_post = Arc::clone(&emitter);
    let reg_cancel_for_write = reg_cancel.clone();
    let finalizer_for_write = session_guard.finalizer();
    let finalizer_for_post = session_guard.finalizer();
    let op_id_for_post = operation_id.clone();
    let session_token_for_post = Arc::clone(&session_token);

    let write_res = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            &session_token,
            Some(&reg_cancel),
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git fetch cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let mut args = vec![OsString::from("fetch"), OsString::from("--progress")];
                if prune {
                    args.push(OsString::from("--prune"));
                }
                if let Some(ref remote) = remote_name {
                    let clean_remote = validate_sync_remote_name_final(remote)?;
                    args.push(OsString::from("--"));
                    args.push(OsString::from(clean_remote));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &args,
                    auth_mode,
                    false,
                    &extra_envs_owned,
                )?;
                let exec = run_sync_git_command(
                    &ctx.env_state,
                    cmd,
                    emitter_for_write,
                    auth_mode,
                    &reg_cancel_for_write,
                    SYNC_GIT_TIMEOUT,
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
                        "git fetch",
                    ));
                }

                let diagnostic_output = assemble_sync_diagnostic_output(
                    &exec.output.stderr_lossy(),
                    &exec.output.stdout_lossy(),
                );
                // 写入已成功完成，立即原子切入不可逆 Finalizing 阶段
                finalizer_for_write.mark_finalizing();
                Ok(diagnostic_output)
            },
            move |diagnostic_output, snapshot, rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                let assembled = assemble_sync_response_in_write_lock(
                    handle,
                    &session_token_for_post,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                    false,
                    false,
                    diagnostic_output,
                    &emitter_for_post,
                )
                .await?;
                Ok(assembled)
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
