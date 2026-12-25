use tauri::Manager;

use crate::ipc;

/// Tauri 生产入口：同步捕获调用方窗口标签并在共享 `AppState` 中执行同仓聚焦与窗口切仓（P1-03）
#[tauri::command]
pub async fn repo_open(
    window: tauri::WebviewWindow,
    path: String,
) -> Result<ipc::RepoSnapshot, ipc::AppError> {
    let caller_label = window.label().to_string();
    let app_handle = window.app_handle().clone();
    let state = crate::AppState::shared();
    crate::commands::repo_open_in_state(&state, path, Some(&caller_label), Some(&app_handle)).await
}

/// Tauri 生产入口：同步捕获调用方窗口标签并分发动作指令（覆盖 P1-03 `file.open_repo` 与 P1-04 `window.bound_repo_snapshot`）
#[tauri::command]
pub async fn action_dispatch(
    window: tauri::WebviewWindow,
    action_id: String,
    repo_id: Option<String>,
) -> Result<Option<serde_json::Value>, ipc::AppError> {
    let caller_label = window.label().to_string();
    let app_handle = window.app_handle().clone();
    let state = crate::AppState::shared();
    crate::commands::action_dispatch_in_state(
        &state,
        action_id,
        repo_id,
        Some(&caller_label),
        Some(&app_handle),
    )
    .await
}

/// Tauri 生产入口：注入可信 `AppHandle` 执行两阶段聚焦或新建仓库窗口（P1-01）
#[tauri::command]
pub async fn window_focus_or_open_repo(
    app: tauri::AppHandle,
    request: ipc::WindowFocusRequest,
) -> Result<ipc::WindowFocusResponse, ipc::AppError> {
    let state = crate::AppState::shared();
    crate::commands::window_focus_or_open_repo_in_state(&state, request, Some(&app)).await
}
