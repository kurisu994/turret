//! Push 公共入口与带环境变量执行。

use super::commit_oid::assemble_sanitized_hook_failure_detail;
use super::sync_command::build_sync_git_command;
use super::sync_error::{
    assemble_sync_diagnostic_output, classify_sync_error, parse_push_porcelain_non_fast_forward,
    trace2_pre_push_hook_failed,
};
use super::sync_exec::run_sync_git_command;
use super::sync_progress::SyncFrameEmitter;
use super::sync_ref_guard::{
    build_safe_push_git_args, verify_local_branch_exists_for_push, verify_sync_branch_name_with_git,
};
use super::sync_registry::{CancelBridgeGuard, SyncSessionRegistrationGuard, SyncTerminalOutcome};
use super::sync_remote::{
    read_git_config_value_for_sync, resolve_push_remote_for_sync, validate_sync_remote_name_final,
};
use super::sync_response::{assemble_sync_response_in_write_lock, finalize_sync_error};
use super::write_support::{
    check_cancelled, ensure_no_external_index_lock, merge_git_env_overrides, path_for_git_env,
    probe_state_async, verify_request_repo_id, verify_write_context_identity_async,
};
use super::SYNC_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::{
    validate_plain_branch_name, validate_push_request, AppError, HeadKind, PushRequest,
    SyncOperationResponse, SyncStreamFrame,
};
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;
use std::sync::Arc;

/// Push 写队列内部执行结果（区分普通推送成功与结构化非快进拒推，绝不自动升级为强推）
struct PushExecOutcome {
    pub(super) rejected_non_fast_forward: bool,
    pub(super) diagnostic_output: String,
}

/// 在单仓串行写队列内执行远端 Push（支持普通 Push、`set_upstream`、无上游 `publish`；
/// 统一使用完整 `refs/heads/<src>:refs/heads/<dst>` 映射与 `--porcelain` 结构化状态解析，
/// 禁用镜像/强推继承配置，严禁在非快进拒推时自动升级为强推，完整遵循本地/全局 Hooks 与签名配置）
pub async fn push_remote<F>(
    handle: &RepoHandle,
    request: PushRequest,
    on_frame: F,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    push_remote_with_env(handle, request, on_frame, &[], None).await
}

/// 支持注入受控测试环境变量与外部取消令牌的远端 Push 入口
pub async fn push_remote_with_env<F>(
    handle: &RepoHandle,
    request: PushRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    validate_push_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let session_token = handle.session_token();
    if !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库 '{}' 的会话已关闭或过期，拒绝执行远程 Push",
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
    let branch_name = request.branch_name.clone();
    let set_upstream = request.set_upstream;
    let publish = request.publish;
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
            "git push cancelled before execution",
            Some(cur_state),
            Some(cur_index),
        );
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    let initial_msg = if publish {
        "Publishing branch to remote"
    } else {
        "Pushing commits to remote"
    };
    emitter.emit_progress("Pushing", None, Some(initial_msg.to_string()));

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
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git push cancelled")?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let pre_probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if pre_probe.head_kind == HeadKind::Unborn || pre_probe.head_oid.is_none() {
                    return Err(AppError::invalid_input(
                        "Cannot push an unborn repository with no commits",
                    ));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let need_upstream = set_upstream || publish;

                // 1. 确定最终本地源分支短名（普通 Push 与 Publish 均显式锁定单分支，绝不退回隐式全局/镜像推送）
                let src_branch = if let Some(ref b) = branch_name {
                    b.clone()
                } else if let Some(current_branch) = pre_probe.head_branch.clone() {
                    current_branch
                } else {
                    return Err(AppError::invalid_input(
                        "Cannot push or publish from a detached HEAD without explicit branch_name",
                    ));
                };

                // 2. R1-P1-05：按 `branch.<name>.pushRemote` -> `remote.pushDefault` -> `branch.<name>.remote` -> `origin` 独立解析推送远端
                let effective_remote = if let Some(ref r) = remote_name {
                    validate_sync_remote_name_final(r)?
                } else {
                    resolve_push_remote_for_sync(
                        &runner,
                        &ctx,
                        Some(src_branch.as_str()),
                        &extra_envs_owned,
                    )
                    .await?
                };

                // 3. 确定最终远端目标分支短名（Publish / set_upstream / 显式 branch_name 固定同名；
                //    普通无参 Push 在 `push.default=upstream/tracking` 且推送远端等于上游远端时遵循 `branch.<src>.merge`）
                let dst_branch = if need_upstream || branch_name.is_some() {
                    src_branch.clone()
                } else {
                    let configured_branch_remote = read_git_config_value_for_sync(
                        &runner,
                        &ctx,
                        &format!("branch.{src_branch}.remote"),
                        &extra_envs_owned,
                    )
                    .await?;
                    if configured_branch_remote.as_deref() == Some(effective_remote.as_str()) {
                        let push_default = read_git_config_value_for_sync(
                            &runner,
                            &ctx,
                            "push.default",
                            &extra_envs_owned,
                        )
                        .await?;
                        let follow_upstream_merge = push_default.as_deref().is_some_and(|v| {
                            v.eq_ignore_ascii_case("upstream") || v.eq_ignore_ascii_case("tracking")
                        });
                        if follow_upstream_merge {
                            let merge_ref = read_git_config_value_for_sync(
                                &runner,
                                &ctx,
                                &format!("branch.{src_branch}.merge"),
                                &extra_envs_owned,
                            )
                            .await?;
                            merge_ref
                                .as_deref()
                                .and_then(|r| r.strip_prefix("refs/heads/"))
                                .filter(|short| {
                                    validate_plain_branch_name("branchName", short, true).is_ok()
                                })
                                .map(ToString::to_string)
                                .unwrap_or_else(|| src_branch.clone())
                        } else {
                            src_branch.clone()
                        }
                    } else {
                        src_branch.clone()
                    }
                };

                // 4. R1-P0-01：在最终确定源分支、目标分支与远端后统一校验（含 git check-ref-format 与本地源分支存在性）
                verify_sync_branch_name_with_git(
                    &runner,
                    &ctx,
                    &src_branch,
                    true,
                    &extra_envs_owned,
                )
                .await?;
                if dst_branch != src_branch {
                    verify_sync_branch_name_with_git(
                        &runner,
                        &ctx,
                        &dst_branch,
                        true,
                        &extra_envs_owned,
                    )
                    .await?;
                }
                verify_local_branch_exists_for_push(&runner, &ctx, &src_branch, &extra_envs_owned)
                    .await?;

                // 对含 '=' 的极端远端名无法用 `-c remote.<name>.mirror=false` 覆盖，先只读检查 mirror 配置
                if effective_remote.contains('=') {
                    let mirror_val = read_git_config_value_for_sync(
                        &runner,
                        &ctx,
                        &format!("remote.{effective_remote}.mirror"),
                        &extra_envs_owned,
                    )
                    .await?;
                    if mirror_val
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
                    {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{effective_remote}' 配置了 mirror=true，普通推送路径禁止镜像覆盖推送"
                        )));
                    }
                }

                // 5. 构造完整非强推显式映射 `refs/heads/<src>:refs/heads/<dst>` 与 `--porcelain` 参数
                let (args, expected_dst_ref) = build_safe_push_git_args(
                    &effective_remote,
                    &src_branch,
                    &dst_branch,
                    need_upstream,
                )?;

                let mut cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &args,
                    auth_mode,
                    false,
                    &extra_envs_owned,
                )?;
                // 11C b06：记录 trace2 事件，用于可验证地识别本地 pre-push Hook 拒绝
                let push_trace2_guard = tokio::task::spawn_blocking(|| {
                    ExclusiveTempDir::new("turret-push-trace2").ok()
                })
                .await
                .ok()
                .flatten();
                let push_trace2_path = push_trace2_guard
                    .as_ref()
                    .map(|dir| dir.path().join("trace2.jsonl"));
                if let Some(trace2_path) = push_trace2_path.as_ref() {
                    cmd.env("GIT_TRACE2_EVENT", path_for_git_env(trace2_path));
                }
                let exec = run_sync_git_command(
                    &ctx.env_state,
                    cmd,
                    emitter_for_write,
                    auth_mode,
                    &reg_cancel_for_write,
                    SYNC_GIT_TIMEOUT,
                )
                .await?;

                let raw_stderr = exec.output.stderr_lossy();
                let raw_stdout = exec.output.stdout_lossy();
                let diagnostic_output = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);

                if exec.cleanup_outcome.is_unconfirmed()
                    || exec.output.cancelled
                    || exec.output.timed_out
                {
                    return Err(classify_sync_error(
                        &exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git push",
                    ));
                }

                if !exec.output.success {
                    // R1-P2-06：严格依据 `git push --porcelain` 结构化 stdout 核对目标引用与 `[rejected] (non-fast-forward|fetch first)`
                    if parse_push_porcelain_non_fast_forward(&raw_stdout, &expected_dst_ref) {
                        finalizer_for_write.mark_finalizing();
                        return Ok(PushExecOutcome {
                            rejected_non_fast_forward: true,
                            diagnostic_output,
                        });
                    }
                    // 11C b06：trace2 证实本地 pre-push Hook 非零退出时归类为 HookFailed，并脱敏诊断
                    if let Some(trace2_path) = push_trace2_path.as_ref() {
                        let raw_trace2 = tokio::fs::read(trace2_path).await.unwrap_or_default();
                        if trace2_pre_push_hook_failed(&raw_trace2) {
                            let detail =
                                assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
                            let msg = match &detail {
                                Some(d) => format!("Git hook rejected git push: {d}"),
                                None => "Git hook rejected git push".to_string(),
                            };
                            return Err(AppError::hook_failed(
                                msg,
                                exec.output.status_code,
                                detail,
                                Some(ctx.operation_id.clone()),
                                None,
                                None,
                            ));
                        }
                    }
                    return Err(classify_sync_error(
                        &exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git push",
                    ));
                }

                finalizer_for_write.mark_finalizing();
                Ok(PushExecOutcome {
                    rejected_non_fast_forward: false,
                    diagnostic_output,
                })
            },
            move |push_exec, snapshot, rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                let assembled = assemble_sync_response_in_write_lock(
                    handle,
                    &session_token_for_post,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                    push_exec.rejected_non_fast_forward,
                    false,
                    push_exec.diagnostic_output,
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

// ============================================================================
// M1.1（11C.1）本地分支写操作：新建、重命名、删除、检出、显式合并、显式变基
// ============================================================================
