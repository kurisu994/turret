//! 本地分支安全删除：校验引用类型与预期 OID、拒绝删除当前或占用分支并原子删除。

use super::branch_errors::{assemble_branch_response_in_write_lock, classify_branch_write_error};
use super::branch_ref_check::{
    find_worktree_using_branch, is_commit_ancestor, probe_local_branch_ref_state,
    read_branch_upstream_ref, resolve_commit_oid_cancellable, LocalBranchRefState,
};
use super::branch_validate::{
    capture_active_branch_session, normalize_local_branch_name, validate_branch_delete_request,
    verify_branch_name_with_git,
};
use super::write_errors::detect_external_lock_from_stderr;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    probe_state_async, verify_request_repo_id, verify_write_context_identity_async,
};
use super::{AUX_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::{AppError, BranchDeleteRequest, BranchOperationResponse};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;

/// 在单仓串行写队列内删除本地分支（C-R1-P0-02 & C-R2-P0-01）：
/// - 支持短名或完整本地引用 `refs/heads/<short>`，禁止删除当前 HEAD、任何 linked worktree 占用的分支以及本地符号引用（`refs/heads/*` symref）；
/// - `force == true` 必须提供完整合法 `expectedOid`，缺失/空值/非法长度直接拒绝，彻底移除无 OID 的 `git branch -D` 回退；
/// - 写入紧邻前复核引用类型仍为直接引用且 OID 一致，统一通过 `git update-ref --no-deref -d <full_ref> <target_oid>` 原子不解引用删除。
pub async fn branch_delete(
    handle: &RepoHandle,
    request: BranchDeleteRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    Box::pin(branch_delete_internal(handle, request, cancel, None)).await
}

#[cfg(test)]
type BranchDeleteBeforeExecHook = Box<dyn FnOnce() + Send + 'static>;

#[cfg(not(test))]
type BranchDeleteBeforeExecHook = Box<dyn FnOnce() + Send + 'static>;

pub(super) async fn branch_delete_internal(
    handle: &RepoHandle,
    request: BranchDeleteRequest,
    cancel: Option<&CancellationToken>,
    before_exec_hook: Option<BranchDeleteBeforeExecHook>,
) -> Result<BranchOperationResponse, AppError> {
    validate_branch_delete_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "删除分支")?;

    let branch_name = normalize_local_branch_name("name", &request.name)?;
    let force = request.force;
    let expected_oid = request
        .expected_oid
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());
    if force && expected_oid.is_none() {
        return Err(AppError::invalid_input(
            "强制删除本地分支必须提供完整合法的 expectedOid，禁止缺少目标提交校验执行强删",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "force_delete_requires_expected_oid",
            "field": "expectedOid",
        })));
    }
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let op_id_for_post = operation_id;

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            &session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git branch delete cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if probe.head_branch.as_deref() == Some(branch_name.as_str()) {
                    return Err(AppError::invalid_input(format!(
                        "禁止删除当前 HEAD 所在分支 '{branch_name}'，请先切换到其他分支"
                    )));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                verify_branch_name_with_git(&runner, &ctx, "name", &branch_name, &extra_envs)
                    .await?;

                let full_ref = state::full_local_branch_ref(&branch_name)?;
                // C-R2-P0-01：入口立即探测引用类型，默认拒绝本地符号引用进入普通分支删除，防止误删符号引用指向的目标分支
                let initial_ref_state =
                    probe_local_branch_ref_state(&runner, &ctx, &full_ref, &extra_envs).await?;
                let current_oid = match initial_ref_state {
                    LocalBranchRefState::Symbolic(target) => {
                        return Err(AppError::invalid_input(format!(
                            "本地引用 '{branch_name}' 是指向 '{target}' 的符号引用，已拒绝普通分支删除以防误删目标分支"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "symbolic_branch_ref_not_deletable",
                            "refName": full_ref,
                            "symbolicTarget": target,
                        })));
                    }
                    LocalBranchRefState::Direct(oid) => Some(oid),
                    LocalBranchRefState::Missing => None,
                };

                if let Some(worktree_path) =
                    find_worktree_using_branch(&runner, &ctx, &full_ref, &extra_envs).await?
                {
                    return Err(AppError::invalid_input(format!(
                        "本地分支 '{branch_name}' 当前正被工作树占用，请先在对应工作树切换其他分支后再删除"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "branch_checked_out_in_worktree",
                        "refName": full_ref,
                        "worktreePath": worktree_path,
                    })));
                }

                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                let target_oid = if let Some(exp_oid) = expected_oid {
                    if current_oid.as_deref() != Some(exp_oid.as_str()) {
                        return Err(AppError::stale_state(
                            format!(
                                "待删除分支 '{branch_name}' 的目标提交已发生变化，请刷新后重新确认再执行删除"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "branch_target_oid_changed",
                            "refName": full_ref,
                            "expectedOid": exp_oid,
                            "actualOid": current_oid,
                            "requiresReconfirmation": true,
                        })));
                    }
                    exp_oid
                } else {
                    // C-R1-P0-02：无 expectedOid 时仅允许非强删路径（force=false）
                    if force {
                        return Err(AppError::invalid_input(
                            "强制删除本地分支必须提供完整合法的 expectedOid，禁止缺少目标提交校验执行强删",
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "force_delete_requires_expected_oid",
                            "field": "expectedOid",
                        })));
                    }
                    let Some(oid) = current_oid else {
                        return Err(AppError::invalid_input(format!(
                            "本地分支 '{branch_name}' 不存在，无法删除"
                        )));
                    };
                    oid
                };

                if !force {
                    // RES-R1-P1-10：对齐原生 `git branch -d` 合并规则——优先以有效可解析 upstream 为合并基准，
                    // 仅当缺少有效 upstream 时才回退检查是否合入 HEAD（避免已合入 HEAD 但尚未推送到上游时误删）
                    let valid_upstream_oid = if let Some(upstream_ref) =
                        read_branch_upstream_ref(&runner, &ctx, &full_ref, &extra_envs).await?
                    {
                        resolve_commit_oid_cancellable(&runner, &ctx, &upstream_ref, &extra_envs)
                            .await?
                    } else {
                        None
                    };
                    let is_merged = if let Some(ref upstream_oid) = valid_upstream_oid {
                        is_commit_ancestor(&runner, &ctx, &target_oid, upstream_oid, &extra_envs)
                            .await?
                    } else if probe.head_oid.is_some() {
                        is_commit_ancestor(&runner, &ctx, &target_oid, "HEAD", &extra_envs).await?
                    } else {
                        false
                    };
                    if !is_merged {
                        let stderr_hint =
                            format!("error: The branch '{branch_name}' is not fully merged.");
                        return Err(AppError::git_error(
                            format!(
                                "本地分支 '{branch_name}' 尚未完全合并，已拒绝普通删除（如需强制删除请重新确认）"
                            ),
                            Some(1),
                            Some(stderr_hint.clone()),
                            Some(ctx.operation_id.clone()),
                            None,
                            None,
                        )
                        .with_sanitized_details(serde_json::json!({
                            "exitCode": 1,
                            "stderr": stderr_hint,
                            "reason": "branch_not_fully_merged",
                            "refName": full_ref,
                            "expectedOid": target_oid,
                        })));
                    }
                }

                // d04 撤销支持：删除分支前捕获目标 OID 及可选 `--local` upstream 配置
                let undo_pre = crate::undo_stack::capture_delete_branch_pre_state(
                    &ctx,
                    &branch_name,
                    &full_ref,
                    &target_oid,
                    ctx.cancel.as_ref(),
                )
                .await?;

                if let Some(hook) = before_exec_hook {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "Failed joining branch_delete before_exec_hook: {err}"
                        ))
                    })?;
                }

                // C-R2-P0-01：写入紧邻前二次复核引用类型与目标 OID，彻底阻断“预检通过后被并发替换为同 OID 符号引用”竞态
                match probe_local_branch_ref_state(&runner, &ctx, &full_ref, &extra_envs).await? {
                    LocalBranchRefState::Symbolic(target) => {
                        return Err(AppError::invalid_input(format!(
                            "写入前复核发现本地引用 '{branch_name}' 已变为指向 '{target}' 的符号引用，已中止删除以防误删目标分支"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "symbolic_branch_ref_not_deletable",
                            "refName": full_ref,
                            "symbolicTarget": target,
                        })));
                    }
                    LocalBranchRefState::Direct(actual_oid) if actual_oid == target_oid => {}
                    LocalBranchRefState::Direct(actual_oid) => {
                        return Err(AppError::stale_state(
                            format!(
                                "待删除分支 '{branch_name}' 的目标提交在写入前发生并发变更，已中止删除，请刷新后重新确认"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "branch_target_oid_changed",
                            "refName": full_ref,
                            "expectedOid": target_oid,
                            "actualOid": actual_oid,
                            "requiresReconfirmation": true,
                        })));
                    }
                    LocalBranchRefState::Missing => {
                        return Err(AppError::stale_state(
                            format!(
                                "待删除分支 '{branch_name}' 在写入前已不存在，请刷新后重新确认"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "branch_target_oid_changed",
                            "refName": full_ref,
                            "expectedOid": target_oid,
                            "actualOid": serde_json::Value::Null,
                            "requiresReconfirmation": true,
                        })));
                    }
                }

                // C-R2-P0-01：使用原子不解引用删除：`git update-ref --no-deref -d <full_ref> <target_oid>`，绝不跟随符号引用删除目标分支
                let args = [
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from("-d"),
                    OsString::from(&full_ref),
                    OsString::from(&target_oid),
                ];
                let cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    false,
                    AuthMode::BackgroundNonInteractive,
                    &extra_envs,
                )?;
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                    .await?;
                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git update-ref --no-deref -d cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    let raw_stderr = output.stderr_lossy();
                    if !output.timed_out
                        && detect_external_lock_from_stderr(&raw_stderr, &ctx.git_dir).is_none()
                    {
                        let latest_state =
                            probe_local_branch_ref_state(&runner, &ctx, &full_ref, &extra_envs)
                                .await
                                .ok();
                        if let Some(LocalBranchRefState::Symbolic(target)) = latest_state {
                            return Err(AppError::invalid_input(format!(
                                "本地引用 '{branch_name}' 为指向 '{target}' 的符号引用，已拒绝删除"
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "symbolic_branch_ref_not_deletable",
                                "refName": full_ref,
                                "symbolicTarget": target,
                            })));
                        }
                        let latest_oid = match latest_state {
                            Some(LocalBranchRefState::Direct(oid)) => Some(oid),
                            _ => None,
                        };
                        let lower_stderr = raw_stderr.to_ascii_lowercase();
                        if latest_oid.as_deref() != Some(target_oid.as_str())
                            || lower_stderr.contains("but expected")
                            || lower_stderr.contains("is at ")
                            || lower_stderr.contains("cannot lock ref")
                        {
                            return Err(AppError::stale_state(
                                format!(
                                    "待删除分支 '{branch_name}' 的目标提交在执行期间发生并发变更，已中止删除，请刷新后重新确认"
                                ),
                                Some(ctx.operation_id.clone()),
                                None,
                                None,
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "branch_target_oid_changed",
                                "refName": full_ref,
                                "expectedOid": target_oid,
                                "actualOid": latest_oid,
                                "requiresReconfirmation": true,
                            })));
                        }
                    }
                    return Err(classify_branch_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git update-ref --no-deref -d",
                        None,
                    ));
                }

                // 引用删除成功后 best-effort 清理该分支关联的本地配置段 `branch.<short>`（忽略不存在时的退出码）
                let cleanup_args = [
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("config"),
                    OsString::from("--local"),
                    OsString::from("--remove-section"),
                    OsString::from(format!("branch.{branch_name}")),
                ];
                if let Ok(cleanup_cmd) = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &cleanup_args,
                    false,
                    AuthMode::BackgroundNonInteractive,
                    &extra_envs,
                ) {
                    let _ = runner
                        .run_command(cleanup_cmd, None, Some(AUX_GIT_TIMEOUT))
                        .await;
                }
                let finalize_res = crate::undo_stack::finalize_delete_branch_undo_record(
                    handle, &ctx, undo_pre,
                )
                .await;
                let undo_outcome =
                    crate::undo_stack::capture::flatten_finalize_outcome("删除分支", finalize_res);
                Ok::<Result<Option<crate::undo_stack::types::UndoRecord>, String>, AppError>(
                    undo_outcome,
                )
            },
            move |undo_outcome, snapshot, rescan_err| async move {
                match assemble_branch_response_in_write_lock(
                    handle,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                )
                .await
                {
                    Ok((resp, snap)) => {
                        // P2-04：统一在写锁内 post_publish 阶段提交撤销记录，保证状态发布与入栈顺序一致
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle,
                            undo_outcome,
                        );
                        Ok((resp, snap))
                    }
                    Err(err) => {
                        // R2-13：删除分支写入已生效但写后刷新失败，必须使旧撤销栈失效以防陈旧栈顶误撤销
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle,
                            Err("删除分支已生效但写后刷新失败，已跳过撤销记录并清理过期撤销栈顶"
                                .to_string()),
                        );
                        Err(err)
                    }
                }
            },
        )
        .await?;

    Ok(outcome.value)
}
