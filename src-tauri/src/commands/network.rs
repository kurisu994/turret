use super::*;

/// 在指定 `AppState` 中执行远端 Fetch 核心入口（支持自定义流式帧回调，经单仓写队列与版本门禁串行执行，结束后按会话代次通知监听器）
pub async fn repo_fetch_with_sink_in_state<F>(
    state: &crate::AppState,
    request: ipc::FetchRequest,
    on_frame: F,
) -> Result<ipc::SyncOperationResponse, ipc::AppError>
where
    F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_fetch_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_sync_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::fetch_remote_with_env(
        &handle,
        request,
        on_frame,
        &extra_envs,
        Some(&cancel_token),
    )
    .await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 执行远端 Fetch 核心入口（在共享 `AppState` 中运行并向自定义回调推送 `SyncStreamFrame`）
pub async fn repo_fetch_with_sink<F>(
    request: ipc::FetchRequest,
    on_frame: F,
) -> Result<ipc::SyncOperationResponse, ipc::AppError>
where
    F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
{
    repo_fetch_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在指定 `AppState` 中通过 Tauri Channel 执行远端 Fetch
pub async fn repo_fetch_in_state(
    state: &crate::AppState,
    request: ipc::FetchRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_fetch_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}

/// 在指定 `AppState` 中执行远端 Pull 核心入口（支持 Merge / Rebase 策略、冲突接管与流式进度回调，结束后按会话代次通知监听器）
pub async fn repo_pull_with_sink_in_state<F>(
    state: &crate::AppState,
    request: ipc::PullRequest,
    on_frame: F,
) -> Result<ipc::SyncOperationResponse, ipc::AppError>
where
    F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_pull_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_sync_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::pull_remote_with_env(
        &handle,
        request,
        on_frame,
        &extra_envs,
        Some(&cancel_token),
    )
    .await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 执行远端 Pull 核心入口（在共享 `AppState` 中运行并向自定义回调推送 `SyncStreamFrame`）
pub async fn repo_pull_with_sink<F>(
    request: ipc::PullRequest,
    on_frame: F,
) -> Result<ipc::SyncOperationResponse, ipc::AppError>
where
    F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
{
    repo_pull_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在指定 `AppState` 中通过 Tauri Channel 执行远端 Pull
pub async fn repo_pull_in_state(
    state: &crate::AppState,
    request: ipc::PullRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_pull_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}

/// 在指定 `AppState` 中执行远端 Push 核心入口（支持普通 Push / `setUpstream` / 无上游 `publish` 与非快进拒推识别，结束后按会话代次通知监听器）
pub async fn repo_push_with_sink_in_state<F>(
    state: &crate::AppState,
    request: ipc::PushRequest,
    on_frame: F,
) -> Result<ipc::SyncOperationResponse, ipc::AppError>
where
    F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_push_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_sync_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let extra_envs = handle.git_env_overrides();
    let result = git::cli_writer::push_remote_with_env(
        &handle,
        request,
        on_frame,
        &extra_envs,
        Some(&cancel_token),
    )
    .await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 执行远端 Push 核心入口（在共享 `AppState` 中运行并向自定义回调推送 `SyncStreamFrame`）
pub async fn repo_push_with_sink<F>(
    request: ipc::PushRequest,
    on_frame: F,
) -> Result<ipc::SyncOperationResponse, ipc::AppError>
where
    F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
{
    repo_push_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在指定 `AppState` 中通过 Tauri Channel 执行远端 Push
pub async fn repo_push_in_state(
    state: &crate::AppState,
    request: ipc::PushRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_push_with_sink_in_state(state, request, move |frame| {
        let _ = on_event.send(frame);
    })
    .await
}
