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
