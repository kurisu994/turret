//! M1.2（Wave 2A & Wave 3A）Tauri IPC 命令实现：
//! - Wave 2A：Hunk 局部写、文件 Discard 与追加 `.gitignore`
//! - Wave 3A：Stash 读写、History 动作（Revert / Reset，严禁 Cherry-pick）与独立安全 Force-Push（显式 lease）
//!
//! 统一保证：
//! - 捕获不可变 `RepoSessionToken`，注册取消令牌后立即二次复核会话活跃性，关闭关仓与注册之间遗漏取消的窗口（P1-09）；
//! - 经会话绑定写队列执行，取消或关仓立即中止；
//! - 文件 Discard 通过冻结的 `AppState::resolve_trash_target()` 显式注入隔离/系统废纸篓目标（P0-07）。

use super::*;
use crate::ipc::{
    AppendGitignoreRequest, AppendGitignoreResponse, ApplyHunkRequest, DiscardFilesRequest,
    DiscardFilesResponse, ForcePushWithLeaseRequest, PrepareDiscardFilesRequest,
    PrepareDiscardFilesResponse, ResetCommitRequest, ResetCommitResponse, RevertAbortRequest,
    RevertCommitRequest, RevertCommitResponse, RevertContinueRequest, StashApplyRequest,
    StashDetailRequest, StashDetailResponse, StashDropRequest, StashListRequest,
    StashListResponse, StashMutationResponse, StashPopRequest, StashSaveRequest,
    StashSaveResponse, SyncOperationResponse, SyncStreamFrame,
};

/// 捕获不可变仓库会话令牌并原子注册取消令牌，注册后立即复核会话活跃性以消除关仓与注册之间的竞态窗口（P1-09）
pub(super) fn bind_session_and_register_operation_with_kind(
    handle: &crate::repo_manager::RepoHandle,
    operation_id: &str,
    repo_id: &str,
    is_sync: bool,
) -> Result<
    (
        std::sync::Arc<crate::repo_manager::RepoSessionToken>,
        crate::env_fix::CancellationToken,
        ActiveOperationGuard,
    ),
    AppError,
> {
    let session_token = handle.session_token();
    if session_token.is_closed() || !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{repo_id}'（代次 {}）已关闭，已拒绝启动操作 '{operation_id}'",
                session_token.session_generation()
            ),
            Some(operation_id.to_string()),
            Some(cur_state),
            Some(cur_index),
        ));
    }
    let (cancel_token, registered) = if is_sync {
        crate::register_active_sync_operation_token_for_session(
            operation_id,
            repo_id,
            Some(session_token.session_generation()),
        )?
    } else {
        crate::register_active_operation_token_for_session(
            operation_id,
            repo_id,
            Some(session_token.session_generation()),
        )?
    };
    let op_guard = ActiveOperationGuard {
        operation_id: operation_id.to_string(),
        registered,
    };
    // 二次复核：若在捕获与注册之间发生了关仓，立刻主动触发取消并返回过期错误
    if session_token.is_closed() || !handle.is_session_token_current(&session_token) {
        cancel_token.cancel();
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{repo_id}'（代次 {}）在注册操作期间已关闭，已中止操作 '{operation_id}'",
                session_token.session_generation()
            ),
            Some(operation_id.to_string()),
            Some(cur_state),
            Some(cur_index),
        ));
    }
    Ok((session_token, cancel_token, op_guard))
}

pub(super) fn bind_session_and_register_operation(
    handle: &crate::repo_manager::RepoHandle,
    operation_id: &str,
    repo_id: &str,
) -> Result<
    (
        std::sync::Arc<crate::repo_manager::RepoSessionToken>,
        crate::env_fix::CancellationToken,
        ActiveOperationGuard,
    ),
    AppError,
> {
    bind_session_and_register_operation_with_kind(handle, operation_id, repo_id, false)
}

/// 校验只读请求的活跃仓库会话令牌
pub(super) fn ensure_active_readonly_session(
    handle: &crate::repo_manager::RepoHandle,
    repo_id: &str,
    op_label: &str,
) -> Result<std::sync::Arc<crate::repo_manager::RepoSessionToken>, AppError> {
    let session_token = handle.session_token();
    if session_token.is_closed() || !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{repo_id}'（代次 {}）已关闭，已拒绝执行{op_label}",
                session_token.session_generation()
            ),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }
    Ok(session_token)
}

/// 在指定 `AppState` 中执行单个 Hunk 的 Stage / Unstage / Discard 局部写入
pub async fn repo_apply_hunk_in_state(
    state: &crate::AppState,
    request: ApplyHunkRequest,
) -> Result<RepoSnapshot, AppError> {
    ipc::validate_apply_hunk_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    git::cli_writer::apply_hunk_for_session(&handle, &session_token, request, Some(&cancel_token))
        .await
}

/// 在指定 `AppState` 中只读按需准备文件 Discard 的确认锚点与绑定版本号（P1-R3-05 / P2-R3-02）：
/// 严格遵守活动会话校验，绝不修改工作区、Index 或废纸篓，也不依赖有容量上限的扫描指纹缓存。
pub async fn repo_prepare_discard_files_in_state(
    state: &crate::AppState,
    request: PrepareDiscardFilesRequest,
) -> Result<PrepareDiscardFilesResponse, AppError> {
    ipc::validate_prepare_discard_files_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    if session_token.is_closed() || !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{}'（代次 {}）已关闭，已拒绝准备 Discard 确认数据",
                request.repo_id,
                session_token.session_generation()
            ),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }
    git::cli_writer::prepare_discard_files_for_session(&handle, &session_token, request, None).await
}

/// 在指定 `AppState` 中执行工作区文件级 Discard（严格遵守冻结 `AppState::resolve_trash_target()`，禁止旁路覆盖目标，P0-07 / P1-N01）
pub async fn repo_discard_files_in_state(
    state: &crate::AppState,
    request: DiscardFilesRequest,
) -> Result<DiscardFilesResponse, AppError> {
    ipc::validate_discard_files_request(&request)?;
    let trash_target = state.resolve_trash_target()?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    git::cli_writer::discard_files_for_session_with_trash_target(
        &handle,
        &session_token,
        request,
        trash_target,
        Some(&cancel_token),
    )
    .await
}

/// 在指定 `AppState` 中向仓库根目录 `.gitignore` 安全追加忽略规则
pub async fn repo_append_gitignore_in_state(
    state: &crate::AppState,
    request: AppendGitignoreRequest,
) -> Result<AppendGitignoreResponse, AppError> {
    ipc::validate_append_gitignore_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    git::cli_writer::append_gitignore_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await
}

/// 在指定 `AppState` 中纯只读列出当前仓库全部 Stash 条目（12A.1，贯穿不可变会话令牌）
pub async fn repo_list_stashes_in_state(
    state: &crate::AppState,
    request: StashListRequest,
) -> Result<StashListResponse, AppError> {
    ipc::validate_stash_list_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = ensure_active_readonly_session(&handle, &request.repo_id, "查询 Stash 列表")?;
    git::reader::list_stashes_for_session_with_env(&handle, &session_token, request, handle.env_state())
        .await
}

/// 在指定 `AppState` 中按稳定 `expectedStashOid` 纯只读查询 Stash 详情与 Diff 预览（12A.1，贯穿不可变会话令牌）
pub async fn repo_get_stash_detail_in_state(
    state: &crate::AppState,
    request: StashDetailRequest,
) -> Result<StashDetailResponse, AppError> {
    ipc::validate_stash_detail_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = ensure_active_readonly_session(&handle, &request.repo_id, "查询 Stash 详情")?;
    git::reader::get_stash_detail_for_session_with_env(
        &handle,
        &session_token,
        request,
        handle.env_state(),
    )
    .await
}

/// 本地写操作交付收口元信息（将操作标识与展示标签聚合传递，保持签名精简）
pub(super) struct M12WriteDeliveryMeta<'a> {
    pub(super) operation_id: &'a str,
    pub(super) completed_action: &'a str,
    pub(super) op_label: &'a str,
}

/// 本地写操作统一收口门禁（W3A-R3-P1-05）：
/// 在向 IPC 调用方交付 `Ok(resp)` 前最终复核不可变 `RepoSessionToken`；
/// 若会话已关闭或已被新会话替换，则不通知 watcher、不返回过期成功快照，而是在 `StaleState` 详情中保留确定写入结论。
pub(super) fn finalize_m12_write_result_for_session<T>(
    state: &crate::AppState,
    handle: &crate::repo_manager::RepoHandle,
    session_token: &crate::repo_manager::RepoSessionToken,
    meta: M12WriteDeliveryMeta<'_>,
    result: Result<T, AppError>,
    extract_known_outcome: impl FnOnce(&T) -> serde_json::Value,
) -> Result<T, AppError> {
    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        return match result {
            Ok(resp) => {
                let (cur_state, cur_index) = handle.current_versions();
                let known_outcome = extract_known_outcome(&resp);
                Err(AppError::stale_state(
                    format!(
                        "{}已执行，但仓库会话 '{}'（代次 {}）在交付响应前已关闭，已拒绝返回过期仓库快照；禁止自动重试",
                        meta.op_label,
                        handle.repo_id(),
                        session_token.session_generation()
                    ),
                    Some(meta.operation_id.to_string()),
                    Some(cur_state),
                    Some(cur_index),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "session_closed_after_write_completed",
                    "sessionClosed": true,
                    "staleSessionToken": true,
                    "sessionGeneration": session_token.session_generation(),
                    "writeCompleted": true,
                    "completedAction": meta.completed_action,
                    "autoRetryAllowed": false,
                    "knownOutcome": known_outcome,
                })))
            }
            Err(err) => Err(err),
        };
    }
    notify_watcher_after_sync(state, handle, session_token);
    result
}

/// 在指定 `AppState` 中于单仓串行写队列内创建 Stash（12B.2）
pub async fn repo_stash_save_in_state(
    state: &crate::AppState,
    request: StashSaveRequest,
) -> Result<StashSaveResponse, AppError> {
    ipc::validate_stash_save_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::stash_save_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "stash_save",
            op_label: "创建 Stash",
        },
        result,
        |resp| {
            serde_json::json!({
                "createdStashOid": resp.created_stash_oid,
                "identityUncertain": resp.identity_uncertain,
            })
        },
    )
}

/// 在指定 `AppState` 中按稳定 `expectedStashOid` 应用 Stash（成功后保留原条目，12B.2）
pub async fn repo_stash_apply_in_state(
    state: &crate::AppState,
    request: StashApplyRequest,
) -> Result<StashMutationResponse, AppError> {
    ipc::validate_stash_apply_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::stash_apply_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "stash_apply",
            op_label: "应用 Stash",
        },
        result,
        |resp| {
            serde_json::json!({
                "targetStashOid": resp.target_stash_oid,
                "hasConflicts": resp.has_conflicts,
                "stashPreserved": resp.stash_preserved,
                "stashDropped": resp.stash_dropped,
                "dropStatus": resp.drop_status,
                "preservationUncertain": resp.preservation_uncertain,
            })
        },
    )
}

/// 在指定 `AppState` 中按稳定 `expectedStashOid` 弹出 Stash（仅干净成功后移除该精确条目，12B.2）
pub async fn repo_stash_pop_in_state(
    state: &crate::AppState,
    request: StashPopRequest,
) -> Result<StashMutationResponse, AppError> {
    ipc::validate_stash_pop_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::stash_pop_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "stash_pop",
            op_label: "弹出 Stash",
        },
        result,
        |resp| {
            serde_json::json!({
                "targetStashOid": resp.target_stash_oid,
                "hasConflicts": resp.has_conflicts,
                "stashPreserved": resp.stash_preserved,
                "stashDropped": resp.stash_dropped,
                "dropStatus": resp.drop_status,
                "preservationUncertain": resp.preservation_uncertain,
                "dropError": resp.drop_error,
            })
        },
    )
}

/// 在指定 `AppState` 中按稳定 `expectedStashOid` 精准删除对应 Stash（12B.2）
pub async fn repo_stash_drop_in_state(
    state: &crate::AppState,
    request: StashDropRequest,
) -> Result<StashMutationResponse, AppError> {
    ipc::validate_stash_drop_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::stash_drop_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "stash_drop",
            op_label: "删除 Stash",
        },
        result,
        |resp| {
            serde_json::json!({
                "targetStashOid": resp.target_stash_oid,
                "stashPreserved": resp.stash_preserved,
                "stashDropped": resp.stash_dropped,
                "dropStatus": resp.drop_status,
            })
        },
    )
}

/// 在指定 `AppState` 中对指定历史提交执行 Revert（12C.1）
pub async fn repo_revert_commit_in_state(
    state: &crate::AppState,
    request: RevertCommitRequest,
) -> Result<RevertCommitResponse, AppError> {
    ipc::validate_revert_commit_request(&request)?;
    let op_id = request.operation_id.clone();
    let target_commit_oid = request.target_commit_oid.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::revert_commit_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "revert_commit",
            op_label: "提交 Revert",
        },
        result,
        |resp| {
            serde_json::json!({
                "targetCommitOid": target_commit_oid,
                "createdCommitOid": resp.created_commit_oid,
                "hasConflicts": resp.has_conflicts,
                "operationKind": resp.snapshot.operation_kind,
            })
        },
    )
}

/// 在指定 `AppState` 中继续进行中的 Revert（12C.1）
pub async fn repo_revert_continue_in_state(
    state: &crate::AppState,
    request: RevertContinueRequest,
) -> Result<RevertCommitResponse, AppError> {
    ipc::validate_revert_continue_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::revert_continue_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "revert_continue",
            op_label: "继续 Revert",
        },
        result,
        |resp| {
            serde_json::json!({
                "createdCommitOid": resp.created_commit_oid,
                "hasConflicts": resp.has_conflicts,
                "operationKind": resp.snapshot.operation_kind,
            })
        },
    )
}

/// 在指定 `AppState` 中中止进行中的 Revert（12C.1）
pub async fn repo_revert_abort_in_state(
    state: &crate::AppState,
    request: RevertAbortRequest,
) -> Result<RevertCommitResponse, AppError> {
    ipc::validate_revert_abort_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::revert_abort_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "revert_abort",
            op_label: "中止 Revert",
        },
        result,
        |resp| {
            serde_json::json!({
                "hasConflicts": resp.has_conflicts,
                "operationKind": resp.snapshot.operation_kind,
            })
        },
    )
}

/// 在指定 `AppState` 中按 Soft / Mixed / Hard 模式重置当前分支至目标提交（12C.1）
pub async fn repo_reset_commit_in_state(
    state: &crate::AppState,
    request: ResetCommitRequest,
) -> Result<ResetCommitResponse, AppError> {
    ipc::validate_reset_commit_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::reset_commit_for_session(
        &handle,
        &session_token,
        request,
        Some(&cancel_token),
    )
    .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "reset_commit",
            op_label: "提交 Reset",
        },
        result,
        |resp| {
            serde_json::json!({
                "mode": resp.mode,
                "previousHeadOid": resp.previous_head_oid,
                "newHeadOid": resp.new_head_oid,
            })
        },
    )
}

/// 在指定 `AppState` 中执行显式预期 OID 租约安全强推核心入口（流式推送 `SyncStreamFrame`，支持 `operation.cancel:<operationId>` 取消，12C.1）
pub async fn repo_force_push_with_lease_with_sink_in_state<F>(
    state: &crate::AppState,
    request: ForcePushWithLeaseRequest,
    on_frame: F,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_force_push_with_lease_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) = bind_session_and_register_operation_with_kind(
        &handle,
        &request.operation_id,
        &request.repo_id,
        true,
    )?;
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::force_push_with_lease_for_session_with_env(
        &handle,
        &session_token,
        request,
        on_frame,
        &extra_envs,
        Some(&cancel_token),
    )
    .await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在共享 `AppState` 中通过自定义回调执行显式租约安全强推（12C.1）
pub async fn repo_force_push_with_lease_with_sink<F>(
    request: ForcePushWithLeaseRequest,
    on_frame: F,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    repo_force_push_with_lease_with_sink_in_state(&crate::AppState::shared(), request, on_frame)
        .await
}

/// 在指定 `AppState` 中通过 Tauri Channel 执行显式租约安全强推（12C.1）
pub async fn repo_force_push_with_lease_in_state(
    state: &crate::AppState,
    request: ForcePushWithLeaseRequest,
    on_event: tauri::ipc::Channel<SyncStreamFrame>,
) -> Result<SyncOperationResponse, AppError> {
    repo_force_push_with_lease_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}
