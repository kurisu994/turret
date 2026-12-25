use super::*;

#[derive(Debug, Default)]
pub(super) struct PendingBatch {
    pub(super) event_count: usize,
    first_event_at: Option<TokioInstant>,
    last_event_at: Option<TokioInstant>,
    kind: Option<WatchEventKind>,
    storm_triggered: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ReadyBatch {
    pub(super) event_count: usize,
    pub(super) kind: WatchEventKind,
    pub(super) storm_triggered: bool,
}

pub(super) enum PendingStatus {
    Idle,
    WaitUntil(TokioInstant),
    Ready,
}

pub(super) fn enqueue_accepted_events(
    pending: &StdMutex<PendingBatch>,
    count: usize,
    kind: WatchEventKind,
    storm_threshold: usize,
    now: TokioInstant,
) {
    if count == 0 {
        return;
    }
    let mut guard = lock_mutex(pending);
    if guard.event_count == 0 {
        guard.first_event_at = Some(now);
    }
    guard.event_count = guard.event_count.saturating_add(count);
    guard.last_event_at = Some(now);
    guard.kind = Some(WatchEventKind::merge_batch_kind(guard.kind, kind));
    if guard.event_count >= storm_threshold {
        guard.storm_triggered = true;
    }
}

pub(super) fn inspect_pending_status(
    pending: &StdMutex<PendingBatch>,
    now: TokioInstant,
    debounce_window: Duration,
    max_debounce_wait: Duration,
) -> PendingStatus {
    let guard = lock_mutex(pending);
    if guard.event_count == 0 {
        return PendingStatus::Idle;
    }
    let first_at = guard.first_event_at.unwrap_or(now);
    let last_at = guard.last_event_at.unwrap_or(now);
    let quiet_deadline = last_at + debounce_window;
    let max_deadline = first_at + max_debounce_wait;
    let effective_deadline = quiet_deadline.min(max_deadline);

    if now >= effective_deadline {
        PendingStatus::Ready
    } else {
        PendingStatus::WaitUntil(effective_deadline)
    }
}

pub(super) fn take_pending_batch_locked(pending: &mut PendingBatch) -> Option<ReadyBatch> {
    if pending.event_count == 0 {
        return None;
    }
    let batch = ReadyBatch {
        event_count: pending.event_count,
        kind: pending.kind.unwrap_or(WatchEventKind::Worktree),
        storm_triggered: pending.storm_triggered,
    };
    pending.event_count = 0;
    pending.first_event_at = None;
    pending.last_event_at = None;
    pending.kind = None;
    pending.storm_triggered = false;
    Some(batch)
}

/// 后台阻塞探测在途计数器（用于 `stop_and_wait` 等待全部 `spawn_blocking` 任务彻底退出）
#[derive(Debug)]
pub(super) struct BlockingProbeTracker {
    active_count: StdMutex<usize>,
    tx: watch::Sender<usize>,
}

impl BlockingProbeTracker {
    pub(super) fn new() -> Arc<Self> {
        let (tx, _rx) = watch::channel(0usize);
        Arc::new(Self {
            active_count: StdMutex::new(0),
            tx,
        })
    }

    pub(super) fn enter(self: &Arc<Self>) -> BlockingProbeGuard {
        let mut count = lock_mutex(&self.active_count);
        *count = count.saturating_add(1);
        let _ = self.tx.send_replace(*count);
        drop(count);
        BlockingProbeGuard {
            tracker: Arc::clone(self),
        }
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<usize> {
        self.tx.subscribe()
    }
}

pub(super) struct BlockingProbeGuard {
    tracker: Arc<BlockingProbeTracker>,
}

impl Drop for BlockingProbeGuard {
    fn drop(&mut self) {
        let mut count = lock_mutex(&self.tracker.active_count);
        *count = count.saturating_sub(1);
        let _ = self.tracker.tx.send_replace(*count);
    }
}

/// 后台循环退出守卫：无论正常结束、漂移自停、取消还是 panic，均广播退出通知
pub(super) struct LoopExitGuard {
    pub(super) startup_settled_tx: watch::Sender<bool>,
    pub(super) loop_exited_tx: watch::Sender<bool>,
}

impl LoopExitGuard {
    pub(super) fn mark_startup_settled(&self) {
        let _ = self.startup_settled_tx.send_replace(true);
    }
}

impl Drop for LoopExitGuard {
    fn drop(&mut self) {
        let _ = self.startup_settled_tx.send_replace(true);
        let _ = self.loop_exited_tx.send_replace(true);
    }
}

/// 分离维护的“已成功发布基线 (`published`)”与“最新探测状态 (`observed`)”及失败退避重试状态
#[derive(Debug)]
pub(super) struct ProbeSyncState {
    pub(super) published: Option<ProbeState>,
    pub(super) observed: Option<ProbeState>,
    pub(super) dirty_kind: Option<WatchEventKind>,
    pub(super) consecutive_errors: u32,
    pub(super) next_retry_at: Option<TokioInstant>,
    pub(super) startup_reconciled: bool,
    pub(super) last_probe_incomplete: bool,
    pub(super) last_authoritative_rescan_at: TokioInstant,
}

impl ProbeSyncState {
    pub(super) fn new() -> Self {
        Self {
            published: None,
            observed: None,
            dirty_kind: None,
            consecutive_errors: 0,
            next_retry_at: None,
            startup_reconciled: false,
            last_probe_incomplete: false,
            last_authoritative_rescan_at: TokioInstant::now(),
        }
    }
}

/// 比较两份快照除版本号外的全部业务内容是否一致（与 `RepoHandle::try_commit_read_scan` 保持同源判定）
pub(super) fn snapshot_content_equals(a: &RepoSnapshot, b: &RepoSnapshot) -> bool {
    a.worktree_path == b.worktree_path
        && a.git_dir_path == b.git_dir_path
        && a.head_kind == b.head_kind
        && a.head_branch == b.head_branch
        && a.head_oid == b.head_oid
        && a.operation_kind == b.operation_kind
        && a.operation_step == b.operation_step
        && a.operation_total == b.operation_total
        && a.conflict_count == b.conflict_count
        && a.conflicted_paths == b.conflicted_paths
        && a.files == b.files
        && a.allowed_actions == b.allowed_actions
}

/// 根据快照前后差异（含尚未递增 `index_version` 的 Index 内容指纹变化标志）推断变更事件类型
pub(super) fn infer_snapshot_change_kind_with_index_hint(
    before: &RepoSnapshot,
    after: &RepoSnapshot,
    index_changed: bool,
) -> WatchEventKind {
    let git_meta_changed = index_changed
        || before.index_version != after.index_version
        || before.head_kind != after.head_kind
        || before.head_branch != after.head_branch
        || before.head_oid != after.head_oid
        || before.operation_kind != after.operation_kind
        || before.operation_step != after.operation_step
        || before.operation_total != after.operation_total;
    if git_meta_changed {
        WatchEventKind::GitMetadata
    } else {
        WatchEventKind::Worktree
    }
}

pub(super) fn infer_snapshot_change_kind(
    before: &RepoSnapshot,
    after: &RepoSnapshot,
) -> WatchEventKind {
    infer_snapshot_change_kind_with_index_hint(before, after, false)
}

pub(super) enum PollDecision {
    NoOp,
    Enqueue(WatchEventKind),
}
