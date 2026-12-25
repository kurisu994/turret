//! 同步错误最终化与写锁内同步响应快照装配。

use super::sync_progress::SyncFrameEmitter;
use super::sync_registry::{SyncSessionRegistrationGuard, SyncTerminalOutcome};
use crate::git::reader;
use crate::ipc::{
    sanitize_diagnostic, AppError, ListRefsRequest, RefTreeSnapshot, RepoSnapshot,
    SyncOperationResponse,
};
use crate::repo_manager::RepoHandle;

/// 统一发送同步操作失败/取消唯一终态帧并结算注册表（R1-P1-08 & R1-P1-09）：
/// 仅当最终裁定错误码确为 `AppErrorCode::Cancelled` 时才发射 `Cancelled` 终态帧，
/// 其余错误（含 `StaleState` 与进程退出未确认 `IoError`）一律发射 `Failed` 终态帧，保证返回值、终态帧与取消回执三方一致。
pub(super) fn finalize_sync_error(
    err: AppError,
    emitter: &SyncFrameEmitter,
    session_guard: &mut SyncSessionRegistrationGuard,
) -> AppError {
    if err.code == crate::ipc::AppErrorCode::Cancelled {
        emitter.emit_cancelled();
        session_guard.finish(SyncTerminalOutcome::Cancelled);
    } else {
        emitter.emit_failed(err.clone());
        session_guard.finish(SyncTerminalOutcome::Failed);
    }
    err
}

/// 构造与指定 `snapshot` 严格同版本的兜底 `RefTreeSnapshot`（用于写入已成功但写后刷新失败时保持版本号一致）
fn build_fallback_ref_tree_for_snapshot(snapshot: &RepoSnapshot) -> RefTreeSnapshot {
    RefTreeSnapshot {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        head_ref: snapshot
            .head_branch
            .as_deref()
            .map(|branch| format!("refs/heads/{branch}")),
        head_oid: snapshot.head_oid.clone(),
        dirty: !snapshot.files.is_empty(),
        last_fetch_timestamp_ms: None,
        local_branches: Vec::new(),
        remote_branches: Vec::new(),
        tags: Vec::new(),
    }
}

/// 在单仓写锁仍持有的区间内，将写后发布的 `snapshot` 与只读 `list_refs` 组装到严格同一 `state_version`，
/// 并发射该版本的 `Completed` 终态帧（R1-P1-10）；
/// 若写后盘面重扫或引用刷新失败，返回写入成功并附带 `refresh_failed = true` 与 `refresh_error`，绝不伪装成写入失败。
#[allow(clippy::too_many_arguments)]
pub(super) async fn assemble_sync_response_in_write_lock(
    handle: &RepoHandle,
    operation_id: String,
    initial_snapshot: RepoSnapshot,
    snapshot_rescan_error: Option<AppError>,
    rejected_non_fast_forward: bool,
    exec_has_conflicts: bool,
    diagnostic_output: String,
    emitter: &SyncFrameEmitter,
) -> (SyncOperationResponse, RepoSnapshot) {
    if let Some(rescan_err) = snapshot_rescan_error {
        let clean_err = sanitize_diagnostic(&rescan_err.message);
        let fallback_refs = build_fallback_ref_tree_for_snapshot(&initial_snapshot);
        // C-R1-P1-15：has_conflicts 仅反映本次同步执行产生的冲突（exec_has_conflicts），
        // 绝不把仓库既有 Merging/Rebasing 状态混算为本次 Fetch/Push 冲突
        let has_conflicts = exec_has_conflicts;
        emitter.emit_completed(initial_snapshot.state_version);
        let resp = SyncOperationResponse {
            operation_id,
            snapshot: initial_snapshot.clone(),
            refs: fallback_refs,
            rejected_non_fast_forward,
            has_conflicts,
            diagnostic_output,
            refresh_failed: true,
            refresh_error: Some(if clean_err.trim().is_empty() {
                "同步写入已成功，但写后仓库快照刷新失败".to_string()
            } else {
                clean_err
            }),
        };
        return (resp, initial_snapshot);
    }

    let mut aligned_snapshot = initial_snapshot;
    let mut refresh_result: Result<RefTreeSnapshot, String> = Err(String::new());

    for _attempt in 0..2 {
        match reader::list_refs_with_env(
            handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            handle.env_state(),
        )
        .await
        {
            Ok(refs) => {
                if refs.state_version == aligned_snapshot.state_version {
                    refresh_result = Ok(refs);
                    break;
                }
                let latest = handle.latest_snapshot();
                if latest.state_version == refs.state_version {
                    aligned_snapshot = latest;
                    refresh_result = Ok(refs);
                    break;
                }
                aligned_snapshot = latest;
                refresh_result = Err(format!(
                    "同步引用树版本（{}）与仓库快照版本（{}）未能在写锁内对齐",
                    refs.state_version, aligned_snapshot.state_version
                ));
            }
            Err(err) => {
                let clean = sanitize_diagnostic(&err.message);
                refresh_result = Err(if clean.trim().is_empty() {
                    "同步写入已成功，但后续引用树刷新失败".to_string()
                } else {
                    clean
                });
                break;
            }
        }
    }

    let (refs, refresh_failed, refresh_error) = match refresh_result {
        Ok(refs) => (refs, false, None),
        Err(err_msg) => (
            build_fallback_ref_tree_for_snapshot(&aligned_snapshot),
            true,
            Some(err_msg),
        ),
    };

    // C-R1-P1-15：has_conflicts 仅反映本次同步执行产生的冲突，绝不混算仓库既有冲突状态
    let has_conflicts = exec_has_conflicts;

    emitter.emit_completed(aligned_snapshot.state_version);

    let resp = SyncOperationResponse {
        operation_id,
        snapshot: aligned_snapshot.clone(),
        refs,
        rejected_non_fast_forward,
        has_conflicts,
        diagnostic_output,
        refresh_failed,
        refresh_error,
    };
    (resp, aligned_snapshot)
}
