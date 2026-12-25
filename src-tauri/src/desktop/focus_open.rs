use super::*;
/// 两阶段开窗核心状态机（P1-01 / P2-07 / RES-R1-P1-03）：
/// 保留位覆盖 watcher 启动与窗口创建全流程；绑定提交与原生窗口显示/聚焦前均重新核对会话与绑定有效性；
/// 原生激活失败时自动销毁已建窗口、回滚绑定与无引用会话、不写最近记录并返回真实错误。
pub(crate) async fn focus_or_open_repo_core<
    W,
    OnFocused,
    CreateWindow,
    CreateFut,
    OnCommitted,
    OnCommitErr,
>(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    on_focused_existing: OnFocused,
    create_window: CreateWindow,
    on_committed: OnCommitted,
    on_commit_err: OnCommitErr,
) -> Result<ipc::WindowFocusResponse, ipc::AppError>
where
    OnFocused: FnOnce(&str) -> Result<(), ipc::AppError>,
    CreateWindow: FnOnce(String, String) -> CreateFut,
    CreateFut: std::future::Future<Output = Result<W, ipc::AppError>>,
    OnCommitted: FnOnce(&W, &ipc::WindowFocusResponse) -> Result<(), ipc::AppError>,
    OnCommitErr: FnOnce(W),
{
    let prep = match state
        .repo_manager
        .begin_focus_or_open_repo_with_cleanup(request)
        .await
    {
        Ok(prep) => prep,
        Err(failure) => {
            let repo_manager::FocusOrOpenFailure {
                error,
                closed_session,
            } = *failure;
            if let Some(closed) = closed_session {
                finalize_closed_repo_session(&closed).await;
            }
            return Err(error);
        }
    };

    match prep {
        crate::repo_manager::WindowFocusPreparation::ReservedConcurrent { response } => {
            Ok(response)
        }
        crate::repo_manager::WindowFocusPreparation::FocusedExisting { response, handle } => {
            ensure_watcher_started_for_handle(state, &handle)?;
            let gen = handle.session_generation();
            if !state.repo_manager.is_window_bound_to_active_session(
                &response.window_label,
                &response.repo_id,
                gen,
            ) {
                let (state_ver, index_ver) = handle.current_versions();
                return Err(ipc::AppError::stale_state(
                    format!(
                        "Repository session '{}' or window '{}' became inactive before focusing",
                        response.repo_id, response.window_label
                    ),
                    None,
                    Some(state_ver),
                    Some(index_ver),
                ));
            }
            on_focused_existing(&response.window_label)?;
            let _ = state.repo_manager.record_recent_repo_async(&handle).await;
            Ok(response)
        }
        crate::repo_manager::WindowFocusPreparation::ReservedNew(pending) => {
            if let Err(err) = ensure_watcher_started_for_handle(state, pending.handle()) {
                if let Some(closed) = pending.rollback() {
                    finalize_closed_repo_session(&closed).await;
                }
                return Err(err);
            }

            let window_label = pending.window_label().to_string();
            let title = derive_window_title_for_repo(pending.canonical_worktree_path());
            let created_window = match create_window(window_label, title).await {
                Ok(win) => win,
                Err(err) => {
                    if let Some(closed) = pending.rollback() {
                        finalize_closed_repo_session(&closed).await;
                    }
                    return Err(err);
                }
            };

            let committed_handle = Arc::clone(pending.handle());
            let committed_gen = committed_handle.session_generation();

            match pending.commit_binding_only_with_cleanup().await {
                Ok(response) => {
                    // RES-R1-P1-03：原生显示与聚焦前再次核对绑定与会话有效性，防止激活瞬间操作已失效会话
                    if !state.repo_manager.is_window_bound_to_active_session(
                        &response.window_label,
                        &response.repo_id,
                        committed_gen,
                    ) {
                        on_commit_err(created_window);
                        if response.outcome == ipc::WindowFocusOutcome::OpenedNew {
                            if let Some(closed) = state
                                .repo_manager
                                .rollback_window_after_native_activation_failure(
                                    &response.window_label,
                                    &response.repo_id,
                                    committed_gen,
                                )
                            {
                                finalize_closed_repo_session(&closed).await;
                            }
                        }
                        let (state_ver, index_ver) = committed_handle.current_versions();
                        return Err(ipc::AppError::stale_state(
                            format!(
                                "Repository session '{}' closed before native window '{}' activation",
                                response.repo_id, response.window_label
                            ),
                            None,
                            Some(state_ver),
                            Some(index_ver),
                        ));
                    }

                    if let Err(activate_err) = on_committed(&created_window, &response) {
                        on_commit_err(created_window);
                        if response.outcome == ipc::WindowFocusOutcome::OpenedNew {
                            if let Some(closed) = state
                                .repo_manager
                                .rollback_window_after_native_activation_failure(
                                    &response.window_label,
                                    &response.repo_id,
                                    committed_gen,
                                )
                            {
                                finalize_closed_repo_session(&closed).await;
                            }
                        }
                        return Err(activate_err);
                    }

                    // 仅在绑定提交与原生窗口显示/聚焦全部成功后才写入最近打开记录
                    let _ = state
                        .repo_manager
                        .record_recent_repo_async(&committed_handle)
                        .await;
                    Ok(response)
                }
                Err(failure) => {
                    on_commit_err(created_window);
                    let repo_manager::FocusOrOpenFailure {
                        error,
                        closed_session,
                    } = *failure;
                    if let Some(closed) = closed_session {
                        finalize_closed_repo_session(&closed).await;
                    }
                    Err(error)
                }
            }
        }
    }
}

/// 带可注入异步窗口创建器的两阶段开窗入口（供 P1-01 并发占位与失败回滚集成测试直接复现生产状态机）
pub async fn focus_or_open_repo_in_state_with_window_creator<F, Fut>(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    create_window: F,
) -> Result<ipc::WindowFocusResponse, ipc::AppError>
where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<(), ipc::AppError>>,
{
    focus_or_open_repo_core(
        state,
        request,
        |_| Ok(()),
        create_window,
        |&(), _| Ok(()),
        |()| {},
    )
    .await
}

/// 带可注入原生激活与销毁回滚钩子的两阶段开窗入口（供 RES-R1-P1-03 回归验证原生 show/set_focus 失败完整回滚）
#[cfg(test)]
pub(crate) async fn focus_or_open_repo_in_state_with_activation_hooks<W, F, Fut, OnAct, OnDestroy>(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    create_window: F,
    on_activate: OnAct,
    on_destroy: OnDestroy,
) -> Result<ipc::WindowFocusResponse, ipc::AppError>
where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<W, ipc::AppError>>,
    OnAct: FnOnce(&W, &ipc::WindowFocusResponse) -> Result<(), ipc::AppError>,
    OnDestroy: FnOnce(W),
{
    focus_or_open_repo_core(
        state,
        request,
        |_| Ok(()),
        create_window,
        on_activate,
        on_destroy,
    )
    .await
}

/// 按规范路径聚焦已有仓库窗口或创建新窗口的核心协调逻辑（P1-01 / P2-07 / RES-R1-P1-03）：
/// - 保留位全程覆盖 `RepoWatcher` 启动与 `WebviewWindowBuilder::build()`，完成后才一次性提交绑定；
/// - 存在 Tauri `AppHandle` 时先聚焦已有 `WebviewWindow`，不存在时按默认布局尺寸创建新窗口（初始隐藏并在 commit 后显示聚焦）；
/// - 任一步失败（含原生 `show`/`set_focus` 失败）时立即销毁已创建窗口、回滚绑定与未引用句柄/watcher、不写最近记录并返回真实错误。
pub async fn focus_or_open_repo_in_state(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    app: Option<&tauri::AppHandle>,
) -> Result<ipc::WindowFocusResponse, ipc::AppError> {
    enum TauriOpenWindowHandle {
        None,
        Reused(tauri::WebviewWindow),
        Created(tauri::WebviewWindow),
    }

    let app_for_focus = app.cloned();
    let app_for_create = app.cloned();
    focus_or_open_repo_core(
        state,
        request,
        move |label| {
            if let Some(ref app_handle) = app_for_focus {
                focus_existing_tauri_window(app_handle, label)?;
            }
            Ok(())
        },
        move |window_label, title| async move {
            let Some(app_handle) = app_for_create else {
                return Ok(TauriOpenWindowHandle::None);
            };
            if let Some(existing) = app_handle.get_webview_window(&window_label) {
                return Ok(TauriOpenWindowHandle::Reused(existing));
            }
            let isolated_runtime = get_initialized_isolated_runtime()?;
            let mut builder = tauri::WebviewWindowBuilder::new(
                &app_handle,
                window_label.as_str(),
                tauri::WebviewUrl::App(PathBuf::from("index.html")),
            )
            .title(title)
            .visible(false)
            .inner_size(
                f64::from(ipc::DEFAULT_LAYOUT_WIDTH),
                f64::from(ipc::DEFAULT_LAYOUT_HEIGHT),
            )
            .min_inner_size(f64::from(ipc::MIN_WINDOW_WIDTH), 600.0)
            .resizable(true);
            if let Some(ref iso) = isolated_runtime {
                // 隔离模式下动态创建的多仓窗口同时启用无痕 WebView 存储与隔离 WebView 数据目录（P1-07），绝不触碰宿主持久化存储
                builder = builder
                    .incognito(true)
                    .data_directory(iso.webview_dir.clone());
            }
            let new_window = builder.build().map_err(|err| {
                ipc::AppError::internal_error(format!(
                    "Failed to create repository window '{window_label}': {err}"
                ))
            })?;
            Ok(TauriOpenWindowHandle::Created(new_window))
        },
        |win_handle, resp| match win_handle {
            TauriOpenWindowHandle::None => Ok(()),
            TauriOpenWindowHandle::Reused(win) => {
                win.unminimize().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to unminimize repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                win.show().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to show repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                win.set_focus().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to focus repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                Ok(())
            }
            TauriOpenWindowHandle::Created(win) => {
                win.show().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to show newly created repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                win.set_focus().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to focus newly created repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                Ok(())
            }
        },
        |win_handle| {
            if let TauriOpenWindowHandle::Created(win) = win_handle {
                let _ = win.destroy();
            }
        },
    )
    .await
}
