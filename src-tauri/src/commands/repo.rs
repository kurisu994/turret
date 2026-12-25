use super::*;

/// 在指定 `AppState` 与调用方窗口上下文中打开本地 Git 仓库（P0-06 / P1-03 / P2-07）
pub async fn repo_open_in_state(
    state: &crate::AppState,
    path: String,
    caller_window_label: Option<&str>,
    app: Option<&tauri::AppHandle>,
) -> Result<RepoSnapshot, AppError> {
    state
        .open_repo_for_window_with_app(std::path::Path::new(&path), caller_window_label, app)
        .await
}

/// 打开本地 Git 仓库、自动注册并启动对应仓库的 `RepoWatcher` 监听器，返回初始快照
///
/// 注：Tauri 生产调用由 `tauri_commands::repo_open` 注入调用方 `WebviewWindow` 标签；
/// 此处保持单参数 Rust 签名以兼容无 Tauri 运行时的既有测试与冒烟调用方。
pub async fn repo_open(path: String) -> Result<RepoSnapshot, AppError> {
    let state = crate::AppState::shared();
    let app_opt = crate::lock_mutex(crate::shared_tauri_app_handle_lock()).clone();
    repo_open_in_state(&state, path, None, app_opt.as_ref()).await
}

/// 在指定 `AppState` 中关闭已打开仓库（P0-06 / P1-05）
pub async fn repo_close_in_state(
    state: &crate::AppState,
    repo_id: String,
) -> Result<bool, AppError> {
    state.close_repo(&repo_id).await
}

/// 在指定 `AppState` 中获取仓库最新只读状态快照（P0-06）
pub async fn repo_get_snapshot_in_state(
    state: &crate::AppState,
    repo_id: String,
) -> Result<RepoSnapshot, AppError> {
    state.repo_manager.get_snapshot(&repo_id, None).await
}

/// 在指定 `AppState` 中暂存指定相对路径列表并返回最新快照（P0-06）
pub async fn repo_stage_paths_in_state(
    state: &crate::AppState,
    request: StagePathsRequest,
) -> Result<RepoSnapshot, AppError> {
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_gen = handle.session_generation();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_gen),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    git::cli_writer::stage_paths(&handle, request, Some(&cancel_token)).await
}

/// 在指定 `AppState` 中取消暂存指定相对路径列表并返回最新快照（P0-06）
pub async fn repo_unstage_paths_in_state(
    state: &crate::AppState,
    request: UnstagePathsRequest,
) -> Result<RepoSnapshot, AppError> {
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_gen = handle.session_generation();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_gen),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    git::cli_writer::unstage_paths(&handle, request, Some(&cancel_token)).await
}

/// 在指定 `AppState` 中执行 Git 提交操作（P0-06）
pub async fn repo_commit_in_state(
    state: &crate::AppState,
    request: CommitRequest,
) -> Result<RepoSnapshot, AppError> {
    repo_commit_with_hook_sink_in_state(state, request, None).await
}

/// 在指定 `AppState` 中执行 `repo_commit` 并允许额外注入局部 `HookOutputSink`
pub async fn repo_commit_with_hook_sink_in_state(
    state: &crate::AppState,
    request: CommitRequest,
    extra_sink: Option<git::cli_writer::HookOutputSink>,
) -> Result<RepoSnapshot, AppError> {
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_gen = handle.session_generation();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_gen),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let sink = crate::build_commit_hook_sink(
        request.repo_id.clone(),
        request.operation_id.clone(),
        extra_sink,
    );
    git::cli_writer::commit(&handle, request, Some(sink), Some(&cancel_token))
        .await
        .map(|outcome| outcome.snapshot)
}

/// 执行 `repo_commit` 并允许额外注入局部 `HookOutputSink`（P0-06：按 `operation_id` 注册真实 `CancellationToken`）
pub async fn repo_commit_with_hook_sink(
    request: CommitRequest,
    extra_sink: Option<git::cli_writer::HookOutputSink>,
) -> Result<RepoSnapshot, AppError> {
    repo_commit_with_hook_sink_in_state(&crate::AppState::shared(), request, extra_sink).await
}

/// 在指定 `AppState` 中获取文件或提交结构化 Diff（P0-06）
pub async fn repo_get_diff_in_state(
    state: &crate::AppState,
    request: DiffRequest,
) -> Result<DiffResponse, AppError> {
    ipc::validate_commit_diff_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::reader::read_file_diff(&handle, request).await
}

/// 远程同步操作结束后仅当会话令牌仍为当前活跃会话且与目标 Watcher 代次一致时，通知对应仓库监听器同步定向 Git 元数据基线（R1-P1-11）
pub(crate) fn notify_watcher_after_sync(
    state: &crate::AppState,
    handle: &crate::repo_manager::RepoHandle,
    session_token: &crate::repo_manager::RepoSessionToken,
) {
    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        return;
    }
    if let Some(watcher) = state.watcher_registry.get_watcher(handle.repo_id()) {
        if watcher.session_generation() == session_token.session_generation()
            && !watcher.session_token().is_closed()
        {
            watcher.notify_raw_paths(vec![
                handle.git_dir().join("HEAD"),
                handle.git_dir().join("index"),
                handle.common_dir().join("packed-refs"),
                handle.common_dir().join("refs"),
            ]);
        }
    }
}
