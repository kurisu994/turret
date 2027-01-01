//! M1.2（Wave 4A：12D.1 / 12D.2 / 12E.1）Remotes 与 Tags Tauri IPC 命令核心实现
//!
//! 统一复用不可变 `RepoSessionToken` 绑定、取消令牌注册（含同步流式 `is_sync = true`）与交付前会话收口门禁。

use super::m12::{
    bind_session_and_register_operation, bind_session_and_register_operation_with_kind,
    ensure_active_readonly_session, finalize_m12_write_result_for_session, M12WriteDeliveryMeta,
};
use super::*;
use crate::ipc::{
    PrepareTagDeleteRemoteRequest, PrepareTagDeleteRemoteResponse, RemoteAddRequest,
    RemoteDeleteRequest, RemoteListRequest, RemoteListResponse, RemoteMutationResponse,
    RemotePruneRequest, RemotePruneResponse, RemoteRenameRequest, RemoteSetUrlRequest,
    SyncStreamFrame, TagCreateRequest, TagCreateResponse, TagDeleteLocalRequest,
    TagDeleteLocalResponse, TagDeleteRemoteRequest, TagDeleteRemoteResponse, TagListRequest,
    TagListResponse, TagPushRequest, TagPushResponse,
};

// ============================================================================
// 模块 A：Remotes 只读与读写命令实现（12D.1 / 12D.2）
// ============================================================================

/// 在指定 `AppState` 中纯只读列出当前仓库全部远端配置与关联分支（12D.2）
pub async fn repo_list_remotes_in_state(
    state: &crate::AppState,
    request: RemoteListRequest,
) -> Result<RemoteListResponse, AppError> {
    ipc::validate_remote_list_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = ensure_active_readonly_session(&handle, &request.repo_id, "查询远端列表")?;
    git::reader::list_remotes_for_session_with_env(
        &handle,
        &session_token,
        request,
        handle.env_state(),
    )
    .await
}

/// 在指定 `AppState` 中新增远端配置（12D.1）
pub async fn repo_remote_add_in_state(
    state: &crate::AppState,
    request: RemoteAddRequest,
) -> Result<RemoteMutationResponse, AppError> {
    ipc::validate_remote_add_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::remote_add_for_session(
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
            completed_action: "remote_add",
            op_label: "新增远端",
        },
        result,
        |resp| {
            serde_json::json!({
                "affectedRemoteName": resp.affected_remote_name,
            })
        },
    )
}

/// 在指定 `AppState` 中编辑远端 Fetch/Push URL 或恢复 Push URL 继承（12D.1）
pub async fn repo_remote_set_url_in_state(
    state: &crate::AppState,
    request: RemoteSetUrlRequest,
) -> Result<RemoteMutationResponse, AppError> {
    ipc::validate_remote_set_url_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::remote_set_url_for_session(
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
            completed_action: "remote_set_url",
            op_label: "编辑远端地址",
        },
        result,
        |resp| {
            serde_json::json!({
                "affectedRemoteName": resp.affected_remote_name,
            })
        },
    )
}

/// 在指定 `AppState` 中重命名远端并同步配置与追踪引用（12D.1）
pub async fn repo_remote_rename_in_state(
    state: &crate::AppState,
    request: RemoteRenameRequest,
) -> Result<RemoteMutationResponse, AppError> {
    ipc::validate_remote_rename_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::remote_rename_for_session(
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
            completed_action: "remote_rename",
            op_label: "重命名远端",
        },
        result,
        |resp| {
            serde_json::json!({
                "affectedRemoteName": resp.affected_remote_name,
                "previousRemoteName": resp.previous_remote_name,
                "affectedUpstreamBranches": resp.affected_upstream_branches,
            })
        },
    )
}

/// 在指定 `AppState` 中删除本地远端配置与追踪引用（12D.1）
pub async fn repo_remote_delete_in_state(
    state: &crate::AppState,
    request: RemoteDeleteRequest,
) -> Result<RemoteMutationResponse, AppError> {
    ipc::validate_remote_delete_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::remote_delete_for_session(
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
            completed_action: "remote_delete",
            op_label: "删除远端",
        },
        result,
        |resp| {
            serde_json::json!({
                "affectedRemoteName": resp.affected_remote_name,
                "removedTrackingBranches": resp.removed_tracking_branches,
                "affectedUpstreamBranches": resp.affected_upstream_branches,
            })
        },
    )
}

/// 在指定 `AppState` 中通过自定义回调执行指定远端 Prune（流式进度 + `operation.cancel:<operationId>` 取消，12D.1 / Q12）
pub async fn repo_remote_prune_with_sink_in_state<F>(
    state: &crate::AppState,
    request: RemotePruneRequest,
    on_frame: F,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_remote_prune_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) = bind_session_and_register_operation_with_kind(
        &handle,
        &request.operation_id,
        &request.repo_id,
        true,
    )?;
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::remote_prune_for_session_with_env(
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

/// 在共享 `AppState` 中通过自定义回调执行指定远端 Prune（12D.1）
pub async fn repo_remote_prune_with_sink<F>(
    request: RemotePruneRequest,
    on_frame: F,
) -> Result<RemotePruneResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    repo_remote_prune_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在指定 `AppState` 中通过 Tauri Channel 执行指定远端 Prune（12D.1）
pub async fn repo_remote_prune_in_state(
    state: &crate::AppState,
    request: RemotePruneRequest,
    on_event: tauri::ipc::Channel<SyncStreamFrame>,
) -> Result<RemotePruneResponse, AppError> {
    repo_remote_prune_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}

// ============================================================================
// 模块 B：Tags 只读、本地创建/删除与远端推送/删除命令实现（12D.2 / 12E.1）
// ============================================================================

/// 在指定 `AppState` 中纯只读列出当前仓库全部标签完整元数据（12D.2）
pub async fn repo_list_tags_in_state(
    state: &crate::AppState,
    request: TagListRequest,
) -> Result<TagListResponse, AppError> {
    ipc::validate_tag_list_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = ensure_active_readonly_session(&handle, &request.repo_id, "查询标签列表")?;
    git::reader::list_tags_for_session_with_env(
        &handle,
        &session_token,
        request,
        handle.env_state(),
    )
    .await
}

/// 在指定 `AppState` 中创建本地轻量、附注或签名附注标签（12E.1）
pub async fn repo_tag_create_in_state(
    state: &crate::AppState,
    request: TagCreateRequest,
) -> Result<TagCreateResponse, AppError> {
    ipc::validate_tag_create_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::tag_create_for_session(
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
            completed_action: "tag_create",
            op_label: "创建标签",
        },
        result,
        |resp| {
            serde_json::json!({
                "tagName": resp.created_tag_name,
                "objectOid": resp.created_tag.as_ref().map(|t| t.object_oid.as_str()),
                "targetOid": resp.created_tag.as_ref().map(|t| t.target_oid.as_str()),
                "kind": resp.created_tag.as_ref().map(|t| t.kind),
                "refreshFailed": resp.refresh_failed,
            })
        },
    )
}

/// 在指定 `AppState` 中删除本地标签（12E.1：绝不触碰远端或同名分支）
pub async fn repo_tag_delete_local_in_state(
    state: &crate::AppState,
    request: TagDeleteLocalRequest,
) -> Result<TagDeleteLocalResponse, AppError> {
    ipc::validate_tag_delete_local_request(&request)?;
    let op_id = request.operation_id.clone();
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)?;
    let result = git::cli_writer::tag_delete_local_for_session(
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
            completed_action: "tag_delete_local",
            op_label: "删除本地标签",
        },
        result,
        |resp| {
            serde_json::json!({
                "deletedTagName": resp.deleted_tag_name,
                "deletedObjectOid": resp.deleted_object_oid,
            })
        },
    )
}

/// 在指定 `AppState` 中通过自定义回调推送单个或全部本地标签到指定远端（12E.1）
pub async fn repo_tag_push_with_sink_in_state<F>(
    state: &crate::AppState,
    request: TagPushRequest,
    on_frame: F,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_tag_push_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) = bind_session_and_register_operation_with_kind(
        &handle,
        &request.operation_id,
        &request.repo_id,
        true,
    )?;
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::tag_push_for_session_with_env(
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

/// 在共享 `AppState` 中通过自定义回调推送单个或全部本地标签（12E.1）
pub async fn repo_tag_push_with_sink<F>(
    request: TagPushRequest,
    on_frame: F,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    repo_tag_push_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在指定 `AppState` 中通过 Tauri Channel 推送单个或全部本地标签（12E.1）
pub async fn repo_tag_push_in_state(
    state: &crate::AppState,
    request: TagPushRequest,
    on_event: tauri::ipc::Channel<SyncStreamFrame>,
) -> Result<TagPushResponse, AppError> {
    repo_tag_push_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}

/// 在指定 `AppState` 中纯只读准备删除指定远端标签所需的唯一推送端点与远端对象 OID（12E.1 / W4A-R2-P1-05 / W4A-R5-P1-06）
pub async fn repo_prepare_tag_delete_remote_in_state(
    state: &crate::AppState,
    request: PrepareTagDeleteRemoteRequest,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    ipc::validate_prepare_tag_delete_remote_request(&request)?;
    let op_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let handle = state.repo_manager.get_handle(&repo_id)?;
    let (session_token, cancel_token, _op_guard) = bind_session_and_register_operation_with_kind(
        &handle,
        &op_id,
        &repo_id,
        true,
    )?;
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::prepare_tag_delete_remote_for_session_with_env(
        &handle,
        &session_token,
        request,
        &extra_envs,
        Some(&cancel_token),
    )
    .await;
    finalize_prepare_tag_delete_remote_delivery(&handle, &session_token, &cancel_token, &op_id, result)
}

/// 交付 `prepare_tag_delete_remote` 响应前的最终同步门禁（复核取消令牌与原始会话令牌，杜绝已取消或关仓重开后交付成功结果，W4A-R5-P1-06）
fn finalize_prepare_tag_delete_remote_delivery(
    handle: &crate::repo_manager::RepoHandle,
    session_token: &crate::repo_manager::RepoSessionToken,
    cancel_token: &crate::env_fix::CancellationToken,
    operation_id: &str,
    result: Result<PrepareTagDeleteRemoteResponse, AppError>,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    let resp = result?;
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{}' (generation={}) 在准备删除远端标签交付前已关闭或被新会话取代",
                handle.repo_id(),
                session_token.session_generation(),
            ),
            Some(operation_id.to_string()),
            Some(cur_state),
            Some(cur_index),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "session_superseded_before_prepare_delivery",
            "repoId": handle.repo_id(),
            "operationId": operation_id,
        })));
    }
    if cancel_token.is_cancelled() {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "准备删除远端标签在交付前已取消",
            Some(cur_state),
            Some(cur_index),
        ));
    }
    Ok(resp)
}

/// 测试专用入口：经由完整命令注册链路并注入准备阶段最终异步核验钩子（不新增 IPC 命令，仅用于 W4A-R5-P1-06 回归测试）
#[cfg(test)]
pub(crate) async fn repo_prepare_tag_delete_remote_in_state_with_hooks(
    state: &crate::AppState,
    request: PrepareTagDeleteRemoteRequest,
    hooks: git::cli_writer::PrepareTagDeleteRemoteTestHooks,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    ipc::validate_prepare_tag_delete_remote_request(&request)?;
    let op_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let handle = state.repo_manager.get_handle(&repo_id)?;
    let (session_token, cancel_token, _op_guard) = bind_session_and_register_operation_with_kind(
        &handle,
        &op_id,
        &repo_id,
        true,
    )?;
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::prepare_tag_delete_remote_for_session_with_hooks(
        &handle,
        &session_token,
        request,
        &extra_envs,
        Some(&cancel_token),
        hooks,
    )
    .await;
    finalize_prepare_tag_delete_remote_delivery(&handle, &session_token, &cancel_token, &op_id, result)
}

/// 在指定 `AppState` 中通过自定义回调删除指定远端标签（12E.1）
pub async fn repo_tag_delete_remote_with_sink_in_state<F>(
    state: &crate::AppState,
    request: TagDeleteRemoteRequest,
    on_frame: F,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_tag_delete_remote_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let (session_token, cancel_token, _op_guard) = bind_session_and_register_operation_with_kind(
        &handle,
        &request.operation_id,
        &request.repo_id,
        true,
    )?;
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::tag_delete_remote_for_session_with_env(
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

/// 在共享 `AppState` 中通过自定义回调删除指定远端标签（12E.1）
pub async fn repo_tag_delete_remote_with_sink<F>(
    request: TagDeleteRemoteRequest,
    on_frame: F,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    repo_tag_delete_remote_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在指定 `AppState` 中通过 Tauri Channel 删除指定远端标签（12E.1）
pub async fn repo_tag_delete_remote_in_state(
    state: &crate::AppState,
    request: TagDeleteRemoteRequest,
    on_event: tauri::ipc::Channel<SyncStreamFrame>,
) -> Result<TagDeleteRemoteResponse, AppError> {
    repo_tag_delete_remote_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}
