use super::*;

/// 在指定 `AppState` 中列出仓库引用树（P0-06）
pub async fn repo_list_refs_in_state(
    state: &crate::AppState,
    request: ipc::ListRefsRequest,
) -> Result<ipc::RefTreeSnapshot, ipc::AppError> {
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::reader::list_refs(&handle, request).await
}

/// 在指定 `AppState` 中分页列出仓库提交历史（P0-06）
pub async fn repo_list_history_in_state(
    state: &crate::AppState,
    request: ipc::CommitHistoryRequest,
) -> Result<ipc::CommitHistoryPage, ipc::AppError> {
    ipc::validate_history_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::reader::list_history(&handle, request).await
}

/// 在指定 `AppState` 中获取提交详情（P0-06）
pub async fn repo_get_commit_detail_in_state(
    state: &crate::AppState,
    request: ipc::CommitDetailRequest,
) -> Result<ipc::CommitDetailResponse, ipc::AppError> {
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::reader::get_commit_detail(&handle, request).await
}

/// 在指定 `AppState` 中获取 Amend 提交基线（P0-06）
pub async fn repo_get_amend_baseline_in_state(
    state: &crate::AppState,
    request: ipc::AmendBaselineRequest,
) -> Result<ipc::AmendBaselineResponse, ipc::AppError> {
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::reader::get_amend_baseline(&handle, request).await
}

/// 在指定 `AppState` 中初始化本地新 Git 仓库并异步记录最近打开与挂载监听（P0-06 / P2-07）
pub async fn repo_init_in_state(
    state: &crate::AppState,
    request: ipc::InitRepoRequest,
) -> Result<ipc::InitRepoResponse, ipc::AppError> {
    let response = git::cli_writer::init_repo(state.repo_manager.as_ref(), request).await?;
    if let Ok(handle) = state.repo_manager.get_handle(&response.repo_id) {
        let _ = state.repo_manager.record_recent_repo_async(&handle).await;
        let _ = crate::ensure_watcher_started_for_handle(state, &handle);
    }
    Ok(response)
}
