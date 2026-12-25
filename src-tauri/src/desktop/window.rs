use super::*;

/// 若处于活跃 Tokio runtime 且尚未注册当前代次的活跃监听器，则为仓库句柄启动 `RepoWatcher`
pub(crate) fn ensure_watcher_started_for_handle(
    state: &AppState,
    handle: &Arc<crate::repo_manager::RepoHandle>,
) -> Result<(), ipc::AppError> {
    if tokio::runtime::Handle::try_current().is_ok() {
        let needs_start = match state.watcher_registry.get_watcher(handle.repo_id()) {
            Some(existing) => {
                existing.session_generation() != handle.session_generation()
                    || !existing.is_running()
            }
            None => true,
        };
        if needs_start {
            state
                .watcher_registry
                .watch_repo(Arc::clone(handle), crate::watcher::WatchConfig::default())?;
        }
    }
    Ok(())
}

/// 从 Tauri `AppHandle` 同步解析当前活动窗口标签（优先聚焦窗口 -> 主窗口 `main` -> 首个窗口 -> `"main"`）
pub(crate) fn resolve_active_window_label_from_app(app: &tauri::AppHandle) -> String {
    let targets = collect_sorted_action_targets(app);
    if let Some(focused) = targets.iter().find(|win| win.focused) {
        return focused.label.clone();
    }
    if let Some(main_win) = targets
        .iter()
        .find(|win| win.label == DEFAULT_MAIN_WINDOW_LABEL)
    {
        return main_win.label.clone();
    }
    if let Some(first) = targets.first() {
        return first.label.clone();
    }
    DEFAULT_MAIN_WINDOW_LABEL.to_string()
}

/// 在 Tauri 运行时中恢复并聚焦指定标签的已有窗口，严格传播原生窗口激活错误（RES-R1-P1-03）
pub(crate) fn focus_existing_tauri_window(
    app: &tauri::AppHandle,
    window_label: &str,
) -> Result<(), ipc::AppError> {
    let Some(existing_window) = app.get_webview_window(window_label) else {
        return Err(ipc::AppError::stale_state(
            format!("Native window '{window_label}' is no longer available to focus"),
            None,
            None,
            None,
        ));
    };
    existing_window.unminimize().map_err(|err| {
        ipc::AppError::internal_error(format!(
            "Failed to unminimize repository window '{window_label}': {err}"
        ))
    })?;
    existing_window.show().map_err(|err| {
        ipc::AppError::internal_error(format!(
            "Failed to show repository window '{window_label}': {err}"
        ))
    })?;
    existing_window.set_focus().map_err(|err| {
        ipc::AppError::internal_error(format!(
            "Failed to focus repository window '{window_label}': {err}"
        ))
    })?;
    Ok(())
}

/// 根据仓库规范工作区路径构造多仓窗口标题
pub(crate) fn derive_window_title_for_repo(worktree_path: &str) -> String {
    let trimmed = worktree_path.trim();
    if trimmed.is_empty() {
        return "Turret".to_string();
    }
    let dir_name = std::path::Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    match dir_name {
        Some(name) => format!("Turret — {name}"),
        None => "Turret".to_string(),
    }
}

/// 窗口关闭生命周期阶段（P1-06：严格区分可取消的 `CloseRequested` 与不可撤销的 `Destroyed`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCloseLifecyclePhase {
    /// 窗口收到关闭请求（前端仍可能调用 `preventDefault()` 取消关闭，此时绝不释放仓库资源）
    CloseRequested,
    /// 窗口已进入不可撤销销毁阶段，执行窗口及无引用仓库资源的原子摘除与异步停机
    Destroyed,
}

/// 同步取消已摘除仓库会话关联的在途 AI、写操作与图片预览句柄（R1-P1-11：按会话代次精准隔离，绝不误杀同仓重开后的新会话）
pub(crate) fn cancel_detached_repo_session_resources(
    closed: &crate::repo_manager::ClosedRepoSession,
) {
    if closed.session_generation > 0 {
        let _ = cancel_ai_generations_for_repo_session(&closed.repo_id, closed.session_generation);
        let _ = cancel_operations_for_repo_session(&closed.repo_id, closed.session_generation);
    } else {
        let _ = cancel_ai_generations_for_repo(&closed.repo_id);
        let _ = cancel_operations_for_repo(&closed.repo_id);
    }
    // 当关闭会话无不可变令牌时兜底按 repo_id 释放图片预览；带令牌的会话在 mark_session_closed 时已使旧预览永久失效，
    // 避免旧会话延迟回收误清同仓库新会话签发的图片预览句柄
    if closed.session_token.is_none() {
        let _ = crate::git::reader::release_image_previews_for_repo(&closed.repo_id);
    }
}

/// 异步完成已摘除仓库会话的完整回收：取消在途任务/预览并在锁外等待被摘除的具体 `RepoWatcher` 实例彻底停机（P1-05）
pub(crate) async fn finalize_closed_repo_session(closed: &crate::repo_manager::ClosedRepoSession) {
    cancel_detached_repo_session_resources(closed);
    closed.wait_for_watcher_stop().await;
}

/// 同步摘除窗口关联的在途 AI、菜单上下文缓存与无引用仓库会话/句柄/watcher 实例（P1-05 / P1-06）
pub(crate) fn begin_release_window_resources_session(
    state: &AppState,
    window_label: &str,
) -> Option<crate::repo_manager::ClosedRepoSession> {
    let trimmed = window_label.trim();
    if trimmed.is_empty() {
        return None;
    }
    let _ = cancel_ai_generations_for_window(trimmed);
    clear_window_menu_context(Some(trimmed));
    let closed_session = state.repo_manager.release_window_and_close_session(trimmed);
    if let Some(ref session) = closed_session {
        cancel_detached_repo_session_resources(session);
    }
    closed_session
}

/// 按窗口标签追踪在途 Clone 操作 ID（用于窗口异常销毁时强制取消并清理半成品，防止孤儿进程残留）
pub(crate) fn shared_window_clone_operations() -> &'static StdMutex<HashMap<String, HashSet<String>>>
{
    static MAP: OnceLock<StdMutex<HashMap<String, HashSet<String>>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(crate) struct WindowCloneOperationGuard {
    window_label: String,
    operation_id: String,
}

impl WindowCloneOperationGuard {
    pub(crate) fn register(window_label: Option<&str>, operation_id: &str) -> Option<Self> {
        let label = window_label?.trim();
        let op_id = operation_id.trim();
        if label.is_empty() || op_id.is_empty() {
            return None;
        }
        let mut map = lock_mutex(shared_window_clone_operations());
        map.entry(label.to_string())
            .or_default()
            .insert(op_id.to_string());
        Some(Self {
            window_label: label.to_string(),
            operation_id: op_id.to_string(),
        })
    }
}

impl Drop for WindowCloneOperationGuard {
    fn drop(&mut self) {
        let mut map = lock_mutex(shared_window_clone_operations());
        if let Some(ops) = map.get_mut(&self.window_label) {
            ops.remove(&self.operation_id);
            if ops.is_empty() {
                map.remove(&self.window_label);
            }
        }
    }
}

pub(crate) fn take_window_clone_operations(window_label: &str) -> Vec<String> {
    let trimmed = window_label.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut map = lock_mutex(shared_window_clone_operations());
    map.remove(trimmed)
        .map(|ops| ops.into_iter().collect())
        .unwrap_or_default()
}

/// 完整释放窗口资源：强制取消并等待该窗口归属的在途 Clone 清理完成，并等待被摘除的具体 `RepoWatcher` 实例彻底停机
pub async fn release_window_resources(state: &AppState, window_label: &str) -> Option<String> {
    let clone_ops = take_window_clone_operations(window_label);
    let closed_session = begin_release_window_resources_session(state, window_label);
    for op_id in clone_ops {
        let _ = git::cli_writer::cancel_clone(ipc::CloneCancelRequest {
            operation_id: op_id,
        })
        .await;
    }
    if let Some(session) = closed_session {
        session.wait_for_watcher_stop().await;
        return Some(session.repo_id);
    }
    None
}

/// 按窗口关闭生命周期阶段协调资源释放（P1-06）：
/// - `CloseRequested`：不释放仓库句柄、watcher 或图片预览，保障前端取消关闭后存活窗口状态完好；
/// - `Destroyed`：原子摘除窗口与无引用仓库会话并等待该具体代次 `RepoWatcher` 退出。
pub async fn handle_window_close_lifecycle(
    state: &AppState,
    window_label: &str,
    phase: WindowCloseLifecyclePhase,
) -> Option<String> {
    match phase {
        WindowCloseLifecyclePhase::CloseRequested => None,
        WindowCloseLifecyclePhase::Destroyed => release_window_resources(state, window_label).await,
    }
}
