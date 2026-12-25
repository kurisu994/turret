//! 克隆对外入口：流式帧推送、测试 Hook 入口、取消与终态等待。

use super::clone_registry::{
    lock_std_mutex, shared_clone_registry, CloneSessionPhase, CloneTerminalOutcome,
};
use super::clone_repo::{clone_repo_internal, wait_clone_terminal_outcome};
use super::clone_staging::{CloneInternalOptions, CloneTestHooks};
use super::write_support::merge_git_env_overrides;
use crate::env_fix::CancellationToken;
use crate::ipc::{
    AppError, CloneCancelRequest, CloneCancelResponse, CloneCleanupStatus, CloneRepoRequest,
    CloneRepoResponse, CloneStreamFrame,
};
use crate::repo_manager::RepoManager;
use std::sync::Arc;
use tokio::sync::watch;

/// 克隆远端 Git 仓库，实时解析 stderr 阶段与进度并推送严格有序、终态互斥的 `CloneStreamFrame` 流
pub async fn clone_repo<F>(
    manager: &RepoManager,
    request: CloneRepoRequest,
    on_frame: F,
) -> Result<CloneRepoResponse, AppError>
where
    F: Fn(CloneStreamFrame) + Send + Sync + 'static,
{
    clone_repo_internal(
        manager,
        request,
        on_frame,
        CloneInternalOptions {
            env_state: Some(manager.env_state().clone()),
            extra_envs: manager.git_env_overrides(),
            ..CloneInternalOptions::default()
        },
    )
    .await
}

/// 仅供集成测试使用的带受控钩子的克隆入口（与生产 `clone_repo` 共用同一状态机、注册表与 `cancel_clone`）
#[doc(hidden)]
pub async fn clone_repo_with_test_hooks<F>(
    manager: &RepoManager,
    request: CloneRepoRequest,
    on_frame: F,
    hooks: CloneTestHooks,
) -> Result<CloneRepoResponse, AppError>
where
    F: Fn(CloneStreamFrame) + Send + Sync + 'static,
{
    let merged_envs = merge_git_env_overrides(manager.git_env_overrides(), &hooks.extra_envs);
    let env_state = hooks
        .env_state
        .or_else(|| Some(manager.env_state().clone()));
    clone_repo_internal(
        manager,
        request,
        on_frame,
        CloneInternalOptions {
            env_state,
            extra_clone_args: hooks.extra_clone_args,
            extra_envs: merged_envs,
            after_verify_start_hook: hooks.after_verify_start_hook,
            before_deliver_hook: hooks.before_deliver_hook,
            before_cleanup_hook: hooks.before_cleanup_hook,
            ..CloneInternalOptions::default()
        },
    )
    .await
}

/// 仅供集成测试等待指定 `operation_id` 进入 `Cancelling` 状态（消除固定时长睡眠竞态）
#[doc(hidden)]
pub async fn wait_for_clone_cancelling(operation_id: &str) -> bool {
    let trimmed = operation_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    loop {
        let maybe_notify = {
            let reg = lock_std_mutex(shared_clone_registry());
            match reg.active.get(trimmed) {
                Some(entry) if entry.phase == CloneSessionPhase::Cancelling => return true,
                Some(entry)
                    if matches!(
                        entry.phase,
                        CloneSessionPhase::Failing | CloneSessionPhase::Delivering
                    ) =>
                {
                    return false;
                }
                Some(entry) => Some(Arc::clone(&entry.cancelling_notify)),
                None => return false,
            }
        };
        let Some(notify) = maybe_notify else {
            return false;
        };
        let notified = notify.notified();
        let mut pinned = std::pin::pin!(notified);
        pinned.as_mut().enable();
        {
            let reg = lock_std_mutex(shared_clone_registry());
            match reg.active.get(trimmed) {
                Some(entry) if entry.phase == CloneSessionPhase::Cancelling => return true,
                Some(entry)
                    if matches!(
                        entry.phase,
                        CloneSessionPhase::Failing | CloneSessionPhase::Delivering
                    ) =>
                {
                    return false;
                }
                None => return false,
                Some(_) => {}
            }
        }
        pinned.await;
    }
}

/// 取消在途克隆任务：触发整棵进程树终止信号，等待进程退出与半成品安全清理完成后回报清理状态；
/// 已确定进入失败流程、交付阶段或已达终态时返回 `accepted: false, already_terminal: true`，重复取消严格幂等；
/// 尚未注册的快速取消同时写入有界提前取消记录，阻止随后到达的同 `operation_id` 克隆继续启动。
pub async fn cancel_clone(request: CloneCancelRequest) -> Result<CloneCancelResponse, AppError> {
    let trimmed = request.operation_id.trim();
    if trimmed.is_empty() || request.operation_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "Clone cancel operation_id must be non-empty without control characters",
        ));
    }
    let op_id = trimmed.to_string();

    enum CancelDecision {
        AcceptAndWait {
            cancel_token: CancellationToken,
            terminal_rx: watch::Receiver<Option<CloneTerminalOutcome>>,
        },
        DuplicateWhileCancelling {
            terminal_rx: watch::Receiver<Option<CloneTerminalOutcome>>,
        },
        AlreadyTerminal(CloneTerminalOutcome),
    }

    let decision = {
        let mut reg = lock_std_mutex(shared_clone_registry());
        if let Some(entry) = reg.active.get_mut(&op_id) {
            match entry.phase {
                CloneSessionPhase::Cancellable => {
                    entry.phase = CloneSessionPhase::Cancelling;
                    entry.cancelling_notify.notify_waiters();
                    CancelDecision::AcceptAndWait {
                        cancel_token: entry.cancel_token.clone(),
                        terminal_rx: entry.terminal_tx.subscribe(),
                    }
                }
                CloneSessionPhase::Cancelling => CancelDecision::DuplicateWhileCancelling {
                    terminal_rx: entry.terminal_tx.subscribe(),
                },
                CloneSessionPhase::Failing | CloneSessionPhase::Delivering => {
                    // 已在注册表锁内锁定进入失败流程或不可逆交付阶段：拒绝再受理取消，避免与 Failed/Completed 终态冲突
                    CancelDecision::AlreadyTerminal(CloneTerminalOutcome {
                        cleanup_status: CloneCleanupStatus::NotNeeded,
                        retained_temp_path: None,
                    })
                }
            }
        } else if let Some(recorded) = reg.terminal_records.get(&op_id).cloned() {
            CancelDecision::AlreadyTerminal(recorded.outcome)
        } else {
            // 尚未登记的快速取消：写入有界提前取消记录，阻止随后启动的同 operation_id 克隆继续执行
            reg.record_early_cancel(&op_id);
            CancelDecision::AlreadyTerminal(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            })
        }
    };

    match decision {
        CancelDecision::AcceptAndWait {
            cancel_token,
            mut terminal_rx,
        } => {
            cancel_token.cancel();
            let outcome = wait_clone_terminal_outcome(&mut terminal_rx).await;
            Ok(CloneCancelResponse {
                operation_id: op_id,
                accepted: true,
                already_terminal: false,
                cleanup_status: outcome.cleanup_status,
                retained_temp_path: outcome.retained_temp_path,
            })
        }
        CancelDecision::DuplicateWhileCancelling { mut terminal_rx } => {
            let outcome = wait_clone_terminal_outcome(&mut terminal_rx).await;
            Ok(CloneCancelResponse {
                operation_id: op_id,
                accepted: false,
                already_terminal: true,
                cleanup_status: outcome.cleanup_status,
                retained_temp_path: outcome.retained_temp_path,
            })
        }
        CancelDecision::AlreadyTerminal(outcome) => Ok(CloneCancelResponse {
            operation_id: op_id,
            accepted: false,
            already_terminal: true,
            cleanup_status: outcome.cleanup_status,
            retained_temp_path: outcome.retained_temp_path,
        }),
    }
}

// ============================================================================
// M1.1 卡片 11B.4：远程同步（Fetch / Pull / Push）前台策略、流式帧与取消注册表
// ============================================================================
