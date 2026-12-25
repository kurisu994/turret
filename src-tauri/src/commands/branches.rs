use super::*;

/// 在指定 `AppState` 中创建本地分支并可选立即检出（11C.1 真实实现，经单仓串行写队列执行，支持取消与写后监听通知）
pub async fn repo_branch_create_in_state(
    state: &crate::AppState,
    request: ipc::BranchCreateRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    git::cli_writer::validate_branch_create_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let result = git::cli_writer::branch_create(&handle, request, Some(&cancel_token)).await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在指定 `AppState` 中安全重命名本地分支（11C.1 真实实现，仅 `-m` 不覆盖，支持取消与写后监听通知）
pub async fn repo_branch_rename_in_state(
    state: &crate::AppState,
    request: ipc::BranchRenameRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    git::cli_writer::validate_branch_rename_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let result = git::cli_writer::branch_rename(&handle, request, Some(&cancel_token)).await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在指定 `AppState` 中删除本地分支（11C.1 真实实现，支持 `-d`/`-D` 与当前 HEAD 保护，支持取消与写后监听通知）
pub async fn repo_branch_delete_in_state(
    state: &crate::AppState,
    request: ipc::BranchDeleteRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    git::cli_writer::validate_branch_delete_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let result = git::cli_writer::branch_delete(&handle, request, Some(&cancel_token)).await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在指定 `AppState` 中检出目标引用（11C.1 真实实现，仅允许 `Checkout` 意图，拒绝覆盖本地脏改动，支持取消与写后监听通知）
pub async fn repo_checkout_ref_in_state(
    state: &crate::AppState,
    request: ipc::CheckoutRefRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    ipc::validate_checkout_ref_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let result = git::cli_writer::checkout_ref(&handle, request, Some(&cancel_token)).await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在指定 `AppState` 中显式合并指定源分支到当前分支（11C.1 真实实现，冲突进入 Merging 并返回 `RepoConflict`，支持取消与写后监听通知）
pub async fn repo_merge_branch_in_state(
    state: &crate::AppState,
    request: ipc::MergeBranchRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    git::cli_writer::validate_merge_branch_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let result = git::cli_writer::merge_branch(&handle, request, Some(&cancel_token)).await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在指定 `AppState` 中显式将当前分支变基至目标引用（11C.1 真实实现，冲突进入 Rebasing 并返回 `RepoConflict`，支持取消与写后监听通知）
pub async fn repo_rebase_branch_in_state(
    state: &crate::AppState,
    request: ipc::RebaseBranchRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    git::cli_writer::validate_rebase_branch_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session_token = handle.session_token();
    let (cancel_token, registered) = crate::register_active_operation_token_for_session(
        &request.operation_id,
        &request.repo_id,
        Some(session_token.session_generation()),
    )?;
    let _op_guard = ActiveOperationGuard {
        operation_id: request.operation_id.clone(),
        registered,
    };
    let result = git::cli_writer::rebase_branch(&handle, request, Some(&cancel_token)).await;
    notify_watcher_after_sync(state, &handle, &session_token);
    result
}

/// 在指定 `AppState` 中只读查询单仓身份配置快照（11D.3 真实实现，仅读不写）
pub async fn repo_get_identity_in_state(
    state: &crate::AppState,
    request: ipc::RepoIdentityRequest,
) -> Result<ipc::RepoIdentitySnapshot, ipc::AppError> {
    if request.repo_id.trim().is_empty() {
        return Err(AppError::invalid_input("repoId must not be empty"));
    }
    if request.repo_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "repoId must not contain control characters",
        ));
    }
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::cli_writer::get_repo_identity(&handle, request).await
}

/// 在指定 `AppState` 中按白名单局部更新单仓 `--local` 身份配置（11D.3 真实实现，经单仓串行写队列执行）
pub async fn repo_set_identity_in_state(
    state: &crate::AppState,
    request: ipc::RepoIdentityUpdateRequest,
) -> Result<ipc::RepoIdentityUpdateResponse, ipc::AppError> {
    ipc::validate_repo_identity_update_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    git::cli_writer::set_repo_identity(&handle, request).await
}
