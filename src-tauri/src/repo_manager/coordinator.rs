use super::*;

pub(super) type VersionListenerCallback = Arc<dyn Fn(RepoSnapshotUpdatedEvent) + Send + Sync>;

pub(super) struct RegisteredVersionListener {
    id: u64,
    callback: VersionListenerCallback,
}

/// 全局版本变更监听器集线器（锁内仅复制回调 Arc 列表，锁外执行回调，绝不形成锁反转）
#[derive(Default)]
pub(super) struct VersionListenerHub {
    next_id: AtomicU64,
    listeners: StdMutex<Vec<RegisteredVersionListener>>,
}

impl std::fmt::Debug for VersionListenerHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = lock_mutex(&self.listeners).len();
        f.debug_struct("VersionListenerHub")
            .field("listener_count", &count)
            .finish()
    }
}

impl VersionListenerHub {
    pub(super) fn register<F>(&self, listener: F) -> u64
    where
        F: Fn(RepoSnapshotUpdatedEvent) + Send + Sync + 'static,
    {
        let id = self
            .next_id
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        let mut guard = lock_mutex(&self.listeners);
        guard.push(RegisteredVersionListener {
            id,
            callback: Arc::new(listener),
        });
        id
    }

    pub(super) fn unregister(&self, listener_id: u64) -> bool {
        let mut guard = lock_mutex(&self.listeners);
        let before = guard.len();
        guard.retain(|item| item.id != listener_id);
        guard.len() < before
    }

    pub(super) fn notify(&self, event: RepoSnapshotUpdatedEvent) {
        let callbacks: Vec<VersionListenerCallback> = {
            let guard = lock_mutex(&self.listeners);
            guard
                .iter()
                .map(|item| Arc::clone(&item.callback))
                .collect()
        };
        for callback in callbacks {
            callback(event.clone());
        }
    }
}

/// 独立于 `close_repo()` 生命周期的持久化单调水位与存活句柄弱引用
#[derive(Debug, Default)]
pub(super) struct CoordinatorWatermarks {
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) publish_epoch: u64,
    pub(super) next_read_seq: u64,
    pub(super) latest_index_fingerprint: Option<IndexFingerprint>,
    pub(super) live_handle: Weak<RepoHandle>,
}

/// 规范 `canonical_git_dir`（`repo_id`）对应的持久并发协调条目：
/// 即使调用 `close_repo()`，同仓写队列 `write_mutex` 与单调版本水位仍持久保留，彻底杜绝双写队列与版本回退。
#[derive(Debug)]
pub(super) struct RepoCoordinatorEntry {
    pub(super) write_mutex: Arc<AsyncMutex<()>>,
    pub(super) active_write_count: Arc<AtomicUsize>,
    pub(super) watermarks: StdMutex<CoordinatorWatermarks>,
}

impl RepoCoordinatorEntry {
    pub(super) fn new() -> Self {
        Self {
            write_mutex: Arc::new(AsyncMutex::new(())),
            active_write_count: Arc::new(AtomicUsize::new(0)),
            watermarks: StdMutex::new(CoordinatorWatermarks::default()),
        }
    }

    pub(super) fn upgrade_live_handle(&self) -> Option<Arc<RepoHandle>> {
        let guard = lock_mutex(&self.watermarks);
        guard.live_handle.upgrade()
    }

    pub(super) fn has_active_writes(&self) -> bool {
        self.active_write_count.load(Ordering::SeqCst) > 0
    }

    pub(super) fn next_open_version_hints(&self) -> (u64, u64) {
        let guard = lock_mutex(&self.watermarks);
        let next_state = guard.state_version.saturating_add(1).max(1);
        let next_index = guard.index_version.max(1);
        (next_state, next_index)
    }

    pub(super) fn sync_watermarks(
        &self,
        state_version: u64,
        index_version: u64,
        publish_epoch: u64,
        next_read_seq: u64,
        index_fingerprint: Option<&IndexFingerprint>,
    ) {
        let mut wm = lock_mutex(&self.watermarks);
        let advanced_or_equal = state_version >= wm.state_version;
        if state_version > wm.state_version {
            wm.state_version = state_version;
        }
        if index_version > wm.index_version {
            wm.index_version = index_version;
        }
        if publish_epoch > wm.publish_epoch {
            wm.publish_epoch = publish_epoch;
        }
        if next_read_seq > wm.next_read_seq {
            wm.next_read_seq = next_read_seq;
        }
        if advanced_or_equal {
            if let Some(fp) = index_fingerprint {
                wm.latest_index_fingerprint = Some(fp.clone());
            }
        }
    }
}

/// 活动写任务计数器守卫（确保任务进入/退出或异常终止时准确维护 `active_write_count`）
pub(super) struct ActiveWriteCounterGuard {
    counter: Arc<AtomicUsize>,
}

impl ActiveWriteCounterGuard {
    pub(super) fn enter(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for ActiveWriteCounterGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 单版本按需准备确认基线表默认上限（超出时按有序 BTreeMap LRU 在 O(k log N) 复杂度淘汰最旧预览记录，
/// 且每条记录绑定不可复用的全局单调准备代次凭据，淘汰或同路径重新预览后旧凭据永久失效，P1-R5-03 / P2-R5-03）
pub(super) const DEFAULT_MAX_PREPARED_TARGETS_PER_VERSION: usize = 65_536;

/// 全局单调递增的准备确认代次计数器（跨版本/跨清空/跨 LRU 淘汰永不复位，彻底杜绝旧凭据借尸还魂，P1-R5-03）
pub(super) static NEXT_PREPARED_DISCARD_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 绑定会话代次与准备代次凭据的单个按需确认工作区指纹基线（P1-R5-03 / P1-R8-03）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedWorktreeBaseline {
    pub(crate) session_generation: u64,
    pub(crate) preparation_token: String,
    pub(crate) fingerprint: crate::git::reader::WorktreeTargetFingerprint,
}

#[derive(Debug, Clone)]
struct PreparedWorktreeEntry {
    lru_seq: u64,
    baseline: PreparedWorktreeBaseline,
}

/// 可回收生命周期的同版本按需准备确认基线表（支持 O(k log N) 批量 LRU 淘汰与准备代次凭据绑定，P1-R5-03 / P2-R5-03）
#[derive(Debug, Default)]
pub(super) struct PreparedWorktreeTargetTable {
    next_seq: u64,
    entries: HashMap<String, PreparedWorktreeEntry>,
    lru_order: std::collections::BTreeMap<u64, String>,
    #[cfg(test)]
    max_entries_override: Option<usize>,
}

impl PreparedWorktreeTargetTable {
    pub(super) fn effective_cap(&self) -> usize {
        #[cfg(test)]
        if let Some(cap) = self.max_entries_override {
            return cap.max(1);
        }
        DEFAULT_MAX_PREPARED_TARGETS_PER_VERSION
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.next_seq = 0;
    }

    pub(super) fn get(&self, path: &str) -> Option<&PreparedWorktreeBaseline> {
        self.entries.get(path).map(|entry| &entry.baseline)
    }

    pub(super) fn snapshot_map(&self) -> HashMap<String, PreparedWorktreeBaseline> {
        self.entries
            .iter()
            .map(|(k, entry)| (k.clone(), entry.baseline.clone()))
            .collect()
    }

    /// 登记本批次预览准备的全部工作区目标指纹（含已扫描与未扫描目标）并绑定本次全新准备代次凭据（O(k log N)，P1-R5-03 / P1-R6-01 / P2-R5-03）：
    /// - 无论目标是否已在已发布扫描表中，均统一登记准备代次，确保连续预览或混合批次下旧确认永远无法重放；
    /// - 同一路径重新预览时更新为全新 `preparation_token` 与最新 LRU 序号，使旧凭据立即永久失效；
    /// - 若新增条目导致总数超出上限，利用 `lru_order: BTreeMap<u64, String>` 直接 `pop_first()` 批量弹出最旧记录，避免逐项全表扫描。
    pub(super) fn insert_with_lru(
        &mut self,
        _published: &HashMap<String, crate::git::reader::WorktreeTargetFingerprint>,
        incoming: HashMap<String, crate::git::reader::WorktreeTargetFingerprint>,
        session_generation: u64,
        preparation_token: &str,
    ) -> Result<(), AppError> {
        let cap = self.effective_cap();
        if incoming.len() > cap {
            return Err(AppError::invalid_input(format!(
                "单次预览的目标数量（{}）超过准备代次表容量上限（{cap}），请缩小本次选择范围后分批操作",
                incoming.len()
            )));
        }
        if incoming.is_empty() {
            return Ok(());
        }

        // 先统计新增条目数，并将本批次中已存在于表中的路径从 `lru_order` 摘除旧序号，
        // 这样接下来的 `pop_first()` 弹出的全部都是非本批次最旧记录，单次操作严格 O(log N)。
        let mut incoming_new = 0usize;
        for path in incoming.keys() {
            if let Some(existing) = self.entries.get(path) {
                self.lru_order.remove(&existing.lru_seq);
            } else {
                incoming_new += 1;
            }
        }

        let evict_count = self
            .entries
            .len()
            .saturating_add(incoming_new)
            .saturating_sub(cap);
        for _ in 0..evict_count {
            let Some((_, oldest_key)) = self.lru_order.pop_first() else {
                break;
            };
            self.entries.remove(&oldest_key);
        }

        for (path, fp) in incoming {
            self.next_seq = self.next_seq.saturating_add(1);
            let seq = self.next_seq;
            self.lru_order.insert(seq, path.clone());
            self.entries.insert(
                path,
                PreparedWorktreeEntry {
                    lru_seq: seq,
                    baseline: PreparedWorktreeBaseline {
                        session_generation,
                        preparation_token: preparation_token.to_string(),
                        fingerprint: fp,
                    },
                },
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn set_max_entries_override(&mut self, cap: Option<usize>) {
        self.max_entries_override = cap;
    }
}

/// 仓库运行时可变状态（仅在短期内存互斥锁内读写，绝不跨 `.await` 持有，且严禁持锁调用 `watch::send_replace`）
#[derive(Debug)]
pub(super) struct RepoRuntimeState {
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) publish_epoch: u64,
    pub(super) next_read_seq: u64,
    pub(super) latest_completed_read_seq: u64,
    pub(super) active_write_epoch: Option<u64>,
    pub(super) recovery: RecoveryState,
    pub(super) latest_snapshot: RepoSnapshot,
    pub(super) latest_index_fingerprint: IndexFingerprint,
    pub(super) latest_fixed_index_snapshot: FixedIndexSnapshot,
    pub(super) latest_worktree_fingerprint: String,
    /// 与 `latest_snapshot` 严格同版本原子发布的单文件工作区指纹表（未发布扫描绝不污染，P0-04）
    pub(super) latest_published_worktree_targets:
        Arc<HashMap<String, crate::git::reader::WorktreeTargetFingerprint>>,
    /// 与当前 `(state_version, index_version)` 同版本绑定的可回收按需准备确认基线表（供 `repo_prepare_discard_files`
    /// 在仓库文件数超过扫描缓存上限时按请求路径登记确认基线；支持 LRU 淘汰，发布新快照时原子清空，P2-R3-02 / P1-R4-03）
    pub(super) latest_prepared_worktree_targets: PreparedWorktreeTargetTable,
}

/// 轻量只读预同步 / 恢复扫描代际守卫：仅在异常 Drop 时清理 `active_write_epoch`，不触发递归恢复任务
pub(super) struct SimpleEpochGuard<'a> {
    state: &'a StdMutex<RepoRuntimeState>,
    coordinator: &'a Arc<RepoCoordinatorEntry>,
    disarmed: bool,
}

impl<'a> SimpleEpochGuard<'a> {
    pub(super) fn enter(
        state: &'a StdMutex<RepoRuntimeState>,
        coordinator: &'a Arc<RepoCoordinatorEntry>,
    ) -> Self {
        let (state_ver, index_ver, epoch, read_seq) = {
            let mut guard = lock_mutex(state);
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.active_write_epoch = Some(guard.publish_epoch);
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
            )
        };
        coordinator.sync_watermarks(state_ver, index_ver, epoch, read_seq, None);
        Self {
            state,
            coordinator,
            disarmed: false,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for SimpleEpochGuard<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let (state_ver, index_ver, epoch, read_seq) = {
            let mut guard = lock_mutex(self.state);
            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, read_seq, None);
    }
}

/// 写临界区代际守卫：若写任务被 `abort()`、Future 被提前 Drop 或闭包 panic，
/// 立即标记 `needs_recovery = true` 保存操作身份，并在 Tokio runtime 可用时触发独立受监管终态重扫任务。
pub(super) struct ActiveWriteEpochGuard<'a> {
    pub(super) state: &'a StdMutex<RepoRuntimeState>,
    pub(super) coordinator: &'a Arc<RepoCoordinatorEntry>,
    pub(super) operation_id: String,
    pub(super) disarmed: bool,
}

impl ActiveWriteEpochGuard<'_> {
    pub(super) fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for ActiveWriteEpochGuard<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }

        let reason = if std::thread::panicking() {
            format!(
                "Write operation '{}' panicked before terminal rescan completed",
                self.operation_id
            )
        } else {
            format!(
                "Write operation '{}' was aborted or dropped before terminal rescan completed",
                self.operation_id
            )
        };

        let (state_ver, index_ver, trigger_epoch, read_seq) = {
            let mut guard = lock_mutex(self.state);
            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.recovery.needs_recovery = true;
            guard.recovery.last_failed_op_id = Some(self.operation_id.clone());
            guard.recovery.primary_error = Some(reason);
            guard.recovery.rescan_error = None;
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, trigger_epoch, read_seq, None);

        // 若存在活跃 Tokio runtime 且句柄仍存活，触发独立受监管终态重扫任务
        if let Ok(rt_handle) = tokio::runtime::Handle::try_current() {
            if let Some(repo_handle) = self.coordinator.upgrade_live_handle() {
                let counter_guard = ActiveWriteCounterGuard::enter(Arc::clone(
                    &self.coordinator.active_write_count,
                ));
                rt_handle.spawn(async move {
                    repo_handle
                        .run_supervised_recovery(trigger_epoch, counter_guard)
                        .await;
                });
            }
        }
    }
}
