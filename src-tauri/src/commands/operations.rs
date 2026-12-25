use super::*;

/// 原子注册真实写/同步操作的 `CancellationToken` 并绑定仓库会话代次与操作类别（仅消费归属同仓/同会话的提前取消记录）
pub(crate) fn register_active_operation_token_for_session_with_kind(
    operation_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
    is_sync: bool,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }
    let normalized_repo = repo_id.trim();

    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;
    if state.take_matching_pre_cancel(key, normalized_repo, session_generation) {
        // 同步清理 cli_writer 联动提前取消条目，防止消费后在同步注册表残留（单向锁序）
        crate::git::cli_writer::clear_early_sync_cancel_for_session(
            key,
            Some(normalized_repo),
            session_generation,
        );
        state.insert_finished(FinishedOperationKey {
            operation_id: key.to_string(),
            repo_id: normalized_repo.to_string(),
            session_generation,
        });
        let pre_cancelled = crate::env_fix::CancellationToken::new();
        pre_cancelled.cancel();
        return Ok((pre_cancelled, false));
    }
    if state.active.contains_key(key) {
        return Err(ipc::AppError::invalid_input(format!(
            "Repository operation '{key}' is already active"
        )));
    }
    state.remove_finished_for(key, normalized_repo, session_generation);

    let token = crate::env_fix::CancellationToken::new();
    state.active.insert(
        key.to_string(),
        ActiveOperationEntry {
            repo_id: normalized_repo.to_string(),
            session_generation,
            is_sync,
            token: token.clone(),
        },
    );
    Ok((token, true))
}

/// 原子注册本地写操作的 `CancellationToken` 并绑定仓库会话代次（若已命中提前取消表则返回已取消令牌）
pub(crate) fn register_active_operation_token_for_session(
    operation_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    register_active_operation_token_for_session_with_kind(
        operation_id,
        repo_id,
        session_generation,
        false,
    )
}

/// 原子注册远端同步操作（Fetch / Pull / Push）的 `CancellationToken` 并绑定仓库会话代次
pub(crate) fn register_active_sync_operation_token_for_session(
    operation_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    register_active_operation_token_for_session_with_kind(
        operation_id,
        repo_id,
        session_generation,
        true,
    )
}

/// 原子注册真实写操作的 `CancellationToken`（兼容无会话代次调用）
#[allow(dead_code)]
pub(crate) fn register_active_operation_token(
    operation_id: &str,
    repo_id: &str,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    register_active_operation_token_for_session(operation_id, repo_id, None)
}

pub(crate) fn finish_active_operation(operation_id: &str) {
    let key = operation_id.trim();
    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;
    if let Some(entry) = state.active.remove(key) {
        if !key.is_empty() {
            state.insert_finished(FinishedOperationKey {
                operation_id: key.to_string(),
                repo_id: entry.repo_id,
                session_generation: entry.session_generation,
            });
        }
    }
}

/// 按 `(operation_id, repo_id, session_generation)` 精确取消真实在途仓库操作（C-R1-P1-08）：
/// - 单一临界区 + 严格单向锁序（`shared_active_operation_registry` -> `cli_writer::shared_sync_registry`）；
/// - 活跃条目与提前取消记录均绑定 `(repo_id, session_generation)`，彻底防止跨仓/跨会话误取消或误消费；
/// - 命中已进入 `Finalizing` 或终态的同步操作时，绝不触发取消且返回 `AlreadyFinished`（R1-P1-08）。
pub fn cancel_repo_operation_for_session(
    operation_id: &str,
    repo_id: Option<&str>,
    session_generation: Option<u64>,
) -> Result<OperationCancelStatus, ipc::AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "Operation cancellation requires a non-empty operation_id",
        ));
    }
    let expected_repo = repo_id.map(str::trim).filter(|s| !s.is_empty());
    let expected_gen = session_generation.filter(|&g| g > 0);

    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;

    if let Some(entry) = state.active.get(key) {
        if let Some(req_repo) = expected_repo {
            if entry.repo_id != req_repo {
                return Err(ipc::AppError::invalid_input(format!(
                    "Operation '{key}' does not belong to repository '{req_repo}'"
                )));
            }
        }
        if let (Some(req_gen), Some(entry_gen)) = (expected_gen, entry.session_generation) {
            if entry_gen != req_gen {
                return Err(ipc::AppError::invalid_input(format!(
                    "Operation '{key}' belongs to a different repository session generation"
                )));
            }
        }
        if !entry.is_sync {
            entry.token.cancel();
            return Ok(OperationCancelStatus::CancelledActive);
        }
        // 在同一锁区间内裁定同步操作是否已进入 Finalizing 或终态，避免公共取消入口与 Completed 终态帧矛盾
        let sync_outcome = crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
            key,
            expected_repo,
            expected_gen.or(entry.session_generation),
            false,
        )?;
        return match sync_outcome {
            crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing
            | crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal => {
                Ok(OperationCancelStatus::AlreadyFinished)
            }
            crate::git::cli_writer::SyncCancelSignalOutcome::SignalledActive
            | crate::git::cli_writer::SyncCancelSignalOutcome::NotFound => {
                entry.token.cancel();
                Ok(OperationCancelStatus::CancelledActive)
            }
        };
    }

    // 未在 lib.rs 活跃表命中：在持有外层锁的情况下原子裁定同步注册表（兼容绕过 lib.rs 直调 cli_writer 的路径）
    let already_finished_in_lib = state.is_finished_for(key, expected_repo, expected_gen);
    let sync_outcome = crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
        key,
        expected_repo,
        expected_gen,
        !already_finished_in_lib,
    )?;
    match sync_outcome {
        crate::git::cli_writer::SyncCancelSignalOutcome::SignalledActive => {
            Ok(OperationCancelStatus::CancelledActive)
        }
        crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing
        | crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal => {
            Ok(OperationCancelStatus::AlreadyFinished)
        }
        crate::git::cli_writer::SyncCancelSignalOutcome::NotFound => {
            if already_finished_in_lib {
                return Ok(OperationCancelStatus::AlreadyFinished);
            }
            state.insert_pre_cancel(PreCancelledOperationKey {
                operation_id: key.to_string(),
                repo_id: expected_repo.map(ToString::to_string),
                session_generation: expected_gen,
            });
            Ok(OperationCancelStatus::RecordedPreCancel)
        }
    }
}

/// 按 `operation_id` 与可选 `repo_id` 取消真实在途仓库操作（兼容旧签名，委托至 `cancel_repo_operation_for_session`）
pub fn cancel_repo_operation(
    operation_id: &str,
    repo_id: Option<&str>,
) -> Result<OperationCancelStatus, ipc::AppError> {
    cancel_repo_operation_for_session(operation_id, repo_id, None)
}

/// 仅取消指定 `(repo_id, session_generation)` 绑定的活跃写操作与远程同步操作，并清理该会话遗留的提前取消记录（R1-P1-11 / C-R1-P1-08）
pub fn cancel_operations_for_repo_session(repo_id: &str, session_generation: u64) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || session_generation == 0 {
        return 0;
    }
    let mut cancelled_in_lib = 0usize;
    let sync_count = {
        let mut state = lock_mutex(shared_active_operation_registry());
        state.remove_pre_cancels_for_repo_session(trimmed, Some(session_generation));
        for (op_id, entry) in &state.active {
            if entry.repo_id == trimmed && entry.session_generation == Some(session_generation) {
                let is_finalizing = entry.is_sync
                    && matches!(
                        crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
                            op_id,
                            Some(trimmed),
                            Some(session_generation),
                            false,
                        ),
                        Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing)
                            | Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal)
                    );
                if !is_finalizing {
                    entry.token.cancel();
                    cancelled_in_lib = cancelled_in_lib.saturating_add(1);
                }
            }
        }
        crate::git::cli_writer::signal_cancel_syncs_for_repo_session(trimmed, session_generation)
    };
    cancelled_in_lib.max(sync_count)
}

/// 取消指定仓库下所有活跃在途写操作与远程同步操作并清理其提前取消记录（无会话令牌时的兜底按 repo_id 回收）
pub fn cancel_operations_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let sync_count = {
        let mut state = lock_mutex(shared_active_operation_registry());
        state.remove_pre_cancels_for_repo_session(trimmed, None);
        for (op_id, entry) in &state.active {
            if entry.repo_id == trimmed {
                let is_finalizing = entry.is_sync
                    && matches!(
                        crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
                            op_id,
                            Some(trimmed),
                            entry.session_generation,
                            false,
                        ),
                        Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing)
                            | Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal)
                    );
                if !is_finalizing {
                    entry.token.cancel();
                    count = count.saturating_add(1);
                }
            }
        }
        crate::git::cli_writer::signal_cancel_syncs_for_repo(trimmed)
    };
    count.max(sync_count)
}

/// 返回当前注册表内仍处于活跃态的仓库写操作数量（用于验证终态零泄漏）
pub fn active_operation_count() -> usize {
    lock_mutex(shared_active_operation_registry()).active.len()
}

/// 返回当前有界提前取消表中的仓库写操作条目数量
pub fn pre_cancelled_operation_count() -> usize {
    lock_mutex(shared_active_operation_registry())
        .pre_cancelled_set
        .len()
}
