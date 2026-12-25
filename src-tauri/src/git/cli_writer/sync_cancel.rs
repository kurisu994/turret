//! 同步操作取消信号入口：按仓库/会话/操作定位活动同步并原子标记取消。

use super::clone_registry::lock_std_mutex;
use super::sync_registry::{
    shared_sync_registry, wait_sync_terminal_outcome, SyncCancelSignalOutcome, SyncSessionPhase,
    SyncTerminalOutcome,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use tokio::sync::watch;

/// 取消指定 `operation_id` 对应的活跃远程同步操作（Fetch / Pull / Push）：
/// 触发受监管进程树终止信号并异步等待整个进程组及子孙进程确认退出与终态裁定后返回；
/// - 仅当目标活跃操作最终确实以 `Cancelled` 终态结算时返回 `Ok(true)`（确保取消回执与终态帧 100% 一致）；
/// - 已处于取消中、`Finalizing` 收尾阶段、终态或尚未注册（同时记入有界提前取消表）时幂等返回 `Ok(false)`。
pub async fn cancel_sync(operation_id: &str) -> Result<bool, AppError> {
    let trimmed = operation_id.trim();
    if trimmed.is_empty() || operation_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "Sync cancel operation_id must be non-empty without control characters",
        ));
    }
    let op_id = trimmed.to_string();

    enum SyncCancelDecision {
        AcceptAndWait {
            cancel_token: CancellationToken,
            terminal_rx: watch::Receiver<Option<SyncTerminalOutcome>>,
        },
        DuplicateWait {
            terminal_rx: watch::Receiver<Option<SyncTerminalOutcome>>,
        },
        AlreadyDone,
    }

    let decision = {
        let mut reg = lock_std_mutex(shared_sync_registry());
        if let Some(entry) = reg.active.get_mut(&op_id) {
            match entry.phase {
                SyncSessionPhase::Cancellable => {
                    entry.phase = SyncSessionPhase::Cancelling;
                    SyncCancelDecision::AcceptAndWait {
                        cancel_token: entry.cancel_token.clone(),
                        terminal_rx: entry.terminal_tx.subscribe(),
                    }
                }
                SyncSessionPhase::Cancelling => SyncCancelDecision::DuplicateWait {
                    terminal_rx: entry.terminal_tx.subscribe(),
                },
                SyncSessionPhase::Finalizing => SyncCancelDecision::AlreadyDone,
            }
        } else if reg.terminal_records.contains_key(&op_id) {
            SyncCancelDecision::AlreadyDone
        } else {
            reg.record_early_cancel(&op_id);
            SyncCancelDecision::AlreadyDone
        }
    };

    match decision {
        SyncCancelDecision::AcceptAndWait {
            cancel_token,
            mut terminal_rx,
        } => {
            cancel_token.cancel();
            let outcome = wait_sync_terminal_outcome(&mut terminal_rx).await;
            Ok(outcome == SyncTerminalOutcome::Cancelled)
        }
        SyncCancelDecision::DuplicateWait { mut terminal_rx } => {
            let _ = wait_sync_terminal_outcome(&mut terminal_rx).await;
            Ok(false)
        }
        SyncCancelDecision::AlreadyDone => Ok(false),
    }
}

/// 原子非阻塞触发指定 `operation_id` 的同步操作取消（绑定仓库与会话代次，区分 `Finalizing` / `AlreadyTerminal` / `NotFound`，
/// 可选在未命中时于同一临界区内登记绑定仓库与会话的提前取消；供 `lib.rs` 按固定锁序原子协调，C-R1-P1-08）。
pub fn signal_cancel_sync_atomic_for_session(
    operation_id: &str,
    expected_repo_id: Option<&str>,
    expected_session_generation: Option<u64>,
    record_early_if_missing: bool,
) -> Result<SyncCancelSignalOutcome, AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Ok(SyncCancelSignalOutcome::NotFound);
    }
    let expected_repo = expected_repo_id.map(str::trim).filter(|s| !s.is_empty());
    let expected_gen = expected_session_generation.filter(|&g| g > 0);

    let (outcome, token_to_cancel) = {
        let mut reg = lock_std_mutex(shared_sync_registry());
        if let Some(entry) = reg.active.get_mut(key) {
            if let Some(req_repo) = expected_repo {
                if entry.repo_id != req_repo {
                    return Err(AppError::invalid_input(format!(
                        "Sync operation '{key}' does not belong to repository '{req_repo}'"
                    )));
                }
            }
            if let Some(req_gen) = expected_gen {
                if entry.session_generation != req_gen {
                    return Err(AppError::invalid_input(format!(
                        "Sync operation '{key}' does not belong to repository session generation {req_gen}"
                    )));
                }
            }
            match entry.phase {
                SyncSessionPhase::Cancellable | SyncSessionPhase::Cancelling => {
                    entry.phase = SyncSessionPhase::Cancelling;
                    (
                        SyncCancelSignalOutcome::SignalledActive,
                        Some(entry.cancel_token.clone()),
                    )
                }
                SyncSessionPhase::Finalizing => (SyncCancelSignalOutcome::AlreadyFinalizing, None),
            }
        } else if reg.terminal_records.contains_key(key) {
            (SyncCancelSignalOutcome::AlreadyTerminal, None)
        } else {
            if record_early_if_missing {
                reg.record_early_cancel_scoped(key, expected_repo, expected_gen);
            }
            (SyncCancelSignalOutcome::NotFound, None)
        }
    };

    if let Some(token) = token_to_cancel {
        token.cancel();
    }
    Ok(outcome)
}

/// 原子非阻塞触发指定 `operation_id` 的同步操作取消（兼容无会话代次签名）
pub fn signal_cancel_sync_atomic(
    operation_id: &str,
    expected_repo_id: Option<&str>,
    record_early_if_missing: bool,
) -> Result<SyncCancelSignalOutcome, AppError> {
    signal_cancel_sync_atomic_for_session(
        operation_id,
        expected_repo_id,
        None,
        record_early_if_missing,
    )
}

/// 清除同步注册表有界提前取消表中指定 `operation_id` 的残留记录（供 `lib.rs` 消费提前取消后防残留调用）
pub fn clear_early_sync_cancel(operation_id: &str) {
    let key = operation_id.trim();
    if key.is_empty() {
        return;
    }
    lock_std_mutex(shared_sync_registry()).clear_early_cancel(key);
}

/// 仅清除同步注册表提前取消表中匹配 `(operation_id, repo_id, session_generation)` 的条目（避免误清跨仓同名记录，C-R1-P1-08）
pub fn clear_early_sync_cancel_for_session(
    operation_id: &str,
    repo_id: Option<&str>,
    session_generation: Option<u64>,
) {
    let key = operation_id.trim();
    if key.is_empty() {
        return;
    }
    lock_std_mutex(shared_sync_registry()).clear_early_cancel_scoped(
        key,
        repo_id,
        session_generation,
    );
}

/// 非阻塞触发指定 `operation_id` 活跃同步操作的取消信号（可选校验 `repo_id` 归属，供既有同步桥接调用）
pub fn signal_cancel_sync(
    operation_id: &str,
    expected_repo_id: Option<&str>,
) -> Result<bool, AppError> {
    Ok(matches!(
        signal_cancel_sync_atomic(operation_id, expected_repo_id, false)?,
        SyncCancelSignalOutcome::SignalledActive
    ))
}

/// 非阻塞取消指定 `(repo_id, session_generation)` 精确会话下的全部未进入 `Finalizing` 的活跃远程同步操作：
/// 仅匹配同一打开代次，彻底杜绝旧仓会话延迟回收取消同路径新会话的同步任务（R1-P1-11）。
pub fn signal_cancel_syncs_for_repo_session(repo_id: &str, session_generation: u64) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || session_generation == 0 {
        return 0;
    }
    let tokens: Vec<CancellationToken> = {
        let mut reg = lock_std_mutex(shared_sync_registry());
        reg.active
            .values_mut()
            .filter(|entry| {
                entry.repo_id == trimmed && entry.session_generation == session_generation
            })
            .filter_map(|entry| {
                if matches!(
                    entry.phase,
                    SyncSessionPhase::Cancellable | SyncSessionPhase::Cancelling
                ) {
                    entry.phase = SyncSessionPhase::Cancelling;
                    Some(entry.cancel_token.clone())
                } else {
                    None
                }
            })
            .collect()
    };
    let count = tokens.len();
    for token in tokens {
        token.cancel();
    }
    count
}

/// 非阻塞取消指定 `repo_id` 下的全部未进入 `Finalizing` 的活跃远程同步操作（保持既有公开签名向后兼容）
pub fn signal_cancel_syncs_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let tokens: Vec<CancellationToken> = {
        let mut reg = lock_std_mutex(shared_sync_registry());
        reg.active
            .values_mut()
            .filter(|entry| entry.repo_id == trimmed)
            .filter_map(|entry| {
                if matches!(
                    entry.phase,
                    SyncSessionPhase::Cancellable | SyncSessionPhase::Cancelling
                ) {
                    entry.phase = SyncSessionPhase::Cancelling;
                    Some(entry.cancel_token.clone())
                } else {
                    None
                }
            })
            .collect()
    };
    let count = tokens.len();
    for token in tokens {
        token.cancel();
    }
    count
}

/// 返回当前同步注册表中仍处于活跃态的远程同步操作数量（用于诊断与零泄漏验证）
pub fn active_sync_operation_count() -> usize {
    lock_std_mutex(shared_sync_registry()).active.len()
}

/// 返回指定 `repo_id` 在同步注册表中仍处于活跃态的远程同步操作数量（避免并行测试间全进程计数误报）
pub fn active_sync_operation_count_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    lock_std_mutex(shared_sync_registry())
        .active
        .values()
        .filter(|entry| entry.repo_id == trimmed)
        .count()
}

/// 查询指定 `operation_id` 是否仍在同步注册表中处于活跃态（用于按单测作用域精准核验零残留）
pub fn is_sync_operation_active(operation_id: &str) -> bool {
    let trimmed = operation_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    lock_std_mutex(shared_sync_registry())
        .active
        .contains_key(trimmed)
}
