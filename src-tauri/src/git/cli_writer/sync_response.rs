//! 同步错误最终化与写锁内同步响应快照装配（全程贯穿不可变 `RepoSessionToken`，W3A-R2-P1-08）。

use super::sync_progress::SyncFrameEmitter;
use super::sync_registry::{SyncSessionRegistrationGuard, SyncTerminalOutcome};
use crate::git::reader;
use crate::ipc::{
    sanitize_diagnostic, AppError, ListRefsRequest, RefTreeSnapshot, RepoSnapshot,
    SyncOperationResponse,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken};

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

/// 当同步写入已产生明确结果但原会话令牌已关闭或被新代次取代时，拒绝发射 `Completed` 或返回新代次引用树，
/// 并返回 `StaleState` 错误同时在 `details` 中完整保留已确定的写入结论与脱敏诊断（W3A-R2-P1-08）。
#[allow(clippy::too_many_arguments)]
fn build_session_superseded_after_sync_write_error(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    operation_id: &str,
    snapshot: &RepoSnapshot,
    snapshot_rescan_error: Option<&AppError>,
    rejected_non_fast_forward: bool,
    exec_has_conflicts: bool,
    diagnostic_output: &str,
) -> AppError {
    let (cur_state, cur_index) = handle.current_versions();
    let clean_diag = sanitize_diagnostic(diagnostic_output);
    let write_succeeded = !rejected_non_fast_forward && !exec_has_conflicts;
    let mut details = serde_json::json!({
        "reason": "session_superseded_after_sync_write",
        "sessionGeneration": session_token.session_generation(),
        "writeOutcomeConfirmed": true,
        "writeSucceeded": write_succeeded,
        "rejectedNonFastForward": rejected_non_fast_forward,
        "hasConflicts": exec_has_conflicts,
        "refreshFailed": true,
        "autoRetryAllowed": false,
        "knownOutcome": {
            "operationId": operation_id,
            "rejectedNonFastForward": rejected_non_fast_forward,
            "hasConflicts": exec_has_conflicts,
            "snapshotStateVersion": snapshot.state_version,
            "snapshotIndexVersion": snapshot.index_version,
            "diagnosticOutput": clean_diag,
            "snapshotRescanFailed": snapshot_rescan_error.is_some(),
        }
    });
    if let Some(rescan_err) = snapshot_rescan_error {
        if let Some(obj) = details.as_object_mut() {
            obj.insert(
                "rescanError".to_string(),
                serde_json::Value::String(sanitize_diagnostic(&rescan_err.message)),
            );
        }
    }
    let summary_desc = if rejected_non_fast_forward {
        "远端已按非快进或租约过期拒绝推送"
    } else if exec_has_conflicts {
        "同步操作已执行并产生冲突"
    } else {
        "同步写入操作已执行完成"
    };
    AppError::stale_state(
        format!(
            "仓库 '{}' 原会话（代次 {}）在同步收尾前已关闭或被新会话替代，已中止交付新代次引用树并保留已知写入结果（{summary_desc}），禁止自动重试",
            handle.repo_id(),
            session_token.session_generation()
        ),
        Some(operation_id.to_string()),
        Some(cur_state),
        Some(cur_index),
    )
    .with_sanitized_details(details)
}

/// 在单仓写锁仍持有的区间内，全程贯穿不可变 `session_token` 将写后发布的 `snapshot` 与只读 `list_refs_for_session_with_env`
/// 组装到严格同一 `state_version`，并在最后一次 `.await` 之后零 await 复核同一会话代次才发射 `Completed` 终态帧（R1-P1-10 / W3A-R2-P1-08）；
/// 若原会话已关闭或被新代次取代，则绝不返回新代次引用树或发射 `Completed`，而是返回携带已知写入结论的 `StaleState`；
/// 若同一活跃会话内写后盘面重扫或引用刷新失败，返回写入成功并附带 `refresh_failed = true` 与 `refresh_error`，绝不伪装成写入失败。
#[allow(clippy::too_many_arguments)]
pub(super) async fn assemble_sync_response_in_write_lock(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    operation_id: String,
    initial_snapshot: RepoSnapshot,
    snapshot_rescan_error: Option<AppError>,
    rejected_non_fast_forward: bool,
    exec_has_conflicts: bool,
    diagnostic_output: String,
    emitter: &SyncFrameEmitter,
) -> Result<(SyncOperationResponse, RepoSnapshot), AppError> {
    // 入口零 await 校验原会话代次：原会话若已失效则立即保留已知写入结果并拒绝交付
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return Err(build_session_superseded_after_sync_write_error(
            handle,
            session_token,
            &operation_id,
            &initial_snapshot,
            snapshot_rescan_error.as_ref(),
            rejected_non_fast_forward,
            exec_has_conflicts,
            &diagnostic_output,
        ));
    }

    if let Some(rescan_err) = snapshot_rescan_error {
        let clean_err = sanitize_diagnostic(&rescan_err.message);
        let fallback_refs = build_fallback_ref_tree_for_snapshot(&initial_snapshot);
        // C-R1-P1-15：has_conflicts 仅反映本次同步执行产生的冲突（exec_has_conflicts），
        // 绝不把仓库既有 Merging/Rebasing 状态混算为本次 Fetch/Push 冲突
        let has_conflicts = exec_has_conflicts;
        if !session_token.is_active() || !handle.is_session_token_current(session_token) {
            return Err(build_session_superseded_after_sync_write_error(
                handle,
                session_token,
                &operation_id,
                &initial_snapshot,
                Some(&rescan_err),
                rejected_non_fast_forward,
                exec_has_conflicts,
                &diagnostic_output,
            ));
        }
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
        return Ok((resp, initial_snapshot));
    }

    let mut aligned_snapshot = initial_snapshot;
    let mut refresh_result: Result<RefTreeSnapshot, String> = Err(String::new());

    for _attempt in 0..2 {
        if !session_token.is_active() || !handle.is_session_token_current(session_token) {
            return Err(build_session_superseded_after_sync_write_error(
                handle,
                session_token,
                &operation_id,
                &aligned_snapshot,
                None,
                rejected_non_fast_forward,
                exec_has_conflicts,
                &diagnostic_output,
            ));
        }
        match reader::list_refs_for_session_with_env(
            handle,
            session_token,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            handle.env_state(),
        )
        .await
        {
            Ok(refs) => {
                // 每次 await 返回后立即复核不可变原会话令牌，严禁把新代次引用树交付给旧代次
                if !session_token.is_active() || !handle.is_session_token_current(session_token) {
                    return Err(build_session_superseded_after_sync_write_error(
                        handle,
                        session_token,
                        &operation_id,
                        &aligned_snapshot,
                        None,
                        rejected_non_fast_forward,
                        exec_has_conflicts,
                        &diagnostic_output,
                    ));
                }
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
                // 若因原会话关闭或重开换代而失败，严禁降级为 refresh_failed=true 并误发 Completed
                if !session_token.is_active() || !handle.is_session_token_current(session_token) {
                    return Err(build_session_superseded_after_sync_write_error(
                        handle,
                        session_token,
                        &operation_id,
                        &aligned_snapshot,
                        None,
                        rejected_non_fast_forward,
                        exec_has_conflicts,
                        &diagnostic_output,
                    ));
                }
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

    // 所有异步操作已全部结束：发射 Completed 终态帧前做最终零 await 原代次复核（W3A-R2-P1-08）
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return Err(build_session_superseded_after_sync_write_error(
            handle,
            session_token,
            &operation_id,
            &aligned_snapshot,
            None,
            rejected_non_fast_forward,
            exec_has_conflicts,
            &diagnostic_output,
        ));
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
    Ok((resp, aligned_snapshot))
}
