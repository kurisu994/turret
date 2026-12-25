use super::*;

/// 在指定 `AppState` 中通过受控测试钩子与流式帧回调执行完整克隆命令层（与生产 `repo_clone_with_sink_for_window_in_state` 共用全部登记与门控逻辑）
#[doc(hidden)]
pub async fn repo_clone_with_test_hooks_for_window_in_state<F>(
    state: &crate::AppState,
    window_label: Option<&str>,
    request: ipc::CloneRepoRequest,
    on_frame: F,
    hooks: git::cli_writer::CloneTestHooks,
) -> Result<ipc::CloneRepoResponse, ipc::AppError>
where
    F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
{
    ipc::validate_clone_request(&request)?;
    let _window_clone_guard =
        crate::WindowCloneOperationGuard::register(window_label, &request.operation_id);

    let user_on_frame = Arc::new(on_frame);
    let forward_on_frame = Arc::clone(&user_on_frame);
    let pending_completed_frame: Arc<StdMutex<Option<ipc::CloneStreamFrame>>> =
        Arc::new(StdMutex::new(None));
    let pending_completed_cb = Arc::clone(&pending_completed_frame);

    let response = git::cli_writer::clone_repo_with_test_hooks(
        state.repo_manager.as_ref(),
        request,
        move |frame| {
            if matches!(frame, ipc::CloneStreamFrame::Completed { .. }) {
                *crate::lock_mutex(&pending_completed_cb) = Some(frame);
            } else {
                forward_on_frame(frame);
            }
        },
        hooks,
    )
    .await?;

    if response.terminal_kind == ipc::CloneTerminalKind::Completed {
        if let Some(ref repo_id) = response.repo_id {
            if let Ok(handle) = state.repo_manager.get_handle(repo_id) {
                let _ = state.repo_manager.record_recent_repo_async(&handle).await;
                let _ = crate::ensure_watcher_started_for_handle(state, &handle);
            }
        }
    }

    if let Some(completed_frame) = crate::lock_mutex(&pending_completed_frame).take() {
        user_on_frame(completed_frame);
    }

    Ok(response)
}

/// 在指定 `AppState` 中通过受控测试钩子与流式帧回调执行克隆（供 11I 端到端链路贯通正式命令层登记）
#[doc(hidden)]
pub async fn repo_clone_with_test_hooks_in_state<F>(
    state: &crate::AppState,
    request: ipc::CloneRepoRequest,
    on_frame: F,
    hooks: git::cli_writer::CloneTestHooks,
) -> Result<ipc::CloneRepoResponse, ipc::AppError>
where
    F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
{
    repo_clone_with_test_hooks_for_window_in_state(state, None, request, on_frame, hooks).await
}

/// 在指定 `AppState` 中绑定可选窗口标签执行克隆核心入口：
/// - 登记窗口与在途 Clone 归属，窗口异常销毁时自动取消并回收半成品；
/// - 拦截流式 `Completed` 帧，确保后端先完成 `record_recent_repo_async` 与监听器挂载后再发送 `Completed` 帧，杜绝前端刷新读到旧书签快照。
pub async fn repo_clone_with_sink_for_window_in_state<F>(
    state: &crate::AppState,
    window_label: Option<&str>,
    request: ipc::CloneRepoRequest,
    on_frame: F,
) -> Result<ipc::CloneRepoResponse, ipc::AppError>
where
    F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
{
    repo_clone_with_test_hooks_for_window_in_state(
        state,
        window_label,
        request,
        on_frame,
        git::cli_writer::CloneTestHooks::default(),
    )
    .await
}

/// 在指定 `AppState` 中克隆远端 Git 仓库核心入口（接受自定义流式帧回调，P0-06 / P2-07）
pub async fn repo_clone_with_sink_in_state<F>(
    state: &crate::AppState,
    request: ipc::CloneRepoRequest,
    on_frame: F,
) -> Result<ipc::CloneRepoResponse, ipc::AppError>
where
    F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
{
    repo_clone_with_sink_for_window_in_state(state, None, request, on_frame).await
}

/// 克隆远端 Git 仓库核心入口（接受自定义流式帧回调，供 `repo_clone` 命令与既有调用方共用）
pub async fn repo_clone_with_sink<F>(
    request: ipc::CloneRepoRequest,
    on_frame: F,
) -> Result<ipc::CloneRepoResponse, ipc::AppError>
where
    F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
{
    repo_clone_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
}

/// 在任意线程（含 Windows stderr 读取 `std::thread` 等非 Tokio 线程）安全投递在途 Clone 断连取消任务并支持可选完成确认通知，绝不触发 `tokio::spawn` panic
pub(crate) fn dispatch_clone_disconnect_cancel_with_ack(
    rt_handle: Option<&tokio::runtime::Handle>,
    operation_id: String,
    ack_tx: Option<tokio::sync::oneshot::Sender<()>>,
) {
    if operation_id.trim().is_empty() {
        if let Some(tx) = ack_tx {
            let _ = tx.send(());
        }
        return;
    }
    if let Some(handle) = rt_handle {
        handle.spawn(async move {
            let _ = git::cli_writer::cancel_clone(ipc::CloneCancelRequest { operation_id }).await;
            if let Some(tx) = ack_tx {
                let _ = tx.send(());
            }
        });
        return;
    }
    let _ = std::thread::Builder::new()
        .name("turret-clone-disconnect-cancel".to_string())
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async move {
                    let _ = git::cli_writer::cancel_clone(ipc::CloneCancelRequest { operation_id })
                        .await;
                });
            }
            if let Some(tx) = ack_tx {
                let _ = tx.send(());
            }
        });
}

/// 在任意线程（含 Windows stderr 读取 `std::thread` 等非 Tokio 线程）安全投递在途 Clone 断连取消任务，绝不触发 `tokio::spawn` panic
pub(crate) fn dispatch_clone_disconnect_cancel(
    rt_handle: Option<&tokio::runtime::Handle>,
    operation_id: String,
) {
    dispatch_clone_disconnect_cancel_with_ack(rt_handle, operation_id, None);
}

/// 在指定 `AppState` 中绑定可选窗口标签通过 Tauri Channel 执行克隆（通道因窗口销毁断连时自动触发在途克隆取消回收）
pub async fn repo_clone_for_window_in_state(
    state: &crate::AppState,
    window_label: Option<&str>,
    request: ipc::CloneRepoRequest,
    on_event: tauri::ipc::Channel<ipc::CloneStreamFrame>,
) -> Result<ipc::CloneRepoResponse, ipc::AppError> {
    let op_id_for_disconnect = request.operation_id.trim().to_string();
    let disconnect_cancel_triggered = Arc::new(AtomicBool::new(false));
    let disconnect_flag_cb = Arc::clone(&disconnect_cancel_triggered);
    // D-R2-P1-05：在异步入口捕获当前 Tokio Runtime Handle，供非 Tokio 进度读取线程安全跨线程投递取消任务
    let rt_handle = tokio::runtime::Handle::try_current().ok();

    repo_clone_with_sink_for_window_in_state(state, window_label, request, move |frame| {
        let is_progress = matches!(frame, ipc::CloneStreamFrame::Progress { .. });
        if on_event.send(frame).is_err()
            && is_progress
            && !op_id_for_disconnect.is_empty()
            && !disconnect_flag_cb.swap(true, Ordering::SeqCst)
        {
            dispatch_clone_disconnect_cancel(rt_handle.as_ref(), op_id_for_disconnect.clone());
        }
    })
    .await
}

/// 在指定 `AppState` 中通过 Tauri Channel 执行克隆（P0-06）
pub async fn repo_clone_in_state(
    state: &crate::AppState,
    request: ipc::CloneRepoRequest,
    on_event: tauri::ipc::Channel<ipc::CloneStreamFrame>,
) -> Result<ipc::CloneRepoResponse, ipc::AppError> {
    repo_clone_for_window_in_state(state, None, request, on_event).await
}
