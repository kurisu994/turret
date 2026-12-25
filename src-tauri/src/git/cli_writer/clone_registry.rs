//! 克隆会话与目标路径注册表：路径锁、终态/早取消记录及会话登记守卫。

use super::{
    EARLY_CLONE_CANCEL_TTL, MAX_BOUNDED_CLONE_TERMINAL_RECORDS, MAX_BOUNDED_EARLY_CLONE_CANCELS,
};
use crate::env_fix::CancellationToken;
use crate::ipc::{AppError, CloneCleanupStatus};
use crate::platform;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Mutex as StdMutex;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::{watch, Notify};

pub(super) static NEXT_CLONE_STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn lock_std_mutex<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 剥离 Windows 扩展长度前缀 `\\?\` / `\\?\UNC\`（纯字符串处理，零平台条件编译）
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc_rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// 将路径规范化为跨平台可比对的正斜杠路径字符串
pub(super) fn normalize_canonical_path_string(path: &Path) -> String {
    let cleaned = strip_windows_verbatim_prefix(path);
    platform::normalize_os_path(&cleaned.to_string_lossy(), platform::current_platform()).git_path
}

/// 判断给定目录是否形如裸 Git 仓库或 Git 管理区（同时包含 `HEAD` 文件、`objects` 目录及 `refs`/`reftable` 目录）
pub(super) fn is_bare_git_repo_dir(dir: &Path) -> bool {
    let head_path = dir.join("HEAD");
    if !head_path.is_file() || !dir.join("objects").is_dir() {
        return false;
    }
    if !(dir.join("refs").is_dir() || dir.join("reftable").is_dir()) {
        return false;
    }
    if dir.join("config").is_file() {
        return true;
    }
    fs::read(&head_path).is_ok_and(|raw| {
        let trimmed = raw.trim_ascii();
        trimmed.starts_with(b"ref:")
            || ((trimmed.len() == 40 || trimmed.len() == 64)
                && trimmed.iter().all(u8::is_ascii_hexdigit))
    })
}

/// 校验最近存在的规范祖先及其全部父级均不位于任何裸仓库或 `.git` 管理目录内（任何建目录动作之前必检）
pub(super) fn ensure_no_bare_repo_or_git_metadata_in_ancestors(
    existing_canonical_dir: &Path,
) -> Result<(), AppError> {
    for ancestor in existing_canonical_dir.ancestors() {
        for comp in ancestor.components() {
            if let Component::Normal(seg) = comp {
                if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                    return Err(AppError::invalid_input(
                        "Target parent directory resolves inside a .git metadata directory",
                    ));
                }
            }
        }
        if is_bare_git_repo_dir(ancestor) {
            return Err(AppError::invalid_input(format!(
                "Target path resides inside a bare Git repository or Git metadata directory '{}'",
                ancestor.display()
            )));
        }
    }
    Ok(())
}

/// 按实际文件系统大小写语义构造目标路径互斥键（不区分大小写卷统一折叠大小写，大小写敏感卷保持精确区分）
pub(super) fn build_target_mutex_key(
    canonical_parent: &Path,
    leaf_name: &str,
    case_sensitive: bool,
) -> String {
    let parent_norm = normalize_canonical_path_string(canonical_parent);
    let raw_key = format!("{parent_norm}\0{leaf_name}");
    if case_sensitive {
        raw_key
    } else {
        raw_key.to_lowercase()
    }
}

/// 规范化目标路径全局互斥表（按规范父目录 + 叶子名键防并发初始化/克隆同一目标）
fn shared_target_path_locks() -> &'static StdMutex<HashMap<String, String>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, String>>> = OnceLock::new();
    LOCKS.get_or_init(|| StdMutex::new(HashMap::new()))
}

#[derive(Debug)]
pub(super) struct TargetPathMutexGuard {
    pub(super) key: String,
    pub(super) operation_id: String,
}

impl TargetPathMutexGuard {
    pub(super) fn try_acquire(
        key: String,
        operation_id: &str,
        display_target: &Path,
    ) -> Result<Self, AppError> {
        let mut locks = lock_std_mutex(shared_target_path_locks());
        if let Some(holder_op) = locks.get(&key) {
            return Err(AppError::repo_conflict(
                format!(
                    "Target path '{}' is already locked by active operation '{holder_op}'",
                    display_target.display()
                ),
                Some(operation_id.to_string()),
                None,
                None,
            ));
        }
        locks.insert(key.clone(), operation_id.to_string());
        Ok(Self {
            key,
            operation_id: operation_id.to_string(),
        })
    }
}

impl Drop for TargetPathMutexGuard {
    fn drop(&mut self) {
        let mut locks = lock_std_mutex(shared_target_path_locks());
        if locks.get(&self.key).map(String::as_str) == Some(self.operation_id.as_str()) {
            locks.remove(&self.key);
        }
    }
}

/// 克隆操作结束后的清理终态摘要（供活跃取消与重复取消幂等查询共享）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CloneTerminalOutcome {
    pub(super) cleanup_status: CloneCleanupStatus,
    pub(super) retained_temp_path: Option<String>,
}

/// 克隆任务在全局注册表中的状态机阶段（保证取消、失败与交付严格互斥）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloneSessionPhase {
    /// 可取消阶段（Preparing / 传输 / Verifying）
    Cancellable,
    /// 已在注册表锁内锁定唯一终态为 Cancelled，正在终止进程树并执行半成品安全清理
    Cancelling,
    /// 已在注册表锁内锁定唯一终态为 Failed，正在终止进程树并清理半成品（禁止继续受理取消）
    Failing,
    /// 已进入不可逆交付阶段（原子无覆盖 rename 与仓库登记），后续取消一律返回 `already_terminal: true`
    Delivering,
}

/// 清理阶段前在注册表锁内锁定的唯一终态裁决
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloneFailureOrCancelAdjudication {
    /// 已锁定唯一终态为 Failed（后续 `cancel_clone` 一律拒收）
    LockedFailed,
    /// 在锁定 Failed 前已被受理取消，唯一终态必须为 Cancelled
    AlreadyCancelled,
}

pub(super) struct CloneActiveEntry {
    pub(super) generation: u64,
    pub(super) phase: CloneSessionPhase,
    pub(super) cancel_token: CancellationToken,
    pub(super) cancelling_notify: Arc<Notify>,
    pub(super) terminal_tx: watch::Sender<Option<CloneTerminalOutcome>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CloneTerminalRecord {
    pub(super) generation: u64,
    pub(super) outcome: CloneTerminalOutcome,
}

#[derive(Default)]
pub(super) struct CloneRegistryState {
    pub(super) next_generation: u64,
    pub(super) active: HashMap<String, CloneActiveEntry>,
    pub(super) terminal_order: VecDeque<(String, u64)>,
    pub(super) terminal_records: HashMap<String, CloneTerminalRecord>,
    pub(super) early_cancel_order: VecDeque<String>,
    early_cancelled: HashMap<String, Instant>,
}

impl CloneRegistryState {
    fn prune_expired_early_cancels(&mut self, now: Instant) {
        while let Some(front) = self.early_cancel_order.front() {
            let expired = self
                .early_cancelled
                .get(front)
                .is_none_or(|ts| now.saturating_duration_since(*ts) >= EARLY_CLONE_CANCEL_TTL);
            if expired {
                if let Some(id) = self.early_cancel_order.pop_front() {
                    self.early_cancelled.remove(&id);
                }
            } else {
                break;
            }
        }
    }

    pub(super) fn record_early_cancel(&mut self, operation_id: &str) {
        let now = Instant::now();
        self.prune_expired_early_cancels(now);
        if self.early_cancelled.contains_key(operation_id) {
            self.early_cancel_order.retain(|id| id != operation_id);
        } else {
            while self.early_cancelled.len() >= MAX_BOUNDED_EARLY_CLONE_CANCELS {
                if let Some(oldest) = self.early_cancel_order.pop_front() {
                    self.early_cancelled.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        self.early_cancel_order.push_back(operation_id.to_string());
        self.early_cancelled.insert(operation_id.to_string(), now);
    }

    fn take_early_cancel(&mut self, operation_id: &str) -> bool {
        let now = Instant::now();
        self.prune_expired_early_cancels(now);
        if self.early_cancelled.remove(operation_id).is_some() {
            self.early_cancel_order.retain(|id| id != operation_id);
            true
        } else {
            false
        }
    }

    pub(super) fn record_terminal(
        &mut self,
        operation_id: &str,
        generation: u64,
        outcome: CloneTerminalOutcome,
    ) {
        if self
            .active
            .get(operation_id)
            .is_some_and(|entry| entry.generation == generation)
        {
            if let Some(entry) = self.active.remove(operation_id) {
                entry.cancelling_notify.notify_waiters();
                let _ = entry.terminal_tx.send(Some(outcome.clone()));
            }
        }
        // 同步移除该 operation_id 的旧 FIFO 队列项，彻底消除复用 ID 时新终态被旧队列项提前淘汰的缺陷
        self.terminal_order.retain(|(id, _)| id != operation_id);
        while self.terminal_records.len() >= MAX_BOUNDED_CLONE_TERMINAL_RECORDS
            && !self.terminal_records.contains_key(operation_id)
        {
            if let Some((oldest_id, oldest_gen)) = self.terminal_order.pop_front() {
                if self
                    .terminal_records
                    .get(&oldest_id)
                    .is_some_and(|rec| rec.generation == oldest_gen)
                {
                    self.terminal_records.remove(&oldest_id);
                }
            } else {
                break;
            }
        }
        self.terminal_order
            .push_back((operation_id.to_string(), generation));
        self.terminal_records.insert(
            operation_id.to_string(),
            CloneTerminalRecord {
                generation,
                outcome,
            },
        );
    }
}

pub(super) fn shared_clone_registry() -> &'static StdMutex<CloneRegistryState> {
    static REGISTRY: OnceLock<StdMutex<CloneRegistryState>> = OnceLock::new();
    REGISTRY.get_or_init(|| StdMutex::new(CloneRegistryState::default()))
}

pub(super) struct CloneSessionRegistrationGuard {
    pub(super) operation_id: String,
    pub(super) generation: u64,
    retained_path_fallback: Option<String>,
    pub(super) finalized: bool,
}

impl CloneSessionRegistrationGuard {
    /// 在首次异步等待之前同步登记克隆会话，并消费可能先到达的有界提前取消记录
    pub(super) fn register(
        operation_id: &str,
    ) -> Result<(Self, CancellationToken, bool), AppError> {
        let mut reg = lock_std_mutex(shared_clone_registry());
        if reg.active.contains_key(operation_id) {
            return Err(AppError::invalid_input(format!(
                "Clone operation_id '{operation_id}' is already active"
            )));
        }
        // 复用既有 operation_id 时同步移除旧终态与旧 FIFO 项，避免新代次被旧 FIFO 提前淘汰
        reg.terminal_records.remove(operation_id);
        reg.terminal_order.retain(|(id, _)| id != operation_id);

        reg.next_generation = reg.next_generation.saturating_add(1);
        let generation = reg.next_generation;
        let pre_cancelled = reg.take_early_cancel(operation_id);
        let cancel_token = CancellationToken::new();
        let phase = if pre_cancelled {
            cancel_token.cancel();
            CloneSessionPhase::Cancelling
        } else {
            CloneSessionPhase::Cancellable
        };
        let (terminal_tx, _rx) = watch::channel(None);
        let cancelling_notify = Arc::new(Notify::new());
        reg.active.insert(
            operation_id.to_string(),
            CloneActiveEntry {
                generation,
                phase,
                cancel_token: cancel_token.clone(),
                cancelling_notify,
                terminal_tx,
            },
        );
        Ok((
            Self {
                operation_id: operation_id.to_string(),
                generation,
                retained_path_fallback: None,
                finalized: false,
            },
            cancel_token,
            pre_cancelled,
        ))
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn set_retained_path_fallback(&mut self, path: Option<String>) {
        self.retained_path_fallback = path;
    }

    /// 原子尝试从 `Cancellable` 切换至 `Delivering`：仅未收到取消请求时返回 `true`
    pub(super) fn try_enter_delivering(&self) -> bool {
        let mut reg = lock_std_mutex(shared_clone_registry());
        let Some(entry) = reg.active.get_mut(&self.operation_id) else {
            return false;
        };
        if entry.generation == self.generation
            && entry.phase == CloneSessionPhase::Cancellable
            && !entry.cancel_token.is_cancelled()
        {
            entry.phase = CloneSessionPhase::Delivering;
            true
        } else {
            false
        }
    }

    /// 在同一注册表锁内原子裁决进入 `Failing` 还是遵循已受理的 `Cancelling`，
    /// 彻底消除失败清理期间 `cancel_clone` 误返回 `accepted=true` 的竞态。
    pub(super) fn lock_failed_or_cancelled(
        &self,
        git_reported_cancelled: bool,
    ) -> CloneFailureOrCancelAdjudication {
        let mut reg = lock_std_mutex(shared_clone_registry());
        let Some(entry) = reg.active.get_mut(&self.operation_id) else {
            return if git_reported_cancelled {
                CloneFailureOrCancelAdjudication::AlreadyCancelled
            } else {
                CloneFailureOrCancelAdjudication::LockedFailed
            };
        };
        if entry.generation != self.generation {
            return CloneFailureOrCancelAdjudication::LockedFailed;
        }
        match entry.phase {
            CloneSessionPhase::Cancelling => CloneFailureOrCancelAdjudication::AlreadyCancelled,
            CloneSessionPhase::Cancellable => {
                if git_reported_cancelled || entry.cancel_token.is_cancelled() {
                    entry.phase = CloneSessionPhase::Cancelling;
                    CloneFailureOrCancelAdjudication::AlreadyCancelled
                } else {
                    entry.phase = CloneSessionPhase::Failing;
                    CloneFailureOrCancelAdjudication::LockedFailed
                }
            }
            CloneSessionPhase::Failing => CloneFailureOrCancelAdjudication::LockedFailed,
            CloneSessionPhase::Delivering => {
                entry.phase = CloneSessionPhase::Failing;
                CloneFailureOrCancelAdjudication::LockedFailed
            }
        }
    }

    pub(super) fn is_cancelling_or_cancelled(&self) -> bool {
        let reg = lock_std_mutex(shared_clone_registry());
        reg.active.get(&self.operation_id).is_some_and(|entry| {
            entry.generation == self.generation
                && (entry.phase == CloneSessionPhase::Cancelling
                    || entry.cancel_token.is_cancelled())
        })
    }

    pub(super) fn finish(&mut self, outcome: CloneTerminalOutcome) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        let mut reg = lock_std_mutex(shared_clone_registry());
        reg.record_terminal(&self.operation_id, self.generation, outcome);
    }
}

impl Drop for CloneSessionRegistrationGuard {
    fn drop(&mut self) {
        if !self.finalized {
            self.finalized = true;
            let fallback_status = if self.retained_path_fallback.is_some() {
                CloneCleanupStatus::RetainedUncertain
            } else {
                CloneCleanupStatus::NotNeeded
            };
            let mut reg = lock_std_mutex(shared_clone_registry());
            reg.record_terminal(
                &self.operation_id,
                self.generation,
                CloneTerminalOutcome {
                    cleanup_status: fallback_status,
                    retained_temp_path: self.retained_path_fallback.clone(),
                },
            );
        }
    }
}
