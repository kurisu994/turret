//! M1.2（Wave 2A）Tauri IPC 命令实现：Hunk 局部写、文件 Discard 与追加 `.gitignore`
//!
//! 统一保证：
//! - 捕获不可变 `RepoSessionToken`，注册取消令牌后立即二次复核会话活跃性，关闭关仓与注册之间遗漏取消的窗口（P1-09）；
//! - 经会话绑定写队列执行，取消或关仓立即中止；
//! - 文件 Discard 通过冻结的 `AppState::resolve_trash_target()` 显式注入隔离/系统废纸篓目标（P0-07）。

use super::*;
use crate::ipc::{
    AppendGitignoreRequest, AppendGitignoreResponse, ApplyHunkRequest, DiscardFilesRequest,
    DiscardFilesResponse, PrepareDiscardFilesRequest, PrepareDiscardFilesResponse,
};

/// 捕获不可变仓库会话令牌并原子注册取消令牌，注册后立即复核会话活跃性以消除关仓与注册之间的竞态窗口（P1-09）
fn bind_session_and_register_operation(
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
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        operation_id,
        repo_id,
        Some(session_token.session_generation()),
    )?;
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
