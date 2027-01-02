//! Milestone 2 Wave 1A（20A.2 / 20B.1）仓库级撤销栈 IPC 命令实现：
//! - `repo_get_undo_state`：纯只读查询当前仓库撤销栈状态摘要；
//! - `repo_preview_undo`：纯只读对比当前实时状态与写后预期指纹，返回范围、外部二次修改与重验令牌（绝不消耗备份）；
//! - `repo_execute_undo`：在单仓串行写队列内重新核验实时状态与重验令牌并执行本地恢复（绝不触碰远端）。

use super::m12::{
    bind_session_and_register_operation, ensure_active_readonly_session,
    finalize_m12_write_result_for_session, M12WriteDeliveryMeta,
};
use super::*;
use crate::ipc::{
    validate_execute_undo_request, validate_undo_preview_request, validate_undo_state_request,
    ExecuteUndoRequest, ExecuteUndoResponse, UndoPreviewRequest, UndoPreviewResponse,
    UndoStateRequest, UndoStateResponse,
};

/// 在指定 `AppState` 中纯只读查询当前仓库撤销栈状态摘要
pub async fn repo_get_undo_state_in_state(
    state: &crate::AppState,
    request: UndoStateRequest,
) -> Result<UndoStateResponse, AppError> {
    validate_undo_state_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let _session = ensure_active_readonly_session(&handle, &request.repo_id, "查询仓库撤销状态")?;
    Ok(handle.undo_stack().get_repo_state(
        handle.repo_id(),
        handle.git_dir(),
        handle.physical_identity(),
    ))
}

/// 在指定 `AppState` 中纯只读预览撤销操作并签发绑定当前观测状态的 `revalidationToken`（绝不弹出或破坏任何备份）
pub async fn repo_preview_undo_in_state(
    state: &crate::AppState,
    request: UndoPreviewRequest,
) -> Result<UndoPreviewResponse, AppError> {
    validate_undo_preview_request(&request)?;
    let handle = state.repo_manager.get_handle(&request.repo_id)?;
    let session = ensure_active_readonly_session(&handle, &request.repo_id, "预览仓库撤销操作")?;
    crate::undo_stack::preview_repo_undo(&handle, &session, &request, None).await
}

/// 在指定 `AppState` 中经单仓串行写队列重验实时状态并执行本地撤销恢复（成功后弹出栈顶记录，入口全部提前错误补齐已知 `operationId`，R2-25）
pub async fn repo_execute_undo_in_state(
    state: &crate::AppState,
    request: ExecuteUndoRequest,
) -> Result<ExecuteUndoResponse, AppError> {
    let known_op_id = {
        let trimmed = request.operation_id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let attach_op_id = |mut err: AppError| -> AppError {
        if err.operation_id.is_none() {
            err.operation_id = known_op_id.clone();
        }
        err
    };

    validate_execute_undo_request(&request).map_err(&attach_op_id)?;
    let op_id = request.operation_id.clone();
    let handle = state
        .repo_manager
        .get_handle(&request.repo_id)
        .map_err(&attach_op_id)?;
    let (session_token, cancel_token, _op_guard) =
        bind_session_and_register_operation(&handle, &request.operation_id, &request.repo_id)
            .map_err(|mut err| {
                if err.operation_id.is_none() {
                    err.operation_id = Some(op_id.clone());
                }
                let (cur_state, cur_index) = handle.current_versions();
                if err.latest_state_version.is_none() {
                    err.latest_state_version = Some(cur_state);
                }
                if err.latest_index_version.is_none() {
                    err.latest_index_version = Some(cur_index);
                }
                err
            })?;
    let result =
        crate::undo_stack::execute_repo_undo(&handle, &session_token, request, Some(&cancel_token))
            .await;
    finalize_m12_write_result_for_session(
        state,
        &handle,
        &session_token,
        M12WriteDeliveryMeta {
            operation_id: &op_id,
            completed_action: "execute_undo",
            op_label: "执行本地撤销",
        },
        result,
        |resp| {
            serde_json::json!({
                "undoneEntryId": resp.undone_entry_id,
                "actionKind": resp.action_kind,
                "overwroteExternalChanges": resp.overwrote_external_changes,
                "remainingUndoCount": resp.remaining_undo_count,
            })
        },
    )
}
