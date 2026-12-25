//! 远端同步会话注册表：终态记录、提前取消、取消桥接与会话守卫。

use super::clone_registry::lock_std_mutex;
use super::{
    EARLY_SYNC_CANCEL_TTL, MAX_BOUNDED_EARLY_SYNC_CANCELS, MAX_BOUNDED_SYNC_TERMINAL_RECORDS,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use crate::repo_manager::RepoSessionToken;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex as StdMutex;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::watch;

/// 同步会话阶段（在注册表锁内原子推进，确保取消受理与终态结算互斥）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncSessionPhase {
    Cancellable,
    Cancelling,
    Finalizing,
}

/// 同步会话最终实际结算的终态类别（通知 `cancel_sync` 等待方，保证取消回执、命令返回值与终态帧三方严格一致）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncTerminalOutcome {
    Completed,
    Failed,
    Cancelled,
}

/// 跨模块非阻塞同步取消裁定结果（供 `lib.rs` 在单一锁临界区内与普通写操作注册表原子协调）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncCancelSignalOutcome {
    /// 命中处于 `Cancellable` / `Cancelling` 阶段的活跃同步操作并已触发取消信号
    SignalledActive,
    /// 目标同步操作已进入不可逆的 `Finalizing` 收尾阶段，不可再受理取消
    AlreadyFinalizing,
    /// 目标同步操作已达终态并记录于终态缓存
    AlreadyTerminal,
    /// 同步注册表中未找到该 `operation_id`
    NotFound,
}

/// 注册表内单个活跃同步操作条目（绑定 `RepoHandle` 打开会话代次，杜绝旧会话回收误杀新会话同步）
pub(super) struct SyncActiveEntry {
    pub(super) generation: u64,
    pub(super) repo_id: String,
    pub(super) session_generation: u64,
    pub(super) phase: SyncSessionPhase,
    pub(super) cancel_token: CancellationToken,
    pub(super) terminal_tx: watch::Sender<Option<SyncTerminalOutcome>>,
}

/// 同步注册表提前取消记录复合键（绑定仓库与会话代次，防止跨仓/跨会话误消费提前取消，C-R1-P1-08）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct SyncEarlyCancelKey {
    pub(super) operation_id: String,
    pub(super) repo_id: Option<String>,
    pub(super) session_generation: Option<u64>,
}

/// 进程级同步操作取消与终态注册表（全部记忆表严格有界，防止长时运行内存泄漏）
#[derive(Default)]
pub(super) struct SyncRegistryState {
    pub(super) next_generation: u64,
    pub(super) active: HashMap<String, SyncActiveEntry>,
    pub(super) terminal_records: HashMap<String, (u64, SyncTerminalOutcome)>,
    pub(super) terminal_order: VecDeque<(String, u64)>,
    early_cancels: HashMap<SyncEarlyCancelKey, Instant>,
    pub(super) early_cancel_order: VecDeque<(SyncEarlyCancelKey, Instant)>,
}

impl SyncRegistryState {
    fn purge_expired_early_cancels(&mut self, now: Instant) {
        while let Some((key, recorded_at)) = self.early_cancel_order.front() {
            let expired = now.saturating_duration_since(*recorded_at) >= EARLY_SYNC_CANCEL_TTL;
            let stale_entry = self.early_cancels.get(key) != Some(recorded_at);
            if expired || stale_entry {
                let (popped_key, popped_at) = self
                    .early_cancel_order
                    .pop_front()
                    .expect("front checked above");
                if self.early_cancels.get(&popped_key) == Some(&popped_at) {
                    self.early_cancels.remove(&popped_key);
                }
            } else {
                break;
            }
        }
    }

    pub(super) fn record_early_cancel_scoped(
        &mut self,
        operation_id: &str,
        repo_id: Option<&str>,
        session_generation: Option<u64>,
    ) {
        let now = Instant::now();
        self.purge_expired_early_cancels(now);
        let key = SyncEarlyCancelKey {
            operation_id: operation_id.to_string(),
            repo_id: repo_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            session_generation: session_generation.filter(|&g| g > 0),
        };
        while self.early_cancels.len() >= MAX_BOUNDED_EARLY_SYNC_CANCELS
            && !self.early_cancels.contains_key(&key)
        {
            if let Some((oldest_key, oldest_at)) = self.early_cancel_order.pop_front() {
                if self.early_cancels.get(&oldest_key) == Some(&oldest_at) {
                    self.early_cancels.remove(&oldest_key);
                }
            } else {
                break;
            }
        }
        self.early_cancels.insert(key.clone(), now);
        self.early_cancel_order.push_back((key, now));
    }

    pub(super) fn record_early_cancel(&mut self, operation_id: &str) {
        self.record_early_cancel_scoped(operation_id, None, None);
    }

    fn take_early_cancel_scoped(
        &mut self,
        operation_id: &str,
        repo_id: &str,
        session_generation: u64,
    ) -> bool {
        let now = Instant::now();
        self.purge_expired_early_cancels(now);
        // 优先精确匹配 (repo_id, session_generation)，再匹配仅绑定 repo_id，最后匹配通配（兼容直接 cancel_sync(op_id)）
        let candidates = [
            SyncEarlyCancelKey {
                operation_id: operation_id.to_string(),
                repo_id: Some(repo_id.to_string()),
                session_generation: Some(session_generation),
            },
            SyncEarlyCancelKey {
                operation_id: operation_id.to_string(),
                repo_id: Some(repo_id.to_string()),
                session_generation: None,
            },
            SyncEarlyCancelKey {
                operation_id: operation_id.to_string(),
                repo_id: None,
                session_generation: None,
            },
        ];
        for candidate in candidates {
            if let Some(recorded_at) = self.early_cancels.remove(&candidate) {
                self.early_cancel_order.retain(|(k, _)| k != &candidate);
                return now.saturating_duration_since(recorded_at) < EARLY_SYNC_CANCEL_TTL;
            }
        }
        false
    }

    pub(super) fn clear_early_cancel(&mut self, operation_id: &str) {
        self.early_cancels
            .retain(|k, _| k.operation_id != operation_id);
        self.early_cancel_order
            .retain(|(k, _)| k.operation_id != operation_id);
    }

    pub(super) fn clear_early_cancel_scoped(
        &mut self,
        operation_id: &str,
        repo_id: Option<&str>,
        session_generation: Option<u64>,
    ) {
        let norm_repo = repo_id.map(str::trim).filter(|s| !s.is_empty());
        let norm_gen = session_generation.filter(|&g| g > 0);
        let matches_target = |k: &SyncEarlyCancelKey| -> bool {
            if k.operation_id != operation_id {
                return false;
            }
            let repo_ok = match (k.repo_id.as_deref(), norm_repo) {
                (Some(kr), Some(nr)) => kr == nr,
                (None, _) => true,
                (Some(_), None) => true,
            };
            let gen_ok = match (k.session_generation, norm_gen) {
                (Some(kg), Some(ng)) => kg == ng,
                (None, _) => true,
                (Some(_), None) => true,
            };
            repo_ok && gen_ok
        };
        self.early_cancels.retain(|k, _| !matches_target(k));
        self.early_cancel_order.retain(|(k, _)| !matches_target(k));
    }

    pub(super) fn record_terminal(
        &mut self,
        operation_id: &str,
        generation: u64,
        outcome: SyncTerminalOutcome,
    ) {
        if let Some(entry) = self.active.get(operation_id) {
            if entry.generation == generation {
                if let Some(removed) = self.active.remove(operation_id) {
                    let _ = removed.terminal_tx.send_replace(Some(outcome));
                }
            }
        }
        if self.terminal_records.contains_key(operation_id) {
            self.terminal_order.retain(|(id, _)| id != operation_id);
        }
        while self.terminal_records.len() >= MAX_BOUNDED_SYNC_TERMINAL_RECORDS
            && !self.terminal_records.contains_key(operation_id)
        {
            if let Some((oldest_id, oldest_gen)) = self.terminal_order.pop_front() {
                if self
                    .terminal_records
                    .get(&oldest_id)
                    .is_some_and(|(gen_val, _)| *gen_val == oldest_gen)
                {
                    self.terminal_records.remove(&oldest_id);
                }
            } else {
                break;
            }
        }
        self.terminal_order
            .push_back((operation_id.to_string(), generation));
        self.terminal_records
            .insert(operation_id.to_string(), (generation, outcome));
    }
}

pub(super) fn shared_sync_registry() -> &'static StdMutex<SyncRegistryState> {
    static REGISTRY: OnceLock<StdMutex<SyncRegistryState>> = OnceLock::new();
    REGISTRY.get_or_init(|| StdMutex::new(SyncRegistryState::default()))
}

/// 可克隆的同步会话 `Finalizing` 切换柄：允许写闭包在确认写操作成功后同步切入不可逆收尾阶段，
/// 并同步停用外部取消转发桥，杜绝进入 Finalizing 后仍被取消入口误报已接受取消。
#[derive(Clone)]
pub(super) struct SyncSessionFinalizer {
    pub(super) operation_id: String,
    pub(super) generation: u64,
    bridge_disarmed: Arc<AtomicBool>,
}

impl SyncSessionFinalizer {
    /// 原子切入 `Finalizing` 阶段并停用外部取消转发桥（锁内单向推进，永不再回退为取消态）
    pub(super) fn mark_finalizing(&self) {
        self.bridge_disarmed.store(true, Ordering::Release);
        let mut reg = lock_std_mutex(shared_sync_registry());
        if let Some(entry) = reg.active.get_mut(&self.operation_id) {
            if entry.generation == self.generation {
                entry.phase = SyncSessionPhase::Finalizing;
            }
        }
    }
}

/// 同步会话注册守卫（确保完成、失败、取消或提前 Drop 时必定通知取消等待者并释放活跃条目）
pub(super) struct SyncSessionRegistrationGuard {
    pub(super) operation_id: String,
    pub(super) generation: u64,
    bridge_disarmed: Arc<AtomicBool>,
    pub(super) finalized: bool,
}

impl SyncSessionRegistrationGuard {
    /// 在首次异步等待前同步登记同步操作（绑定精确 `session_generation`），并消费提前到达的取消请求或已取消的外部令牌
    pub(super) fn register(
        operation_id: &str,
        repo_id: &str,
        session_generation: u64,
        external_cancel: Option<&CancellationToken>,
    ) -> Result<(Self, CancellationToken, bool), AppError> {
        let mut reg = lock_std_mutex(shared_sync_registry());
        if reg.active.contains_key(operation_id) {
            return Err(AppError::invalid_input(format!(
                "Sync operation_id '{operation_id}' is already active"
            )));
        }
        reg.terminal_records.remove(operation_id);
        reg.terminal_order.retain(|(id, _)| id != operation_id);

        reg.next_generation = reg.next_generation.saturating_add(1);
        let generation = reg.next_generation;
        let pre_cancelled = reg.take_early_cancel_scoped(operation_id, repo_id, session_generation)
            || external_cancel.is_some_and(CancellationToken::is_cancelled);
        let cancel_token = CancellationToken::new();
        let phase = if pre_cancelled {
            cancel_token.cancel();
            SyncSessionPhase::Cancelling
        } else {
            SyncSessionPhase::Cancellable
        };
        let (terminal_tx, _rx) = watch::channel(None);
        reg.active.insert(
            operation_id.to_string(),
            SyncActiveEntry {
                generation,
                repo_id: repo_id.to_string(),
                session_generation,
                phase,
                cancel_token: cancel_token.clone(),
                terminal_tx,
            },
        );
        Ok((
            Self {
                operation_id: operation_id.to_string(),
                generation,
                bridge_disarmed: Arc::new(AtomicBool::new(false)),
                finalized: false,
            },
            cancel_token,
            pre_cancelled,
        ))
    }

    /// 返回与当前会话绑定的 `Finalizing` 原子切换柄
    pub(super) fn finalizer(&self) -> SyncSessionFinalizer {
        SyncSessionFinalizer {
            operation_id: self.operation_id.clone(),
            generation: self.generation,
            bridge_disarmed: Arc::clone(&self.bridge_disarmed),
        }
    }

    /// 返回共享桥接停用标记（供 `CancelBridgeGuard` 在进入 `Finalizing` 后拒绝对 `reg_cancel` 转发取消）
    pub(super) fn bridge_disarmed_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.bridge_disarmed)
    }

    /// 结算同步会话并以真实终态唤醒所有等待退出的 `cancel_sync` 调用方
    pub(super) fn finish(&mut self, outcome: SyncTerminalOutcome) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        self.bridge_disarmed.store(true, Ordering::Release);
        let mut reg = lock_std_mutex(shared_sync_registry());
        reg.record_terminal(&self.operation_id, self.generation, outcome);
    }
}

impl Drop for SyncSessionRegistrationGuard {
    fn drop(&mut self) {
        if !self.finalized {
            self.finalized = true;
            self.bridge_disarmed.store(true, Ordering::Release);
            let mut reg = lock_std_mutex(shared_sync_registry());
            reg.record_terminal(
                &self.operation_id,
                self.generation,
                SyncTerminalOutcome::Failed,
            );
        }
    }
}

/// 轻量取消转发守卫：将外部 `CancellationToken` 与所属 `RepoSessionToken` 的关闭事件桥接到同步注册表令牌，
/// 一旦进入 `Finalizing` 或离开作用域立即停止转发（零 `tokio::select!`）。
pub(super) struct CancelBridgeGuard {
    pub(super) disarmed: Arc<AtomicBool>,
    external_abort: Option<tokio::task::AbortHandle>,
    session_abort: Option<tokio::task::AbortHandle>,
}

impl CancelBridgeGuard {
    pub(super) fn link(
        external: Option<&CancellationToken>,
        session_token: Option<&Arc<RepoSessionToken>>,
        target: &CancellationToken,
        disarmed: Arc<AtomicBool>,
    ) -> Self {
        let external_abort = match external {
            None => None,
            Some(ext) if ext.is_cancelled() => {
                if !disarmed.load(Ordering::Acquire) {
                    target.cancel();
                }
                None
            }
            Some(ext) => {
                let ext_clone = ext.clone();
                let target_clone = target.clone();
                let disarmed_clone = Arc::clone(&disarmed);
                tokio::runtime::Handle::try_current().ok().map(|rt| {
                    rt.spawn(async move {
                        ext_clone.cancelled().await;
                        if !disarmed_clone.load(Ordering::Acquire) {
                            target_clone.cancel();
                        }
                    })
                    .abort_handle()
                })
            }
        };

        let session_abort = match session_token {
            None => None,
            Some(tok) if tok.is_closed() => {
                if !disarmed.load(Ordering::Acquire) {
                    target.cancel();
                }
                None
            }
            Some(tok) => {
                let tok_clone = Arc::clone(tok);
                let target_clone = target.clone();
                let disarmed_clone = Arc::clone(&disarmed);
                tokio::runtime::Handle::try_current().ok().map(|rt| {
                    rt.spawn(async move {
                        tok_clone.closed().await;
                        if !disarmed_clone.load(Ordering::Acquire) {
                            target_clone.cancel();
                        }
                    })
                    .abort_handle()
                })
            }
        };

        Self {
            disarmed,
            external_abort,
            session_abort,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.disarmed.store(true, Ordering::Release);
        if let Some(handle) = self.external_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.session_abort.take() {
            handle.abort();
        }
    }
}

impl Drop for CancelBridgeGuard {
    fn drop(&mut self) {
        self.disarm();
    }
}

pub(super) async fn wait_sync_terminal_outcome(
    terminal_rx: &mut watch::Receiver<Option<SyncTerminalOutcome>>,
) -> SyncTerminalOutcome {
    loop {
        if let Some(outcome) = *terminal_rx.borrow_and_update() {
            return outcome;
        }
        if terminal_rx.changed().await.is_err() {
            return SyncTerminalOutcome::Failed;
        }
    }
}
