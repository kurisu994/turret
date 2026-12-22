//! 仓库注册管理、规范 gitdir 别名收敛、每仓串行写队列与单调版本广播模块

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex as AsyncMutex, OnceCell};

use crate::env_fix::{CancellationToken, EnvFixState};
use crate::git::reader::{
    compute_index_fingerprint, scan_repo_snapshot_with_expected_identity, FixedIndexSnapshot,
    FrozenRepoIdentity, IndexFingerprint, RepoScanResult,
};
use crate::git::state::resolve_git_paths;
use crate::ipc::{sanitize_diagnostic, AppError, AppErrorCode, HeadKind, RepoSnapshot};

/// Tauri 仓库快照版本变更广播事件名（严格符合 Tauri v2 事件命名规范，不含 `.`）
pub const REPO_SNAPSHOT_UPDATED_EVENT: &str = "turret:repo-snapshot-updated";

/// 符号引用最大解析深度（与 `git/state.rs` 保持一致）
const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 获取短期内存互斥锁（遇毒化时平滑恢复内部状态，绝不跨 `.await` 持有）
fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 规范化解析后的仓库身份路径集合
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalRepoPaths {
    /// 经规范化后的工作区根目录
    pub worktree_root: PathBuf,
    /// 经规范化后的 `.git` 元数据目录（linked worktree 指向 `.../worktrees/<name>`）
    pub git_dir: PathBuf,
    /// 经规范化后的共享公共目录
    pub common_dir: PathBuf,
    /// 当前仓库实例是否为 linked worktree
    pub is_linked_worktree: bool,
}

impl CanonicalRepoPaths {
    fn to_frozen_identity(&self) -> FrozenRepoIdentity {
        FrozenRepoIdentity {
            worktree_root: self.worktree_root.clone(),
            git_dir: self.git_dir.clone(),
            common_dir: self.common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
        }
    }
}

/// 测试钩子类型：允许在只读扫描完成与发布前实时身份复核之间注入确定性仓库漂移
type PostScanHook = Box<dyn FnOnce() + Send + 'static>;

/// 单次仓库写操作请求参数（携带操作追踪 ID 与乐观并发版本预期）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOpRequest {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 期望的当前状态版本号，落后或不匹配时拒绝写入并返回 `StaleState`
    pub expected_state_version: Option<u64>,
    /// 期望的当前 Index 版本号，落后或不匹配时拒绝写入并返回 `StaleState`
    pub expected_index_version: Option<u64>,
}

impl WriteOpRequest {
    /// 构造不附带版本预期的写操作请求
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self {
            operation_id: operation_id.into(),
            expected_state_version: None,
            expected_index_version: None,
        }
    }

    /// 设置预期状态版本与预期 Index 版本
    pub fn with_expected_versions(
        mut self,
        expected_state_version: Option<u64>,
        expected_index_version: Option<u64>,
    ) -> Self {
        self.expected_state_version = expected_state_version;
        self.expected_index_version = expected_index_version;
        self
    }
}

/// 传递给写操作异步闭包的仓库上下文（持有写锁期间有效）
#[derive(Debug, Clone)]
pub struct WriteContext {
    pub repo_id: String,
    pub operation_id: String,
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub is_linked_worktree: bool,
    pub env_state: EnvFixState,
    pub cancel: Option<CancellationToken>,
    pub base_state_version: u64,
    pub base_index_version: u64,
}

/// 写操作成功完成后的组合结果（包含业务返回值与终态重读发布的最新快照）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOpOutcome<T> {
    pub value: T,
    pub snapshot: RepoSnapshot,
}

/// 传递给纯只读任务（AI 上下文构造、语法高亮、只读 Diff 等）的上下文（绝不占用写锁）
#[derive(Debug, Clone)]
pub struct ReadonlyContext {
    pub repo_id: String,
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub is_linked_worktree: bool,
    pub env_state: EnvFixState,
    pub snapshot: RepoSnapshot,
    pub fixed_index_snapshot: FixedIndexSnapshot,
    pub cancel: Option<CancellationToken>,
}

/// 只读扫描开始前捕获的读取序号与发布代际票据（用于提交阶段判定并拒收并发迟到旧读响应）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadTicket {
    pub read_seq: u64,
    pub captured_epoch: u64,
    pub captured_state_version: u64,
    pub captured_index_version: u64,
    pub started_during_write: bool,
}

/// 只读扫描尝试提交后的结果摘要
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadCommitOutcome {
    /// 本次只读扫描是否实际触发了版本推进与广播
    pub applied: bool,
    /// 本次只读扫描是否因读取序号落后、代际落后或处于写临界区而被作为迟到响应拒收
    pub rejected_as_stale: bool,
    /// 提交判定完成后的权威最新快照
    pub snapshot: RepoSnapshot,
}

/// 异常写入终止或写后重扫失败后的恢复状态记录
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryState {
    pub needs_recovery: bool,
    pub last_failed_op_id: Option<String>,
    pub primary_error: Option<String>,
    pub rescan_error: Option<String>,
}

/// 仓库状态快照版本变更事件载荷（供 Rust 监听器与 Tauri 前端事件桥接共用）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSnapshotUpdatedEvent {
    pub repo_id: String,
    pub state_version: u64,
    pub index_version: u64,
    pub snapshot: RepoSnapshot,
}

impl RepoSnapshotUpdatedEvent {
    /// 基于权威最新快照构造版本变更事件载荷
    pub fn from_snapshot(snapshot: RepoSnapshot) -> Self {
        Self {
            repo_id: snapshot.repo_id.clone(),
            state_version: snapshot.state_version,
            index_version: snapshot.index_version,
            snapshot,
        }
    }
}

type VersionListenerCallback = Arc<dyn Fn(RepoSnapshotUpdatedEvent) + Send + Sync>;

struct RegisteredVersionListener {
    id: u64,
    callback: VersionListenerCallback,
}

/// 全局版本变更监听器集线器（锁内仅复制回调 Arc 列表，锁外执行回调，绝不形成锁反转）
#[derive(Default)]
struct VersionListenerHub {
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
    fn register<F>(&self, listener: F) -> u64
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

    fn unregister(&self, listener_id: u64) -> bool {
        let mut guard = lock_mutex(&self.listeners);
        let before = guard.len();
        guard.retain(|item| item.id != listener_id);
        guard.len() < before
    }

    fn notify(&self, event: RepoSnapshotUpdatedEvent) {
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
struct CoordinatorWatermarks {
    state_version: u64,
    index_version: u64,
    publish_epoch: u64,
    next_read_seq: u64,
    latest_index_fingerprint: Option<IndexFingerprint>,
    live_handle: Weak<RepoHandle>,
}

/// 规范 `canonical_git_dir`（`repo_id`）对应的持久并发协调条目：
/// 即使调用 `close_repo()`，同仓写队列 `write_mutex` 与单调版本水位仍持久保留，彻底杜绝双写队列与版本回退。
#[derive(Debug)]
struct RepoCoordinatorEntry {
    write_mutex: Arc<AsyncMutex<()>>,
    active_write_count: Arc<AtomicUsize>,
    watermarks: StdMutex<CoordinatorWatermarks>,
}

impl RepoCoordinatorEntry {
    fn new() -> Self {
        Self {
            write_mutex: Arc::new(AsyncMutex::new(())),
            active_write_count: Arc::new(AtomicUsize::new(0)),
            watermarks: StdMutex::new(CoordinatorWatermarks::default()),
        }
    }

    fn upgrade_live_handle(&self) -> Option<Arc<RepoHandle>> {
        let guard = lock_mutex(&self.watermarks);
        guard.live_handle.upgrade()
    }

    fn next_open_version_hints(&self) -> (u64, u64) {
        let guard = lock_mutex(&self.watermarks);
        let next_state = guard.state_version.saturating_add(1).max(1);
        let next_index = guard.index_version.max(1);
        (next_state, next_index)
    }

    fn sync_watermarks(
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
struct ActiveWriteCounterGuard {
    counter: Arc<AtomicUsize>,
}

impl ActiveWriteCounterGuard {
    fn enter(counter: Arc<AtomicUsize>) -> Self {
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
struct RepoRuntimeState {
    state_version: u64,
    index_version: u64,
    publish_epoch: u64,
    next_read_seq: u64,
    latest_completed_read_seq: u64,
    active_write_epoch: Option<u64>,
    recovery: RecoveryState,
    latest_snapshot: RepoSnapshot,
    latest_index_fingerprint: IndexFingerprint,
    latest_fixed_index_snapshot: FixedIndexSnapshot,
    latest_worktree_fingerprint: String,
}

/// 轻量只读预同步 / 恢复扫描代际守卫：仅在异常 Drop 时清理 `active_write_epoch`，不触发递归恢复任务
struct SimpleEpochGuard<'a> {
    state: &'a StdMutex<RepoRuntimeState>,
    coordinator: &'a Arc<RepoCoordinatorEntry>,
    disarmed: bool,
}

impl<'a> SimpleEpochGuard<'a> {
    fn enter(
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

    fn disarm(&mut self) {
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
struct ActiveWriteEpochGuard<'a> {
    state: &'a StdMutex<RepoRuntimeState>,
    coordinator: &'a Arc<RepoCoordinatorEntry>,
    operation_id: String,
    disarmed: bool,
}

impl ActiveWriteEpochGuard<'_> {
    fn disarm(&mut self) {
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

/// 单个物理仓库（按规范 `canonical_git_dir` 唯一标识）的并发协调句柄
#[derive(Debug)]
pub struct RepoHandle {
    repo_id: String,
    canonical_worktree_root: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
    is_linked_worktree: bool,
    env_state: EnvFixState,
    coordinator: Arc<RepoCoordinatorEntry>,
    state: StdMutex<RepoRuntimeState>,
    /// 独立广播串行锁（记录已广播的最高 `state_version`）：
    /// 仅在释放 `state` 锁之后获取，按单调顺序调用 `watch::Sender::send_replace()`，彻底消除锁反转与乱序广播。
    broadcast_lock: StdMutex<u64>,
    snapshot_tx: watch::Sender<RepoSnapshot>,
    version_listeners: Arc<VersionListenerHub>,
}

impl Drop for RepoHandle {
    fn drop(&mut self) {
        let (state_ver, index_ver, epoch, read_seq, fp) = {
            let guard = lock_mutex(&self.state);
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                guard.latest_index_fingerprint.clone(),
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, read_seq, Some(&fp));
    }
}

impl RepoHandle {
    /// 基于持久协调条目复用仍存活的同身份句柄，或按单调递增水位构造新句柄（绝不将版本号回退到 1）
    fn create_or_reuse_with_coordinator(
        canonical: CanonicalRepoPaths,
        mut scan: RepoScanResult,
        env_state: EnvFixState,
        coordinator: Arc<RepoCoordinatorEntry>,
        version_listeners: Arc<VersionListenerHub>,
    ) -> (Arc<Self>, bool) {
        let repo_id = derive_repo_id(&canonical.git_dir);
        let mut wm = lock_mutex(&coordinator.watermarks);

        if let Some(existing) = wm.live_handle.upgrade() {
            if existing.matches_canonical(&canonical) {
                return (existing, true);
            }
        }

        let (init_state_version, init_index_version, init_publish_epoch, init_read_seq) =
            if wm.state_version == 0 {
                (1u64, 1u64, 1u64, 0u64)
            } else {
                let next_state = wm.state_version.saturating_add(1);
                let index_changed = wm
                    .latest_index_fingerprint
                    .as_ref()
                    .is_none_or(|prev| !scan.index_fingerprint.content_equals(prev));
                let next_index = if index_changed {
                    wm.index_version.saturating_add(1)
                } else {
                    wm.index_version.max(1)
                };
                let next_epoch = wm.publish_epoch.saturating_add(1);
                (next_state, next_index, next_epoch, wm.next_read_seq)
            };

        scan.snapshot.state_version = init_state_version;
        scan.snapshot.index_version = init_index_version;
        scan.fixed_index_snapshot.index_version = init_index_version;

        let (snapshot_tx, _rx) = watch::channel(scan.snapshot.clone());
        let runtime_state = RepoRuntimeState {
            state_version: init_state_version,
            index_version: init_index_version,
            publish_epoch: init_publish_epoch,
            next_read_seq: init_read_seq,
            latest_completed_read_seq: init_read_seq,
            active_write_epoch: None,
            recovery: RecoveryState::default(),
            latest_snapshot: scan.snapshot,
            latest_index_fingerprint: scan.index_fingerprint.clone(),
            latest_fixed_index_snapshot: scan.fixed_index_snapshot,
            latest_worktree_fingerprint: scan.worktree_fingerprint,
        };

        wm.state_version = init_state_version;
        wm.index_version = init_index_version;
        wm.publish_epoch = init_publish_epoch;
        wm.next_read_seq = init_read_seq;
        wm.latest_index_fingerprint = Some(scan.index_fingerprint);

        let handle = Arc::new(Self {
            repo_id,
            canonical_worktree_root: canonical.worktree_root,
            canonical_git_dir: canonical.git_dir,
            canonical_common_dir: canonical.common_dir,
            is_linked_worktree: canonical.is_linked_worktree,
            env_state,
            coordinator: Arc::clone(&coordinator),
            state: StdMutex::new(runtime_state),
            broadcast_lock: StdMutex::new(init_state_version),
            snapshot_tx,
            version_listeners,
        });
        wm.live_handle = Arc::downgrade(&handle);
        (handle, false)
    }

    /// 返回仓库稳定唯一标识 `repo_id`
    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    /// 返回规范化后的工作区根目录路径
    pub fn worktree_root(&self) -> &Path {
        &self.canonical_worktree_root
    }

    /// 返回规范化后的 `.git` 目录路径
    pub fn git_dir(&self) -> &Path {
        &self.canonical_git_dir
    }

    /// 返回规范化后的共享公共目录路径
    pub fn common_dir(&self) -> &Path {
        &self.canonical_common_dir
    }

    /// 返回当前仓库是否为 linked worktree
    pub fn is_linked_worktree(&self) -> bool {
        self.is_linked_worktree
    }

    /// 返回当前已发布的 `(state_version, index_version)` 版本号对（不占写锁）
    pub fn current_versions(&self) -> (u64, u64) {
        let guard = lock_mutex(&self.state);
        (guard.state_version, guard.index_version)
    }

    /// 查询当前仓库缓存是否因写任务异常退出或重扫失败而处于需要恢复状态（不占写锁）
    pub fn needs_recovery(&self) -> bool {
        let guard = lock_mutex(&self.state);
        guard.recovery.needs_recovery
    }

    /// 获取当前恢复状态诊断快照（不占写锁）
    pub fn recovery_state(&self) -> RecoveryState {
        let guard = lock_mutex(&self.state);
        guard.recovery.clone()
    }

    /// 获取当前最新缓存的权威状态快照（零 IO、绝不占写锁）
    pub fn latest_snapshot(&self) -> RepoSnapshot {
        let guard = lock_mutex(&self.state);
        guard.latest_snapshot.clone()
    }

    /// 获取当前最新缓存的固定 Index 快照（零 IO、绝不占写锁）
    pub fn latest_fixed_index_snapshot(&self) -> FixedIndexSnapshot {
        let guard = lock_mutex(&self.state);
        guard.latest_fixed_index_snapshot.clone()
    }

    /// 订阅该仓库的单调版本快照广播通道（绝不占写锁）
    pub fn subscribe(&self) -> watch::Receiver<RepoSnapshot> {
        self.snapshot_tx.subscribe()
    }

    fn canonical_paths(&self) -> CanonicalRepoPaths {
        CanonicalRepoPaths {
            worktree_root: self.canonical_worktree_root.clone(),
            git_dir: self.canonical_git_dir.clone(),
            common_dir: self.canonical_common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
        }
    }

    fn frozen_identity(&self) -> FrozenRepoIdentity {
        FrozenRepoIdentity {
            worktree_root: self.canonical_worktree_root.clone(),
            git_dir: self.canonical_git_dir.clone(),
            common_dir: self.canonical_common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
        }
    }

    fn is_write_active(&self) -> bool {
        let guard = lock_mutex(&self.state);
        guard.active_write_epoch.is_some()
    }

    fn sync_watermarks_to_coordinator(&self) {
        let (state_ver, index_ver, epoch, read_seq, fp) = {
            let guard = lock_mutex(&self.state);
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                guard.latest_index_fingerprint.clone(),
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, read_seq, Some(&fp));
    }

    fn matches_canonical(&self, canonical: &CanonicalRepoPaths) -> bool {
        self.canonical_worktree_root == canonical.worktree_root
            && self.canonical_git_dir == canonical.git_dir
            && self.canonical_common_dir == canonical.common_dir
            && self.is_linked_worktree == canonical.is_linked_worktree
            && derive_repo_id(&canonical.git_dir) == self.repo_id
    }

    fn verify_matches_canonical(
        &self,
        canonical: &CanonicalRepoPaths,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        if self.matches_canonical(canonical) {
            return Ok(());
        }
        let (cur_state, cur_index) = self.current_versions();
        Err(AppError::stale_state(
            format!(
                "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                self.repo_id,
                self.canonical_worktree_root.display(),
                self.canonical_git_dir.display(),
                self.canonical_common_dir.display(),
                self.is_linked_worktree,
                canonical.worktree_root.display(),
                canonical.git_dir.display(),
                canonical.common_dir.display(),
                canonical.is_linked_worktree,
            ),
            operation_id,
            Some(cur_state),
            Some(cur_index),
        ))
    }

    fn verify_scan_identity(
        &self,
        scan: &RepoScanResult,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        let actual_repo_id = derive_repo_id(&scan.canonical_git_dir);
        let (fixed_wt, fixed_git, fixed_common, fixed_linked) =
            scan.fixed_index_snapshot.frozen_canonical_identity();
        let matches = scan.canonical_worktree_root == self.canonical_worktree_root
            && scan.canonical_git_dir == self.canonical_git_dir
            && scan.canonical_common_dir == self.canonical_common_dir
            && scan.is_linked_worktree == self.is_linked_worktree
            && fixed_wt == self.canonical_worktree_root.as_path()
            && fixed_git == self.canonical_git_dir.as_path()
            && fixed_common == self.canonical_common_dir.as_path()
            && fixed_linked == self.is_linked_worktree
            && actual_repo_id == self.repo_id
            && scan.snapshot.repo_id == self.repo_id
            && scan.fixed_index_snapshot.repo_id == self.repo_id;

        if matches {
            return Ok(());
        }

        let (cur_state, cur_index) = self.current_versions();
        Err(AppError::stale_state(
            format!(
                "Repository scan identity mismatch for handle '{}': scan repo_id='{}', derived='{}', git_dir='{}' (expected '{}')",
                self.repo_id,
                scan.snapshot.repo_id,
                actual_repo_id,
                scan.canonical_git_dir.display(),
                self.canonical_git_dir.display(),
            ),
            operation_id,
            Some(cur_state),
            Some(cur_index),
        ))
    }

    async fn verify_live_worktree_identity_async(
        &self,
        operation_id: Option<String>,
    ) -> Result<(), AppError> {
        verify_live_canonical_identity_async(
            self.canonical_paths(),
            self.repo_id.clone(),
            operation_id,
            Some(self.current_versions()),
        )
        .await
    }

    /// 释放 `state` 锁之后按单调版本号有序广播新快照并通知全局监听器（杜绝锁反转与旧广播覆盖新广播）
    fn broadcast_snapshot(&self, snapshot: RepoSnapshot) {
        let event = {
            let mut last_broadcast = lock_mutex(&self.broadcast_lock);
            if snapshot.state_version <= *last_broadcast {
                return;
            }
            let _ = self.snapshot_tx.send_replace(snapshot.clone());
            *last_broadcast = snapshot.state_version;
            RepoSnapshotUpdatedEvent::from_snapshot(snapshot)
        };
        self.version_listeners.notify(event);
    }

    /// 在发起只读扫描前分配单调递增读取序号并捕获发布代际票据（用于 `try_commit_read_scan` 拦截迟到旧读）
    pub fn begin_read_ticket(&self) -> ReadTicket {
        let (ticket, state_ver, index_ver, epoch) = {
            let mut guard = lock_mutex(&self.state);
            guard.next_read_seq = guard.next_read_seq.saturating_add(1);
            let ticket = ReadTicket {
                read_seq: guard.next_read_seq,
                captured_epoch: guard.publish_epoch,
                captured_state_version: guard.state_version,
                captured_index_version: guard.index_version,
                started_during_write: guard.active_write_epoch.is_some(),
            };
            (
                ticket,
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
            )
        };
        self.coordinator
            .sync_watermarks(state_ver, index_ver, epoch, ticket.read_seq, None);
        ticket
    }

    /// 尝试提交一次只读扫描结果：
    /// - 首先强校验扫描结果的规范仓库身份与当前句柄完全一致，遇身份漂移立即返回 `Err(StaleState)` 且绝不覆写 `repo_id`；
    /// - 若读期间存在并发写操作、已有更新快照推进了代际或已有更大 `read_seq` 完成提交，自动拒收迟到旧读并返回当前最新快照；
    /// - 若检测到外部进程修改了工作区（含同文件连续编辑）、HEAD 或 `.git/index` 内容，单调递增版本号并在释放状态锁后有序广播；
    /// - 若无实质变化，仅推进 `latest_completed_read_seq` 以拦阻早发迟到读，保持原版本号不虚增。
    pub fn try_commit_read_scan(
        &self,
        ticket: ReadTicket,
        mut scan: RepoScanResult,
    ) -> Result<ReadCommitOutcome, AppError> {
        self.verify_scan_identity(&scan, None)?;
        // P1-02：发布只读快照前同步复核工作区实时规范身份，阻断直接调用 try_commit_read_scan 时的漂移提交
        verify_live_worktree_identity_sync(
            &self.canonical_paths(),
            &self.repo_id,
            None,
            Some(self.current_versions()),
        )?;

        let commit_plan = {
            let mut guard = lock_mutex(&self.state);

            if ticket.started_during_write
                || guard.active_write_epoch.is_some()
                || ticket.captured_epoch != guard.publish_epoch
                || ticket.read_seq <= guard.latest_completed_read_seq
            {
                return Ok(ReadCommitOutcome {
                    applied: false,
                    rejected_as_stale: true,
                    snapshot: guard.latest_snapshot.clone(),
                });
            }

            // 即使本次扫描无内容变化，也推进已完成读取序号，阻断更早发起但迟到返回的扫描覆盖
            guard.latest_completed_read_seq = ticket.read_seq;

            let index_changed = !scan
                .index_fingerprint
                .content_equals(&guard.latest_index_fingerprint);
            let worktree_changed = scan.worktree_fingerprint != guard.latest_worktree_fingerprint;
            let content_changed = !snapshot_content_equals(&scan.snapshot, &guard.latest_snapshot);

            if !index_changed && !worktree_changed && !content_changed {
                return Ok(ReadCommitOutcome {
                    applied: false,
                    rejected_as_stale: false,
                    snapshot: guard.latest_snapshot.clone(),
                });
            }

            let next_state_version = guard.state_version.saturating_add(1);
            let next_index_version = if index_changed {
                guard.index_version.saturating_add(1)
            } else {
                guard.index_version
            };

            scan.snapshot.state_version = next_state_version;
            scan.snapshot.index_version = next_index_version;
            scan.fixed_index_snapshot.index_version = next_index_version;

            guard.state_version = next_state_version;
            guard.index_version = next_index_version;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.latest_snapshot = scan.snapshot.clone();
            guard.latest_index_fingerprint = scan.index_fingerprint.clone();
            guard.latest_fixed_index_snapshot = scan.fixed_index_snapshot;
            guard.latest_worktree_fingerprint = scan.worktree_fingerprint;

            (
                next_state_version,
                next_index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                scan.index_fingerprint,
                scan.snapshot,
            )
        };

        let (next_state, next_index, next_epoch, next_read_seq, fp, snapshot) = commit_plan;
        self.coordinator.sync_watermarks(
            next_state,
            next_index,
            next_epoch,
            next_read_seq,
            Some(&fp),
        );
        self.broadcast_snapshot(snapshot.clone());

        Ok(ReadCommitOutcome {
            applied: true,
            rejected_as_stale: false,
            snapshot,
        })
    }

    /// 执行实时纯只读刷新（绝不获取写锁）：写前校验仓库身份，感知外部工作区/HEAD/Index 写入并按序号与代际守卫安全推进版本
    pub async fn refresh_snapshot(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Snapshot refresh cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.verify_live_worktree_identity_async(None).await?;
        let ticket = self.begin_read_ticket();
        let expected_identity = self.frozen_identity();
        let scan = scan_repo_snapshot_with_expected_identity(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &self.env_state,
            cancel,
        )
        .await?;
        self.verify_live_worktree_identity_async(None).await?;
        let outcome = self.try_commit_read_scan(ticket, scan)?;
        Ok(outcome.snapshot)
    }

    /// 实时只读读取固定 Index 快照（绝不获取写锁，供 AI 上下文等只读消费端使用）
    pub async fn read_fixed_index_snapshot(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<FixedIndexSnapshot, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Fixed index snapshot read cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.verify_live_worktree_identity_async(None).await?;
        let ticket = self.begin_read_ticket();
        let expected_identity = self.frozen_identity();
        let scan = scan_repo_snapshot_with_expected_identity(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &self.env_state,
            cancel,
        )
        .await?;
        self.verify_live_worktree_identity_async(None).await?;
        let _outcome = self.try_commit_read_scan(ticket, scan)?;
        Ok(self.latest_fixed_index_snapshot())
    }

    /// 在不占用写锁的前提下执行纯只读异步任务（供 AI 上下文构造、语法高亮与只读 Diff 使用）
    pub async fn run_readonly_task<T, F, Fut>(
        &self,
        cancel: Option<&CancellationToken>,
        task: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(ReadonlyContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Readonly repository task cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.verify_live_worktree_identity_async(None).await?;

        let (snapshot, fixed_index_snapshot) = {
            let guard = lock_mutex(&self.state);
            (
                guard.latest_snapshot.clone(),
                guard.latest_fixed_index_snapshot.clone(),
            )
        };

        let ctx = ReadonlyContext {
            repo_id: self.repo_id.clone(),
            worktree_root: self.canonical_worktree_root.clone(),
            git_dir: self.canonical_git_dir.clone(),
            common_dir: self.canonical_common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
            env_state: self.env_state.clone(),
            snapshot,
            fixed_index_snapshot,
            cancel: cancel.cloned(),
        };

        task(ctx).await
    }

    /// 在串行写队列内执行强制恢复重扫：校验仓库身份、重读真实盘面、清除 `needs_recovery`、单调推进版本并广播
    pub async fn recover_snapshot(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Repository recovery scan cancelled before acquiring write queue",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let _active_counter =
            ActiveWriteCounterGuard::enter(Arc::clone(&self.coordinator.active_write_count));
        let _write_guard = self.coordinator.write_mutex.lock().await;

        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                None,
                "Repository recovery scan cancelled after acquiring write queue",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        self.recover_snapshot_locked(cancel).await
    }

    async fn run_supervised_recovery(
        self: Arc<Self>,
        expected_trigger_epoch: u64,
        _active_counter: ActiveWriteCounterGuard,
    ) {
        let _write_guard = self.coordinator.write_mutex.lock().await;
        let still_needs = {
            let guard = lock_mutex(&self.state);
            guard.recovery.needs_recovery && guard.publish_epoch == expected_trigger_epoch
        };
        if !still_needs {
            return;
        }
        let _ = self.recover_snapshot_locked(None).await;
    }

    async fn recover_snapshot_locked(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        self.recover_snapshot_locked_with_post_scan_hook(cancel, None)
            .await
    }

    async fn recover_snapshot_locked_with_post_scan_hook(
        &self,
        cancel: Option<&CancellationToken>,
        post_scan_hook: Option<PostScanHook>,
    ) -> Result<RepoSnapshot, AppError> {
        if let Err(err) = self.verify_live_worktree_identity_async(None).await {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                guard.recovery.rescan_error = Some(err.message.clone());
            }
            return Err(err);
        }

        let mut simple_guard = SimpleEpochGuard::enter(&self.state, &self.coordinator);
        let (cur_state, cur_index) = self.current_versions();
        let expected_identity = self.frozen_identity();

        let scan = match scan_repo_snapshot_with_expected_identity(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            cur_state.saturating_add(1),
            cur_index,
            &self.env_state,
            cancel,
        )
        .await
        {
            Ok(scan) => scan,
            Err(err) => {
                let (fb_state, fb_index) = {
                    let mut guard = lock_mutex(&self.state);
                    if guard.recovery.needs_recovery {
                        guard.recovery.rescan_error = Some(err.message.clone());
                    }
                    (guard.state_version, guard.index_version)
                };
                return Err(err.with_latest_versions(Some(fb_state), Some(fb_index)));
            }
        };

        if let Err(err) = self.verify_scan_identity(&scan, None) {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                guard.recovery.rescan_error = Some(err.message.clone());
            }
            return Err(err);
        }

        if let Some(hook) = post_scan_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining recovery post-scan test hook: {err}"
                ))
            })?;
        }

        // P1-02：恢复扫描发布快照前必须执行实时规范身份复核，杜绝扫描后漂移快照被发布
        if let Err(err) = self.verify_live_worktree_identity_async(None).await {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                guard.recovery.rescan_error = Some(err.message.clone());
            }
            return Err(err);
        }

        let snapshot = self.publish_forced_rescan_inner(scan, Some(&mut simple_guard), None);
        Ok(snapshot)
    }

    async fn sync_disk_state_before_write(
        &self,
        operation_id: &str,
        cancel: Option<&CancellationToken>,
        post_scan_hook: Option<PostScanHook>,
    ) -> Result<(), AppError> {
        let mut simple_guard = SimpleEpochGuard::enter(&self.state, &self.coordinator);
        let (cur_state, cur_index) = self.current_versions();
        let expected_identity = self.frozen_identity();

        let mut scan = scan_repo_snapshot_with_expected_identity(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            cur_state.saturating_add(1),
            cur_index,
            &self.env_state,
            cancel,
        )
        .await?;

        self.verify_scan_identity(&scan, Some(operation_id.to_string()))?;

        if let Some(hook) = post_scan_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining pre-write sync post-scan test hook: {err}"
                ))
            })?;
        }

        // P1-02：写前盘面同步发布快照前必须执行实时规范身份复核
        self.verify_live_worktree_identity_async(Some(operation_id.to_string()))
            .await?;

        let publish_plan = {
            let mut guard = lock_mutex(&self.state);
            let index_changed = !scan
                .index_fingerprint
                .content_equals(&guard.latest_index_fingerprint);
            let worktree_changed = scan.worktree_fingerprint != guard.latest_worktree_fingerprint;
            let content_changed = !snapshot_content_equals(&scan.snapshot, &guard.latest_snapshot);

            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.latest_completed_read_seq = guard.next_read_seq;

            if !index_changed && !worktree_changed && !content_changed {
                simple_guard.disarm();
                (
                    guard.state_version,
                    guard.index_version,
                    guard.publish_epoch,
                    guard.next_read_seq,
                    None,
                )
            } else {
                let next_state_version = guard.state_version.saturating_add(1);
                let next_index_version = if index_changed {
                    guard.index_version.saturating_add(1)
                } else {
                    guard.index_version
                };

                scan.snapshot.state_version = next_state_version;
                scan.snapshot.index_version = next_index_version;
                scan.fixed_index_snapshot.index_version = next_index_version;

                guard.state_version = next_state_version;
                guard.index_version = next_index_version;
                guard.latest_snapshot = scan.snapshot.clone();
                guard.latest_index_fingerprint = scan.index_fingerprint.clone();
                guard.latest_fixed_index_snapshot = scan.fixed_index_snapshot;
                guard.latest_worktree_fingerprint = scan.worktree_fingerprint;

                simple_guard.disarm();
                (
                    next_state_version,
                    next_index_version,
                    guard.publish_epoch,
                    guard.next_read_seq,
                    Some((scan.index_fingerprint, scan.snapshot)),
                )
            }
        };

        let (state_ver, index_ver, epoch, read_seq, maybe_published) = publish_plan;
        if let Some((fp, snapshot)) = maybe_published {
            self.coordinator
                .sync_watermarks(state_ver, index_ver, epoch, read_seq, Some(&fp));
            self.broadcast_snapshot(snapshot);
        } else {
            self.coordinator
                .sync_watermarks(state_ver, index_ver, epoch, read_seq, None);
        }

        Ok(())
    }

    /// 在本仓库独立串行写队列中执行写操作：
    /// 1. 持队列锁后实时重验仓库规范身份、恢复状态、实际 HEAD 与 Index 内容指纹，若外部已修改则先推进内部状态再校验预期版本；
    /// 2. 检测外部 `<canonical_git_dir>/index.lock`（存在时返回 `ExternalLock` 且原样保留锁文件）；
    /// 3. 在同一 `state` 互斥锁临界区内原子完成 `needs_recovery` 校验、预期版本校验与进入写代际（杜绝并发读插入）；
    /// 4. 无论成功、失败还是取消，均在释放写锁前校验身份并强制重读真实 HEAD / Index、单调推进版本并在释放状态锁后有序广播；
    /// 5. 若写闭包异常 abort/Drop/panic 或写后重扫失败，立即标记 `needs_recovery` 并保留双重错误与操作身份。
    pub async fn execute_write<T, F, Fut>(
        &self,
        request: WriteOpRequest,
        cancel: Option<&CancellationToken>,
        write_op: F,
    ) -> Result<WriteOpOutcome<T>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        self.execute_write_internal(request, cancel, write_op, None, None)
            .await
    }

    async fn execute_write_internal<T, F, Fut>(
        &self,
        request: WriteOpRequest,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_sync_scan_hook: Option<PostScanHook>,
        post_rescan_hook: Option<PostScanHook>,
    ) -> Result<WriteOpOutcome<T>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        if request.operation_id.trim().is_empty() {
            return Err(AppError::invalid_input(
                "Write operation_id must not be empty",
            ));
        }

        let _active_counter =
            ActiveWriteCounterGuard::enter(Arc::clone(&self.coordinator.active_write_count));
        let _write_guard = self.coordinator.write_mutex.lock().await;

        // 1. 写前队列内重验：先检查是否需要恢复，并采集缓存中的 HEAD 与 Index 指纹
        let (
            cached_state,
            cached_index,
            cached_head_kind,
            cached_head_branch,
            cached_head_oid,
            cached_fp,
        ) = {
            let guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                return Err(build_recovery_required_error(
                    &guard.recovery,
                    &request.operation_id,
                    guard.state_version,
                    guard.index_version,
                ));
            }
            (
                guard.state_version,
                guard.index_version,
                guard.latest_snapshot.head_kind,
                guard.latest_snapshot.head_branch.clone(),
                guard.latest_snapshot.head_oid.clone(),
                guard.latest_index_fingerprint.clone(),
            )
        };

        // 实时重验仓库规范身份 + 磁盘实际 HEAD + 磁盘实际 Index 内容指纹
        let expected_canonical = self.canonical_paths();
        let expected_repo_id = self.repo_id.clone();
        let op_id_for_check = request.operation_id.clone();
        let (disk_index_fp, disk_head) = tokio::task::spawn_blocking(move || {
            verify_live_worktree_identity_sync(
                &expected_canonical,
                &expected_repo_id,
                Some(op_id_for_check),
                Some((cached_state, cached_index)),
            )?;
            let disk_index_fp = compute_index_fingerprint(&expected_canonical.git_dir)?;
            let disk_head =
                probe_disk_head_fast(&expected_canonical.git_dir, &expected_canonical.common_dir)?;
            Ok::<(IndexFingerprint, DiskHeadProbe), AppError>((disk_index_fp, disk_head))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining pre-write repository verification task: {err}"
            ))
        })??;

        let external_index_changed = !disk_index_fp.content_equals(&cached_fp);
        let external_head_changed = match disk_head {
            DiskHeadProbe::Resolved(kind, branch, oid) => {
                kind != cached_head_kind || branch != cached_head_branch || oid != cached_head_oid
            }
            DiskHeadProbe::NeedsFullScan => true,
        };

        if external_index_changed || external_head_changed {
            self.sync_disk_state_before_write(&request.operation_id, cancel, post_sync_scan_hook)
                .await?;
        }

        // 2. 快速校验乐观预期版本（在外部锁检测前提前拦截明显过期版本）
        let (pre_lock_state, pre_lock_index) = {
            let guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                return Err(build_recovery_required_error(
                    &guard.recovery,
                    &request.operation_id,
                    guard.state_version,
                    guard.index_version,
                ));
            }
            validate_expected_versions(&request, guard.state_version, guard.index_version)?;
            (guard.state_version, guard.index_version)
        };

        // 3. 外部 index.lock 检测：存在时原样保留绝不删除，返回可重试的 ExternalLock 错误
        let index_lock_path = self.canonical_git_dir.join("index.lock");
        if fs::symlink_metadata(&index_lock_path).is_ok() {
            let lock_path_str = index_lock_path.to_string_lossy().into_owned();
            let msg = format!(
                "External Git index lock at '{lock_path_str}'; refusing to write or remove it"
            );
            let mut err = AppError::external_lock(msg, Some(lock_path_str))
                .with_latest_versions(Some(pre_lock_state), Some(pre_lock_index));
            err.operation_id = Some(request.operation_id);
            return Err(err);
        }

        // 4. 在同一 state 互斥锁临界区内原子完成 needs_recovery 复核、预期版本校验与进入写代际
        let (mut epoch_guard, base_state, base_index, entered_epoch, entered_read_seq) = {
            let mut guard = lock_mutex(&self.state);
            if guard.recovery.needs_recovery {
                return Err(build_recovery_required_error(
                    &guard.recovery,
                    &request.operation_id,
                    guard.state_version,
                    guard.index_version,
                ));
            }
            validate_expected_versions(&request, guard.state_version, guard.index_version)?;

            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            let entered_epoch = guard.publish_epoch;
            guard.active_write_epoch = Some(entered_epoch);

            let base_state = guard.state_version;
            let base_index = guard.index_version;
            let entered_read_seq = guard.next_read_seq;
            let epoch_guard = ActiveWriteEpochGuard {
                state: &self.state,
                coordinator: &self.coordinator,
                operation_id: request.operation_id.clone(),
                disarmed: false,
            };
            (
                epoch_guard,
                base_state,
                base_index,
                entered_epoch,
                entered_read_seq,
            )
        };
        self.coordinator.sync_watermarks(
            base_state,
            base_index,
            entered_epoch,
            entered_read_seq,
            None,
        );

        // 5. 写前取消检测或执行异步写任务
        let write_result: Result<T, AppError> =
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                let msg = format!(
                    "Write operation '{}' was cancelled before execution",
                    request.operation_id
                );
                Err(AppError::cancelled(
                    Some(request.operation_id.clone()),
                    msg,
                    None,
                    None,
                ))
            } else {
                let ctx = WriteContext {
                    repo_id: self.repo_id.clone(),
                    operation_id: request.operation_id.clone(),
                    worktree_root: self.canonical_worktree_root.clone(),
                    git_dir: self.canonical_git_dir.clone(),
                    common_dir: self.canonical_common_dir.clone(),
                    is_linked_worktree: self.is_linked_worktree,
                    env_state: self.env_state.clone(),
                    cancel: cancel.cloned(),
                    base_state_version: base_state,
                    base_index_version: base_index,
                };
                write_op(ctx).await
            };

        // 6. 三种终态（成功 / 失败 / 取消）一律在释放写锁前校验身份并强制重读真实 HEAD / Index
        //    注意：终态重读不透传 cancel，确保即使写操作被取消也必定完成权威重扫与版本推进；
        //    P1-02：重扫完成后、发布快照前再次执行实时规范身份复核，严禁将漂移快照写入缓存并广播。
        let rescan_result = match self
            .verify_live_worktree_identity_async(Some(request.operation_id.clone()))
            .await
        {
            Ok(()) => {
                let expected_identity = self.frozen_identity();
                match scan_repo_snapshot_with_expected_identity(
                    &self.repo_id,
                    &self.canonical_worktree_root,
                    Some(&expected_identity),
                    base_state.saturating_add(1),
                    base_index,
                    &self.env_state,
                    None,
                )
                .await
                {
                    Ok(scan) => {
                        match self.verify_scan_identity(&scan, Some(request.operation_id.clone())) {
                            Ok(()) => {
                                let hook_res = if let Some(hook) = post_rescan_hook {
                                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                                        AppError::internal_error(format!(
                                            "Failed joining post-write rescan test hook: {err}"
                                        ))
                                    })
                                } else {
                                    Ok(())
                                };
                                match hook_res {
                                    Ok(()) => self
                                        .verify_live_worktree_identity_async(Some(
                                            request.operation_id.clone(),
                                        ))
                                        .await
                                        .map(|()| scan),
                                    Err(hook_err) => Err(hook_err),
                                }
                            }
                            Err(identity_err) => Err(identity_err),
                        }
                    }
                    Err(scan_err) => Err(scan_err),
                }
            }
            Err(identity_err) => Err(identity_err),
        };

        match rescan_result {
            Ok(scan) => {
                let latest_snapshot =
                    self.publish_forced_rescan_inner(scan, None, Some(&mut epoch_guard));
                let latest_state = latest_snapshot.state_version;
                let latest_index = latest_snapshot.index_version;
                match write_result {
                    Ok(value) => Ok(WriteOpOutcome {
                        value,
                        snapshot: latest_snapshot,
                    }),
                    Err(mut err) => {
                        if err.operation_id.is_none() {
                            err.operation_id = Some(request.operation_id);
                        }
                        Err(err.with_latest_versions(Some(latest_state), Some(latest_index)))
                    }
                }
            }
            Err(rescan_err) => {
                let primary_err = write_result.err();
                let (fb_state, fb_index) = self.mark_rescan_failure(
                    &request.operation_id,
                    primary_err.as_ref(),
                    &rescan_err,
                    &mut epoch_guard,
                );
                Err(build_rescan_failure_error(
                    request.operation_id,
                    primary_err,
                    rescan_err,
                    fb_state,
                    fb_index,
                ))
            }
        }
    }

    fn publish_forced_rescan_inner(
        &self,
        mut scan: RepoScanResult,
        simple_guard: Option<&mut SimpleEpochGuard<'_>>,
        write_guard: Option<&mut ActiveWriteEpochGuard<'_>>,
    ) -> RepoSnapshot {
        let publish_plan = {
            let mut guard = lock_mutex(&self.state);

            let next_state_version = guard.state_version.saturating_add(1);
            let index_changed = !scan
                .index_fingerprint
                .content_equals(&guard.latest_index_fingerprint);
            let next_index_version = if index_changed {
                guard.index_version.saturating_add(1)
            } else {
                guard.index_version
            };

            scan.snapshot.state_version = next_state_version;
            scan.snapshot.index_version = next_index_version;
            scan.fixed_index_snapshot.index_version = next_index_version;

            guard.state_version = next_state_version;
            guard.index_version = next_index_version;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.latest_completed_read_seq = guard.next_read_seq;
            guard.active_write_epoch = None;
            guard.recovery = RecoveryState::default();
            guard.latest_snapshot = scan.snapshot.clone();
            guard.latest_index_fingerprint = scan.index_fingerprint.clone();
            guard.latest_fixed_index_snapshot = scan.fixed_index_snapshot;
            guard.latest_worktree_fingerprint = scan.worktree_fingerprint;

            if let Some(sg) = simple_guard {
                sg.disarm();
            }
            if let Some(wg) = write_guard {
                wg.disarm();
            }

            (
                next_state_version,
                next_index_version,
                guard.publish_epoch,
                guard.next_read_seq,
                scan.index_fingerprint,
                scan.snapshot,
            )
        };

        let (next_state, next_index, next_epoch, next_read_seq, fp, snapshot) = publish_plan;
        self.coordinator.sync_watermarks(
            next_state,
            next_index,
            next_epoch,
            next_read_seq,
            Some(&fp),
        );
        self.broadcast_snapshot(snapshot.clone());
        snapshot
    }

    fn mark_rescan_failure(
        &self,
        operation_id: &str,
        primary_err: Option<&AppError>,
        rescan_err: &AppError,
        epoch_guard: &mut ActiveWriteEpochGuard<'_>,
    ) -> (u64, u64) {
        let (fb_state, fb_index, next_epoch, next_read_seq) = {
            let mut guard = lock_mutex(&self.state);
            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.recovery.needs_recovery = true;
            guard.recovery.last_failed_op_id = Some(operation_id.to_string());
            guard.recovery.primary_error = primary_err.map(|e| e.message.clone());
            guard.recovery.rescan_error = Some(rescan_err.message.clone());
            epoch_guard.disarm();
            (
                guard.state_version,
                guard.index_version,
                guard.publish_epoch,
                guard.next_read_seq,
            )
        };
        self.coordinator
            .sync_watermarks(fb_state, fb_index, next_epoch, next_read_seq, None);
        (fb_state, fb_index)
    }
}

/// 全局仓库注册与并发调度管理器（按规范 `canonical_git_dir` 原子收敛同一物理仓库句柄与持久写队列）
#[derive(Debug)]
pub struct RepoManager {
    env_state: EnvFixState,
    registry: StdMutex<HashMap<String, Arc<OnceCell<Arc<RepoHandle>>>>>,
    /// 独立于 `close_repo()` 生命周期的持久协调表：保存每仓唯一写队列、活动写计数、单调版本水位与存活句柄弱引用
    coordinators: StdMutex<HashMap<String, Arc<RepoCoordinatorEntry>>>,
    version_listeners: Arc<VersionListenerHub>,
}

impl Default for RepoManager {
    fn default() -> Self {
        Self::new(EnvFixState::shared().clone())
    }
}

impl RepoManager {
    /// 获取进程级全局共享 `RepoManager` 实例
    pub fn shared() -> &'static Arc<RepoManager> {
        static SHARED: OnceLock<Arc<RepoManager>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(RepoManager::new(EnvFixState::shared().clone())))
    }

    /// 使用指定 `EnvFixState` 构造独立的仓库管理器实例
    pub fn new(env_state: EnvFixState) -> Self {
        Self {
            env_state,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
        }
    }

    /// 构造 `Arc<RepoManager>` 实例
    pub fn new_shared(env_state: EnvFixState) -> Arc<Self> {
        Arc::new(Self::new(env_state))
    }

    fn get_or_create_coordinator(&self, repo_id: &str) -> Arc<RepoCoordinatorEntry> {
        let mut map = lock_mutex(&self.coordinators);
        let entry = map
            .entry(repo_id.to_string())
            .or_insert_with(|| Arc::new(RepoCoordinatorEntry::new()));
        Arc::clone(entry)
    }

    /// 注册仓库快照版本变更全局监听器（供 Tauri 运行时事件发射器或观察者使用），返回可用于注销的监听器 ID
    pub fn register_version_listener<F>(&self, listener: F) -> u64
    where
        F: Fn(RepoSnapshotUpdatedEvent) + Send + Sync + 'static,
    {
        self.version_listeners.register(listener)
    }

    /// 注销已注册的仓库快照版本变更全局监听器
    pub fn unregister_version_listener(&self, listener_id: u64) -> bool {
        self.version_listeners.unregister(listener_id)
    }

    /// 为指定已打开仓库启动轻量版本变更转发异步任务（按单调递增 `state_version` 消费 `watch` 通道，绝不持 borrow 锁回调）
    pub fn spawn_version_forwarder<F>(
        &self,
        repo_id: &str,
        mut forward: F,
    ) -> Result<tokio::task::JoinHandle<()>, AppError>
    where
        F: FnMut(RepoSnapshotUpdatedEvent) + Send + 'static,
    {
        let mut rx = self.subscribe(repo_id)?;
        let handle = tokio::spawn(async move {
            let mut last_forwarded_version = rx.borrow().state_version;
            while rx.changed().await.is_ok() {
                let snapshot = rx.borrow_and_update().clone();
                if snapshot.state_version > last_forwarded_version {
                    last_forwarded_version = snapshot.state_version;
                    forward(RepoSnapshotUpdatedEvent::from_snapshot(snapshot));
                }
            }
        });
        Ok(handle)
    }

    /// 打开本地 Git 仓库并返回共享句柄与最新快照：
    /// 同一物理仓库的工作区根目录、子目录、相对路径或符号链接别名并发打开时原子收敛到同一 `Arc<RepoHandle>`；
    /// 关闭后重开时若旧句柄仍存活/正在写则直接复用同一写队列与句柄，完全关闭后重开也复用同一写队列并保持版本单调递增。
    pub async fn open_repo_handle(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        self.open_repo_handle_internal(path, cancel, None).await
    }

    async fn open_repo_handle_internal(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
        post_scan_hook: Option<PostScanHook>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "Repository open cancelled before path resolution",
                None,
                None,
            ));
        }

        let input_path = path.to_path_buf();
        let canonical =
            tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&input_path))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining canonical repository path resolution task: {err}"
                    ))
                })??;

        let repo_id = derive_repo_id(&canonical.git_dir);
        let coordinator = self.get_or_create_coordinator(&repo_id);

        let cell = {
            let mut map = lock_mutex(&self.registry);
            let slot = map
                .entry(repo_id.clone())
                .or_insert_with(|| Arc::new(OnceCell::new()));
            Arc::clone(slot)
        };

        // 已初始化的仓库直接复用共享句柄（校验身份未漂移，非写期间执行实时只读刷新以感知外部写入）
        if let Some(existing) = cell.get() {
            let handle = Arc::clone(existing);
            handle.verify_matches_canonical(&canonical, None)?;
            let snapshot = if handle.is_write_active() {
                handle.verify_live_worktree_identity_async(None).await?;
                handle.latest_snapshot()
            } else {
                handle.refresh_snapshot(cancel).await?
            };
            return Ok((handle, snapshot));
        }

        let env_state = self.env_state.clone();
        let version_listeners = Arc::clone(&self.version_listeners);
        let init_repo_id = repo_id.clone();
        let init_canonical = canonical.clone();
        let init_coordinator = Arc::clone(&coordinator);
        let reused_live = Arc::new(AtomicBool::new(false));
        let reused_flag = Arc::clone(&reused_live);

        let init_result = cell
            .get_or_try_init(|| async move {
                if let Some(live) = init_coordinator.upgrade_live_handle() {
                    if live.matches_canonical(&init_canonical) {
                        reused_flag.store(true, Ordering::SeqCst);
                        return Ok::<Arc<RepoHandle>, AppError>(live);
                    }
                }

                let (hint_state, hint_index) = init_coordinator.next_open_version_hints();
                let expected_identity = init_canonical.to_frozen_identity();
                let scan = scan_repo_snapshot_with_expected_identity(
                    &init_repo_id,
                    &init_canonical.worktree_root,
                    Some(&expected_identity),
                    hint_state,
                    hint_index,
                    &env_state,
                    cancel,
                )
                .await?;
                verify_initial_scan_identity(&init_canonical, &init_repo_id, &scan)?;

                if let Some(hook) = post_scan_hook {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "Failed joining initial open post-scan test hook: {err}"
                        ))
                    })?;
                }

                // P1-02：首次打开在发布句柄与初始快照前必须执行实时规范身份复核，杜绝打开期漂移建句柄
                verify_live_canonical_identity_async(
                    init_canonical.clone(),
                    init_repo_id.clone(),
                    None,
                    None,
                )
                .await?;

                let (handle, reused) = RepoHandle::create_or_reuse_with_coordinator(
                    init_canonical,
                    scan,
                    env_state,
                    init_coordinator,
                    version_listeners,
                );
                if reused {
                    reused_flag.store(true, Ordering::SeqCst);
                }
                Ok::<Arc<RepoHandle>, AppError>(handle)
            })
            .await;

        match init_result {
            Ok(handle_ref) => {
                let handle = Arc::clone(handle_ref);
                handle.verify_matches_canonical(&canonical, None)?;
                let snapshot = if reused_live.load(Ordering::SeqCst) {
                    if handle.is_write_active() {
                        handle.verify_live_worktree_identity_async(None).await?;
                        handle.latest_snapshot()
                    } else {
                        handle.refresh_snapshot(cancel).await?
                    }
                } else {
                    handle.latest_snapshot()
                };
                Ok((handle, snapshot))
            }
            Err(err) => {
                self.cleanup_uninitialized_slot(&repo_id, &cell);
                Err(err)
            }
        }
    }

    /// 打开本地 Git 仓库并返回当前状态快照
    pub async fn open_repo(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        let (_handle, snapshot) = self.open_repo_handle(path, cancel).await?;
        Ok(snapshot)
    }

    /// 根据 `repo_id` 查找已注册的共享仓库句柄
    pub fn get_handle(&self, repo_id: &str) -> Result<Arc<RepoHandle>, AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::invalid_input("Repository id must not be empty"));
        }
        let cell = {
            let map = lock_mutex(&self.registry);
            map.get(trimmed).cloned()
        };
        cell.and_then(|slot| slot.get().cloned()).ok_or_else(|| {
            AppError::invalid_input(format!("Repository is not registered or open: {trimmed}"))
        })
    }

    /// 获取指定已打开仓库的实时只读快照（不占写锁，自动感知外部写入并按序号与代际守卫推进版本）
    pub async fn get_snapshot(
        &self,
        repo_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = self.get_handle(repo_id)?;
        handle.refresh_snapshot(cancel).await
    }

    /// 实时只读获取指定仓库的固定 Index 快照（绝不占写锁）
    pub async fn read_fixed_index_snapshot(
        &self,
        repo_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<FixedIndexSnapshot, AppError> {
        let handle = self.get_handle(repo_id)?;
        handle.read_fixed_index_snapshot(cancel).await
    }

    /// 订阅指定已打开仓库的单调版本快照广播通道
    pub fn subscribe(&self, repo_id: &str) -> Result<watch::Receiver<RepoSnapshot>, AppError> {
        let handle = self.get_handle(repo_id)?;
        Ok(handle.subscribe())
    }

    /// 列出当前已打开的全部仓库 `repo_id`
    pub fn list_open_repo_ids(&self) -> Vec<String> {
        let map = lock_mutex(&self.registry);
        let mut ids: Vec<String> = map
            .iter()
            .filter_map(|(id, slot)| slot.get().map(|_| id.clone()))
            .collect();
        ids.sort();
        ids
    }

    /// 从打开注册表中移除指定仓库句柄（返回是否实际移除了条目）：
    /// 持久协调表中的同仓写队列 `write_mutex`、单调版本水位与存活句柄关联绝不丢弃，
    /// 确保存在活动写任务或存活句柄时及完全关闭后重开均保持单写队列与版本单调不回退。
    pub fn close_repo(&self, repo_id: &str) -> bool {
        let trimmed = repo_id.trim();
        let removed = {
            let mut map = lock_mutex(&self.registry);
            map.remove(trimmed)
        };
        if let Some(slot) = removed {
            if let Some(handle) = slot.get() {
                handle.sync_watermarks_to_coordinator();
            }
            true
        } else {
            false
        }
    }

    fn cleanup_uninitialized_slot(&self, repo_id: &str, cell: &Arc<OnceCell<Arc<RepoHandle>>>) {
        let mut map = lock_mutex(&self.registry);
        let should_remove = map.get(repo_id).is_some_and(|existing| {
            Arc::ptr_eq(existing, cell)
                && !existing.initialized()
                && Arc::strong_count(existing) == 2
        });
        if should_remove {
            map.remove(repo_id);
        }
    }
}

fn validate_expected_versions(
    request: &WriteOpRequest,
    cur_state: u64,
    cur_index: u64,
) -> Result<(), AppError> {
    if let Some(expected) = request.expected_state_version {
        if expected != cur_state {
            return Err(AppError::stale_state(
                format!(
                    "Stale state_version for '{}': expected {expected}, current {cur_state}",
                    request.operation_id
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }
    }
    if let Some(expected) = request.expected_index_version {
        if expected != cur_index {
            return Err(AppError::stale_state(
                format!(
                    "Stale index_version for '{}': expected {expected}, current {cur_index}",
                    request.operation_id
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }
    }
    Ok(())
}

fn build_recovery_required_error(
    recovery: &RecoveryState,
    operation_id: &str,
    cur_state: u64,
    cur_index: u64,
) -> AppError {
    let mut err = AppError::stale_state(
        format!(
            "Repository cache requires recovery before executing write '{operation_id}'; call recover_snapshot first"
        ),
        Some(operation_id.to_string()),
        Some(cur_state),
        Some(cur_index),
    );
    err.details = Some(serde_json::json!({
        "needsRecovery": true,
        "lastFailedOperationId": recovery.last_failed_op_id,
        "primaryError": recovery.primary_error,
        "rescanError": recovery.rescan_error,
    }));
    err
}

fn build_rescan_failure_error(
    operation_id: String,
    write_err: Option<AppError>,
    rescan_err: AppError,
    fb_state: u64,
    fb_index: u64,
) -> AppError {
    match write_err {
        None => {
            let rescan_code = format!("{:?}", rescan_err.code);
            let rescan_msg = rescan_err.message.clone();
            let details = serde_json::json!({
                "needsRecovery": true,
                "writeSucceeded": true,
                "operationId": operation_id,
                "rescanError": rescan_msg,
                "rescanErrorCode": rescan_code,
                "rescanDetails": rescan_err.details,
            });
            AppError {
                code: rescan_err.code,
                message: sanitize_diagnostic(&format!(
                    "Write operation '{operation_id}' succeeded, but post-write rescan failed and recovery is required: {rescan_msg}"
                )),
                retryable: rescan_err.retryable,
                details: Some(details),
                operation_id: Some(operation_id),
                latest_state_version: Some(fb_state),
                latest_index_version: Some(fb_index),
            }
        }
        Some(primary) => {
            let effective_op_id = primary.operation_id.clone().unwrap_or(operation_id);
            let primary_code_str = format!("{:?}", primary.code);
            let rescan_code_str = format!("{:?}", rescan_err.code);
            let code = if rescan_err.code == AppErrorCode::StaleState {
                AppErrorCode::StaleState
            } else {
                primary.code
            };
            let retryable = primary.retryable || rescan_err.retryable;
            let details = serde_json::json!({
                "needsRecovery": true,
                "writeSucceeded": false,
                "operationId": effective_op_id,
                "primaryError": primary.message,
                "primaryErrorCode": primary_code_str,
                "primaryDetails": primary.details,
                "rescanError": rescan_err.message,
                "rescanErrorCode": rescan_code_str,
                "rescanDetails": rescan_err.details,
            });
            AppError {
                code,
                message: sanitize_diagnostic(&format!(
                    "Write operation '{effective_op_id}' failed ({}) and post-write rescan also failed ({}); recovery is required",
                    primary.message, rescan_err.message
                )),
                retryable,
                details: Some(details),
                operation_id: Some(effective_op_id),
                latest_state_version: Some(fb_state),
                latest_index_version: Some(fb_index),
            }
        }
    }
}

fn verify_initial_scan_identity(
    expected: &CanonicalRepoPaths,
    expected_repo_id: &str,
    scan: &RepoScanResult,
) -> Result<(), AppError> {
    let actual_repo_id = derive_repo_id(&scan.canonical_git_dir);
    let (fixed_wt, fixed_git, fixed_common, fixed_linked) =
        scan.fixed_index_snapshot.frozen_canonical_identity();
    let matches = scan.canonical_worktree_root == expected.worktree_root
        && scan.canonical_git_dir == expected.git_dir
        && scan.canonical_common_dir == expected.common_dir
        && scan.is_linked_worktree == expected.is_linked_worktree
        && fixed_wt == expected.worktree_root.as_path()
        && fixed_git == expected.git_dir.as_path()
        && fixed_common == expected.common_dir.as_path()
        && fixed_linked == expected.is_linked_worktree
        && actual_repo_id == expected_repo_id
        && scan.snapshot.repo_id == expected_repo_id
        && scan.fixed_index_snapshot.repo_id == expected_repo_id;

    if matches {
        return Ok(());
    }

    Err(AppError::stale_state(
        format!(
            "Repository identity drifted during initial open for '{}': expected git_dir='{}', got '{}'",
            expected_repo_id,
            expected.git_dir.display(),
            scan.canonical_git_dir.display(),
        ),
        None,
        None,
        None,
    ))
}

async fn verify_live_canonical_identity_async(
    expected: CanonicalRepoPaths,
    expected_repo_id: String,
    operation_id: Option<String>,
    versions: Option<(u64, u64)>,
) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        verify_live_worktree_identity_sync(&expected, &expected_repo_id, operation_id, versions)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining live repository identity verification task: {err}"
        ))
    })?
}

fn verify_live_worktree_identity_sync(
    expected: &CanonicalRepoPaths,
    expected_repo_id: &str,
    operation_id: Option<String>,
    versions: Option<(u64, u64)>,
) -> Result<(), AppError> {
    let latest_state = versions.map(|v| v.0);
    let latest_index = versions.map(|v| v.1);
    let actual = resolve_canonical_repo_paths(&expected.worktree_root).map_err(|err| {
        AppError::stale_state(
            format!(
                "Repository identity drifted or became unavailable at '{}': {}",
                expected.worktree_root.display(),
                err.message
            ),
            operation_id.clone(),
            latest_state,
            latest_index,
        )
    })?;

    if actual.worktree_root == expected.worktree_root
        && actual.git_dir == expected.git_dir
        && actual.common_dir == expected.common_dir
        && actual.is_linked_worktree == expected.is_linked_worktree
        && derive_repo_id(&actual.git_dir) == expected_repo_id
    {
        return Ok(());
    }

    Err(AppError::stale_state(
        format!(
            "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
            expected_repo_id,
            expected.worktree_root.display(),
            expected.git_dir.display(),
            expected.common_dir.display(),
            expected.is_linked_worktree,
            actual.worktree_root.display(),
            actual.git_dir.display(),
            actual.common_dir.display(),
            actual.is_linked_worktree,
        ),
        operation_id,
        latest_state,
        latest_index,
    ))
}

/// 磁盘实际 HEAD 快速只读探测结果（用于写前队列内零子进程重验，遇非 files 引用后端回退完整扫描）
enum DiskHeadProbe {
    Resolved(HeadKind, Option<String>, Option<String>),
    NeedsFullScan,
}

fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

fn is_valid_oid_bytes(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

fn is_safe_ref_name(target: &str) -> bool {
    if target.is_empty()
        || target.starts_with('/')
        || target.starts_with('\\')
        || target.contains('\0')
        || target.contains('\\')
    {
        return false;
    }
    target
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn parse_symbolic_ref_target_bytes(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii_bytes(raw);
    let is_ref_prefix = trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ref:"));
    if !is_ref_prefix {
        return None;
    }
    let target = trim_ascii_bytes(&trimmed[4..]);
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

fn config_uses_non_files_ref_storage(dir: &Path) -> bool {
    let Ok(bytes) = fs::read(dir.join("config")) else {
        return false;
    };
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close_idx) = line.iter().position(|&b| b == b']') {
                in_extensions =
                    trim_ascii_bytes(&line[1..close_idx]).eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq_idx) = line.iter().position(|&b| b == b'=') {
            let key = trim_ascii_bytes(&line[..eq_idx]);
            if key.eq_ignore_ascii_case(b"refstorage") {
                let raw_val = &line[eq_idx + 1..];
                let without_comment = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                let val = trim_ascii_bytes(without_comment);
                if !val.is_empty() && !val.eq_ignore_ascii_case(b"files") {
                    return true;
                }
            }
        }
    }
    false
}

fn read_loose_ref_bytes_at(base_dir: &Path, ref_name: &str) -> Result<Option<Vec<u8>>, AppError> {
    let mut candidate = base_dir.to_path_buf();
    for segment in ref_name.split('/') {
        candidate.push(segment);
    }
    match fs::read(&candidate) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to read loose ref {}: {err}",
            candidate.display()
        ))),
    }
}

fn lookup_packed_ref_in_file(path: &Path, ref_name: &str) -> Result<Option<String>, AppError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to read packed-refs {}: {err}",
                path.display()
            )));
        }
    };
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b"^") {
            continue;
        }
        if let Some(space_idx) = line.iter().position(|&b| b == b' ') {
            let oid_bytes = &line[..space_idx];
            let name_bytes = &line[space_idx + 1..];
            if name_bytes == ref_name.as_bytes() && is_valid_oid_bytes(oid_bytes) {
                if let Ok(oid) = std::str::from_utf8(oid_bytes) {
                    return Ok(Some(oid.to_ascii_lowercase()));
                }
            }
        }
    }
    Ok(None)
}

fn probe_disk_head_fast(git_dir: &Path, common_dir: &Path) -> Result<DiskHeadProbe, AppError> {
    if git_dir.join("reftable").is_dir()
        || common_dir.join("reftable").is_dir()
        || config_uses_non_files_ref_storage(common_dir)
        || (git_dir != common_dir && config_uses_non_files_ref_storage(git_dir))
    {
        return Ok(DiskHeadProbe::NeedsFullScan);
    }

    let head_path = git_dir.join("HEAD");
    let raw_head = match fs::read(&head_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(DiskHeadProbe::NeedsFullScan),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to read HEAD file {}: {err}",
                head_path.display()
            )));
        }
    };
    let trimmed_head = trim_ascii_bytes(&raw_head);
    if trimmed_head.is_empty() {
        return Ok(DiskHeadProbe::NeedsFullScan);
    }

    if let Some(target_bytes) = parse_symbolic_ref_target_bytes(trimmed_head) {
        if target_bytes == b"refs/heads/.invalid" || target_bytes.ends_with(b"/.invalid") {
            return Ok(DiskHeadProbe::NeedsFullScan);
        }
        let Ok(target_str) = std::str::from_utf8(target_bytes) else {
            return Ok(DiskHeadProbe::NeedsFullScan);
        };
        let head_branch = target_str
            .strip_prefix("refs/heads/")
            .filter(|branch| !branch.is_empty())
            .map(ToString::to_string);

        let mut current = target_str.to_string();
        for _ in 0..MAX_SYMBOLIC_REF_DEPTH {
            if !is_safe_ref_name(&current) {
                return Ok(DiskHeadProbe::NeedsFullScan);
            }

            let loose = match read_loose_ref_bytes_at(git_dir, &current)? {
                Some(bytes) => Some(bytes),
                None if common_dir != git_dir => read_loose_ref_bytes_at(common_dir, &current)?,
                None => None,
            };

            if let Some(loose_bytes) = loose {
                let trimmed = trim_ascii_bytes(&loose_bytes);
                if let Some(next_bytes) = parse_symbolic_ref_target_bytes(trimmed) {
                    let Ok(next_str) = std::str::from_utf8(next_bytes) else {
                        return Ok(DiskHeadProbe::NeedsFullScan);
                    };
                    current = next_str.to_string();
                    continue;
                }
                if is_valid_oid_bytes(trimmed) {
                    if let Ok(oid) = std::str::from_utf8(trimmed) {
                        return Ok(DiskHeadProbe::Resolved(
                            HeadKind::Normal,
                            head_branch,
                            Some(oid.to_ascii_lowercase()),
                        ));
                    }
                }
                return Ok(DiskHeadProbe::NeedsFullScan);
            }

            if let Some(oid) = lookup_packed_ref_in_file(&git_dir.join("packed-refs"), &current)? {
                return Ok(DiskHeadProbe::Resolved(
                    HeadKind::Normal,
                    head_branch,
                    Some(oid),
                ));
            }
            if common_dir != git_dir {
                if let Some(oid) =
                    lookup_packed_ref_in_file(&common_dir.join("packed-refs"), &current)?
                {
                    return Ok(DiskHeadProbe::Resolved(
                        HeadKind::Normal,
                        head_branch,
                        Some(oid),
                    ));
                }
            }

            return Ok(DiskHeadProbe::Resolved(HeadKind::Unborn, head_branch, None));
        }

        return Ok(DiskHeadProbe::NeedsFullScan);
    }

    if is_valid_oid_bytes(trimmed_head) {
        if let Ok(oid) = std::str::from_utf8(trimmed_head) {
            return Ok(DiskHeadProbe::Resolved(
                HeadKind::Detached,
                None,
                Some(oid.to_ascii_lowercase()),
            ));
        }
    }

    Ok(DiskHeadProbe::NeedsFullScan)
}

/// 将任意用户输入路径（工作区根、子目录、相对路径、含 `..` 或符号链接别名）解析为规范的仓库路径集合
pub fn resolve_canonical_repo_paths(input_path: &Path) -> Result<CanonicalRepoPaths, AppError> {
    if input_path.as_os_str().is_empty() {
        return Err(AppError::invalid_input("Repository path must not be empty"));
    }

    let abs_input = if input_path.is_absolute() {
        input_path.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|err| {
            AppError::io_error(format!(
                "Failed to resolve current working directory for '{}': {err}",
                input_path.display()
            ))
        })?;
        cwd.join(input_path)
    };

    let canonical_input = fs::canonicalize(&abs_input).map_err(|err| match err.kind() {
        ErrorKind::NotFound => AppError::invalid_input(format!(
            "Repository path does not exist: {}",
            input_path.display()
        )),
        _ => AppError::io_error(format!(
            "Failed to canonicalize repository path '{}': {err}",
            input_path.display()
        )),
    })?;

    if !canonical_input.is_dir() {
        return Err(AppError::invalid_input(format!(
            "Repository path is not a directory: {}",
            canonical_input.display()
        )));
    }

    let worktree_candidate = find_nearest_git_worktree_root(&canonical_input).ok_or_else(|| {
        AppError::invalid_input(format!(
            "No Git repository (.git) found at or above: {}",
            canonical_input.display()
        ))
    })?;

    let resolved = resolve_git_paths(&worktree_candidate)?;
    let worktree_root = fs::canonicalize(&resolved.worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree root '{}': {err}",
            resolved.worktree_root.display()
        ))
    })?;
    let git_dir = fs::canonicalize(&resolved.git_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize git_dir '{}': {err}",
            resolved.git_dir.display()
        ))
    })?;
    let common_dir = fs::canonicalize(&resolved.common_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize common_dir '{}': {err}",
            resolved.common_dir.display()
        ))
    })?;

    Ok(CanonicalRepoPaths {
        worktree_root,
        git_dir,
        common_dir,
        is_linked_worktree: resolved.is_linked_worktree,
    })
}

/// 从规范化目录向上查找最近的包含 `.git` 条目的工作区根目录
fn find_nearest_git_worktree_root(start_dir: &Path) -> Option<PathBuf> {
    let mut cursor = Some(start_dir);
    while let Some(dir) = cursor {
        let dot_git = dir.join(".git");
        if fs::symlink_metadata(&dot_git).is_ok() {
            return Some(dir.to_path_buf());
        }
        cursor = dir.parent();
    }
    None
}

/// 基于规范 `canonical_git_dir` 生成稳定确定性的仓库唯一标识（`repo-<sha256前32位>`）
pub fn derive_repo_id(canonical_git_dir: &Path) -> String {
    let digest = sha256_hex(canonical_git_dir.as_os_str().as_encoded_bytes());
    format!("repo-{}", &digest[..32])
}

/// 比较两份快照除版本号外的全部业务内容是否完全一致
fn snapshot_content_equals(a: &RepoSnapshot, b: &RepoSnapshot) -> bool {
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

/// 纯 Rust 标准库实现的 FIPS 180-4 SHA-256 哈希（输出 64 位小写十六进制字符串）
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (idx, b) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[idx] = u32::from_be_bytes(*b);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for (&k_i, &w_i) in K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::Component;
    use std::process::Command;
    use std::time::Duration;

    use tokio::sync::{Barrier, Notify};

    use crate::ipc::{FileChangeStatus, FileStatusEntry};
    use crate::platform::strip_inherited_git_env;

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "turret-{prefix}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).expect("create test temp dir");
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn build_multi_thread_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("build multi-thread tokio runtime")
    }

    fn build_current_thread_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread tokio runtime")
    }

    fn has_file_path(snap: &RepoSnapshot, path: &str) -> bool {
        snap.files.iter().any(|f| f.repo_path == path)
    }

    fn find_file<'a>(snap: &'a RepoSnapshot, path: &str) -> Option<&'a FileStatusEntry> {
        snap.files.iter().find(|f| f.repo_path == path)
    }

    /// 严格隔离宿主全局/系统 Git 配置并剥离继承 `GIT_*` 环境变量的测试 Git 执行器
    fn run_git(cwd: &Path, args: &[&str]) {
        let env_state = EnvFixState::new();
        let program = env_state.resolve_git_program(None);
        let null_cfg = if std::env::consts::OS == "windows" {
            "NUL"
        } else {
            "/dev/null"
        };
        let mut cmd = Command::new(program);
        strip_inherited_git_env(&mut cmd);
        cmd.current_dir(cwd)
            .args(args)
            .env("PATH", env_state.merged_path_env())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", null_cfg)
            .env("GIT_CONFIG_SYSTEM", null_cfg)
            .env("GIT_AUTHOR_NAME", "Turret Test")
            .env("GIT_AUTHOR_EMAIL", "test@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Turret Test")
            .env("GIT_COMMITTER_EMAIL", "test@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        let output = cmd.output().expect("spawn git test helper");
        assert!(
            output.status.success(),
            "git {:?} failed in {}: stdout={}, stderr={}",
            args,
            cwd.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_test_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("create repo dir");
        run_git(dir, &["init", "-b", "main"]);
        run_git(dir, &["config", "user.name", "Turret Test"]);
        run_git(dir, &["config", "user.email", "test@turret.local"]);
        fs::write(dir.join("README.md"), "initial\n").expect("write initial README");
        run_git(dir, &["add", "README.md"]);
        run_git(dir, &["commit", "-m", "init commit"]);
    }

    fn init_separate_git_dir_repo(worktree_dir: &Path, separate_git_dir: &Path) {
        fs::create_dir_all(worktree_dir).expect("create separate-git-dir worktree");
        let git_dir_str = separate_git_dir.to_string_lossy().into_owned();
        run_git(
            worktree_dir,
            &["init", "-b", "main", "--separate-git-dir", &git_dir_str],
        );
        run_git(worktree_dir, &["config", "user.name", "Turret Test"]);
        run_git(worktree_dir, &["config", "user.email", "test@turret.local"]);
        fs::write(worktree_dir.join("README.md"), "separate-initial\n")
            .expect("write separate README");
        run_git(worktree_dir, &["add", "README.md"]);
        run_git(worktree_dir, &["commit", "-m", "init separate git dir"]);
    }

    fn create_dir_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
        if std::env::consts::OS == "windows" {
            let status = Command::new("cmd")
                .args(["/C", "mklink", "/D"])
                .arg(link_path)
                .arg(target)
                .status()
                .map_err(|err| format!("spawn cmd mklink failed: {err}"))?;
            if !status.success() {
                return Err(format!("mklink /D failed with status: {status}"));
            }
        } else {
            let status = Command::new("ln")
                .args(["-s"])
                .arg(target)
                .arg(link_path)
                .status()
                .map_err(|err| format!("spawn ln -s failed: {err}"))?;
            if !status.success() {
                return Err(format!("ln -s failed with status: {status}"));
            }
        }
        Ok(())
    }

    /// 计算从 `base` 到 `target` 的相对路径（不修改进程全局 cwd，线程安全）
    fn compute_relative_path(base: &Path, target: &Path) -> Option<PathBuf> {
        let base_comps: Vec<Component<'_>> = base.components().collect();
        let target_comps: Vec<Component<'_>> = target.components().collect();
        let mut common = 0usize;
        while common < base_comps.len()
            && common < target_comps.len()
            && base_comps[common] == target_comps[common]
        {
            common += 1;
        }
        if common == 0 {
            return None;
        }
        let mut rel = PathBuf::new();
        for _ in common..base_comps.len() {
            rel.push("..");
        }
        for comp in &target_comps[common..] {
            rel.push(comp.as_os_str());
        }
        Some(rel)
    }

    #[test]
    fn sha256_matches_nist_test_vectors_and_repo_id_is_deterministic() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        let id1 = derive_repo_id(Path::new("/tmp/turret-sample/.git"));
        let id2 = derive_repo_id(Path::new("/tmp/turret-sample/.git"));
        let id3 = derive_repo_id(Path::new("/tmp/turret-other/.git"));
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
        assert!(id1.starts_with("repo-"));
        assert_eq!(id1.len(), "repo-".len() + 32);
    }

    #[test]
    fn concurrent_open_repo_aliases_converge_to_single_handle_and_repo_id() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("alias-converge");
            let repo_root = tmp.path().join("workspace").join("main-repo");
            init_test_repo(&repo_root);

            let nested_dir = repo_root.join("src").join("deep").join("nested");
            fs::create_dir_all(&nested_dir).expect("create nested subdir");

            let symlink_root = tmp.path().join("link-to-repo-root");
            let symlink_sub = tmp.path().join("link-to-nested-sub");
            let symlink_root_created = create_dir_symlink(&repo_root, &symlink_root).is_ok();
            let symlink_sub_created = create_dir_symlink(&nested_dir, &symlink_sub).is_ok();
            if std::env::consts::OS != "windows" {
                assert!(symlink_root_created, "POSIX symlink to root must succeed");
                assert!(symlink_sub_created, "POSIX symlink to subdir must succeed");
            }

            let dotdot_alias = repo_root
                .join("src")
                .join("..")
                .join("src")
                .join("deep")
                .join("nested");

            let mut alias_paths = vec![repo_root.clone(), nested_dir.clone(), dotdot_alias];
            if symlink_root_created {
                alias_paths.push(symlink_root.clone());
            }
            if symlink_sub_created {
                alias_paths.push(symlink_sub.clone());
            }

            let cwd = std::env::current_dir().expect("read current_dir");
            let canonical_nested = fs::canonicalize(&nested_dir).expect("canonicalize nested");
            if let Some(rel_path) = compute_relative_path(&cwd, &canonical_nested) {
                assert!(!rel_path.is_absolute());
                alias_paths.push(rel_path);
            }

            let manager = RepoManager::new_shared(EnvFixState::new());
            let barrier = Arc::new(Barrier::new(alias_paths.len()));
            let mut tasks = Vec::new();
            for alias in alias_paths {
                let mgr = Arc::clone(&manager);
                let bar = Arc::clone(&barrier);
                tasks.push(tokio::spawn(async move {
                    bar.wait().await;
                    mgr.open_repo_handle(&alias, None).await
                }));
            }

            let mut handles = Vec::new();
            let mut snapshots = Vec::new();
            for task in tasks {
                let (handle, snap) = task
                    .await
                    .expect("join open task")
                    .expect("open alias must succeed");
                handles.push(handle);
                snapshots.push(snap);
            }

            let first_handle = &handles[0];
            let first_id = first_handle.repo_id();
            for (handle, snap) in handles.iter().zip(snapshots.iter()) {
                assert_eq!(handle.repo_id(), first_id);
                assert_eq!(snap.repo_id, first_id);
                assert!(
                    Arc::ptr_eq(first_handle, handle),
                    "concurrent alias open must converge to exact same Arc<RepoHandle>"
                );
            }
            assert_eq!(manager.list_open_repo_ids(), vec![first_id.to_string()]);

            // 验证 linked worktree 按独立 canonical_git_dir 注册，且其自身别名也原子收敛
            let linked_wt = tmp.path().join("linked-wt");
            let linked_wt_str = linked_wt.to_string_lossy().into_owned();
            run_git(
                &repo_root,
                &["worktree", "add", "-b", "feature-wt", &linked_wt_str],
            );
            let linked_sub = linked_wt.join("nested-in-wt");
            fs::create_dir_all(&linked_sub).expect("create linked worktree subdir");

            let (wt_h1, _) = manager
                .open_repo_handle(&linked_wt, None)
                .await
                .expect("open linked worktree root");
            let (wt_h2, _) = manager
                .open_repo_handle(&linked_sub, None)
                .await
                .expect("open linked worktree subdir");
            assert!(Arc::ptr_eq(&wt_h1, &wt_h2));
            assert!(wt_h1.is_linked_worktree());
            assert_ne!(wt_h1.repo_id(), first_id);
        });
    }

    #[test]
    fn same_repo_writes_are_strictly_serial_and_cross_repo_writes_run_in_parallel() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("write-serial-parallel");
            let repo_a_dir = tmp.path().join("repo-a");
            let repo_b_dir = tmp.path().join("repo-b");
            init_test_repo(&repo_a_dir);
            init_test_repo(&repo_b_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle_a, _) = manager
                .open_repo_handle(&repo_a_dir, None)
                .await
                .expect("open repo A");
            let (handle_b, _) = manager
                .open_repo_handle(&repo_b_dir, None)
                .await
                .expect("open repo B");

            // 1. 同仓 6 个并发写任务必须严格串行（活跃写峰值严格等于 1）
            let active_writes = Arc::new(AtomicUsize::new(0));
            let peak_active = Arc::new(AtomicUsize::new(0));
            let start_barrier = Arc::new(Barrier::new(6));
            let mut same_repo_tasks = Vec::new();
            for idx in 0..6usize {
                let handle = Arc::clone(&handle_a);
                let active = Arc::clone(&active_writes);
                let peak = Arc::clone(&peak_active);
                let bar = Arc::clone(&start_barrier);
                same_repo_tasks.push(tokio::spawn(async move {
                    bar.wait().await;
                    let req = WriteOpRequest::new(format!("serial-op-{idx}"));
                    handle
                        .execute_write(req, None, move |ctx| async move {
                            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(cur, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            fs::write(
                                ctx.worktree_root.join(format!("serial-{idx}.txt")),
                                format!("payload-{idx}\n"),
                            )
                            .map_err(|err| AppError::io_error(err.to_string()))?;
                            active.fetch_sub(1, Ordering::SeqCst);
                            Ok(idx)
                        })
                        .await
                }));
            }

            let mut versions = Vec::new();
            for task in same_repo_tasks {
                let outcome = task
                    .await
                    .expect("join serial write")
                    .expect("serial write must succeed");
                versions.push(outcome.snapshot.state_version);
            }
            versions.sort_unstable();
            assert_eq!(peak_active.load(Ordering::SeqCst), 1);
            assert_eq!(versions, vec![2, 3, 4, 5, 6, 7]);

            // 2. 跨仓并发写入互不阻塞：使用 2 方 Barrier 证明 A 和 B 同时处于各自写临界区内
            let cross_barrier = Arc::new(Barrier::new(2));
            let ha = Arc::clone(&handle_a);
            let hb = Arc::clone(&handle_b);
            let bar_a = Arc::clone(&cross_barrier);
            let bar_b = Arc::clone(&cross_barrier);

            let task_a = tokio::spawn(async move {
                ha.execute_write(
                    WriteOpRequest::new("cross-a"),
                    None,
                    move |_ctx| async move {
                        bar_a.wait().await;
                        Ok("a-done")
                    },
                )
                .await
            });
            let task_b = tokio::spawn(async move {
                hb.execute_write(
                    WriteOpRequest::new("cross-b"),
                    None,
                    move |_ctx| async move {
                        bar_b.wait().await;
                        Ok("b-done")
                    },
                )
                .await
            });

            let joined = tokio::time::timeout(Duration::from_secs(5), async {
                let res_a = task_a.await.expect("join task A").expect("write A ok");
                let res_b = task_b.await.expect("join task B").expect("write B ok");
                (res_a, res_b)
            })
            .await
            .expect("cross-repo writes must proceed concurrently without blocking each other");

            assert_eq!(joined.0.value, "a-done");
            assert_eq!(joined.1.value, "b-done");
        });
    }

    #[test]
    fn readonly_operations_do_not_acquire_write_lock() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("readonly-no-write-lock");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let entered_write = Arc::new(Notify::new());
            let release_write = Arc::new(Notify::new());
            let entered_clone = Arc::clone(&entered_write);
            let release_clone = Arc::clone(&release_write);
            let writer_handle = Arc::clone(&handle);

            let write_task = tokio::spawn(async move {
                writer_handle
                    .execute_write(
                        WriteOpRequest::new("long-holding-write"),
                        None,
                        move |_ctx| async move {
                            entered_clone.notify_one();
                            release_clone.notified().await;
                            Ok(())
                        },
                    )
                    .await
            });

            entered_write.notified().await;

            let readonly_ok = tokio::time::timeout(Duration::from_secs(3), async {
                let ai_ctx_value = handle
                    .run_readonly_task(None, |ctx| async move {
                        let readme = fs::read_to_string(ctx.worktree_root.join("README.md"))
                            .map_err(|err| AppError::io_error(err.to_string()))?;
                        Ok((ctx.repo_id, ctx.fixed_index_snapshot.index_version, readme))
                    })
                    .await
                    .expect("AI/highlight readonly task must not block on write lock");
                assert_eq!(ai_ctx_value.0, handle.repo_id());
                assert_eq!(ai_ctx_value.1, 1);
                assert_eq!(ai_ctx_value.2, "initial\n");

                let fixed = handle
                    .read_fixed_index_snapshot(None)
                    .await
                    .expect("read_fixed_index_snapshot must not block on write lock");
                assert_eq!(fixed.repo_id, handle.repo_id());

                let snap = handle
                    .refresh_snapshot(None)
                    .await
                    .expect("refresh_snapshot must not block on write lock");
                assert_eq!(snap.repo_id, handle.repo_id());
            })
            .await;

            assert!(
                readonly_ok.is_ok(),
                "readonly tasks timed out while write lock was held"
            );

            release_write.notify_one();
            let outcome = write_task
                .await
                .expect("join write task")
                .expect("write task must complete cleanly");
            assert_eq!(outcome.snapshot.state_version, 2);
        });
    }

    #[test]
    fn external_index_lock_blocks_write_preserves_lock_file_and_retries_after_release() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("external-lock");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, initial) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert_eq!(initial.state_version, 1);

            let lock_path = handle.git_dir().join("index.lock");
            let sentinel_bytes = b"external-process-index-lock-sentinel";
            fs::write(&lock_path, sentinel_bytes).expect("create external index.lock");

            let closure_ran = Arc::new(AtomicBool::new(false));
            let ran_flag = Arc::clone(&closure_ran);
            let req = WriteOpRequest::new("blocked-by-lock");
            let err = handle
                .execute_write(req, None, move |_ctx| async move {
                    ran_flag.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .expect_err("write must fail with ExternalLock when index.lock exists");

            assert_eq!(err.code, AppErrorCode::ExternalLock);
            assert!(err.retryable);
            assert_eq!(err.operation_id.as_deref(), Some("blocked-by-lock"));
            assert_eq!(err.latest_state_version, Some(1));
            assert_eq!(err.latest_index_version, Some(1));
            let reported_lock = err
                .details
                .as_ref()
                .and_then(|d| d.get("lockPath"))
                .and_then(serde_json::Value::as_str);
            assert_eq!(reported_lock, Some(lock_path.to_string_lossy().as_ref()));
            assert!(
                !closure_ran.load(Ordering::SeqCst),
                "write closure must not execute while index.lock is present"
            );

            assert!(lock_path.exists(), "index.lock must never be deleted");
            assert_eq!(
                fs::read(&lock_path).expect("read preserved index.lock"),
                sentinel_bytes
            );
            assert_eq!(handle.current_versions(), (1, 1));

            fs::remove_file(&lock_path).expect("simulate external lock release");
            let retry_req = WriteOpRequest::new("retry-after-unlock");
            let retry_outcome = handle
                .execute_write(retry_req, None, |ctx| async move {
                    fs::write(ctx.worktree_root.join("after-unlock.txt"), "ok\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Ok("retried")
                })
                .await
                .expect("retry after external lock release must succeed");

            assert_eq!(retry_outcome.value, "retried");
            assert_eq!(retry_outcome.snapshot.state_version, 2);
            assert!(has_file_path(&retry_outcome.snapshot, "after-unlock.txt"));
        });
    }

    #[test]
    fn stale_write_request_is_rejected_with_latest_versions() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("stale-write");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let req_stage =
                WriteOpRequest::new("op-stage-1").with_expected_versions(Some(1), Some(1));
            let first = handle
                .execute_write(req_stage, None, |ctx| async move {
                    fs::write(ctx.worktree_root.join("staged.txt"), "hello\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "staged.txt"]);
                    Ok(())
                })
                .await
                .expect("initial write must succeed");
            assert_eq!(first.snapshot.state_version, 2);
            assert_eq!(first.snapshot.index_version, 2);

            let ran_state = Arc::new(AtomicBool::new(false));
            let ran_state_clone = Arc::clone(&ran_state);
            let req_stale_state =
                WriteOpRequest::new("op-stale-state").with_expected_versions(Some(1), Some(2));
            let stale_state_err = handle
                .execute_write(req_stale_state, None, move |_ctx| async move {
                    ran_state_clone.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .expect_err("stale state_version must be rejected");
            assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
            assert!(stale_state_err.retryable);
            assert_eq!(
                stale_state_err.operation_id.as_deref(),
                Some("op-stale-state")
            );
            assert_eq!(stale_state_err.latest_state_version, Some(2));
            assert_eq!(stale_state_err.latest_index_version, Some(2));
            assert!(!ran_state.load(Ordering::SeqCst));

            let ran_index = Arc::new(AtomicBool::new(false));
            let ran_index_clone = Arc::clone(&ran_index);
            let req_stale_index =
                WriteOpRequest::new("op-stale-index").with_expected_versions(Some(2), Some(1));
            let stale_index_err = handle
                .execute_write(req_stale_index, None, move |_ctx| async move {
                    ran_index_clone.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .expect_err("stale index_version must be rejected");
            assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
            assert_eq!(
                stale_index_err.operation_id.as_deref(),
                Some("op-stale-index")
            );
            assert_eq!(stale_index_err.latest_state_version, Some(2));
            assert_eq!(stale_index_err.latest_index_version, Some(2));
            assert!(!ran_index.load(Ordering::SeqCst));

            let req_fresh =
                WriteOpRequest::new("op-fresh").with_expected_versions(Some(2), Some(2));
            let valid = handle
                .execute_write(req_fresh, None, |_ctx| async move { Ok("fresh-ok") })
                .await
                .expect("write with matching versions must succeed");
            assert_eq!(valid.value, "fresh-ok");
            assert_eq!(valid.snapshot.state_version, 3);
            assert_eq!(valid.snapshot.index_version, 2);

            let bar = Arc::new(Barrier::new(2));
            let h1 = Arc::clone(&handle);
            let h2 = Arc::clone(&handle);
            let b1 = Arc::clone(&bar);
            let b2 = Arc::clone(&bar);

            let t1 = tokio::spawn(async move {
                b1.wait().await;
                let req = WriteOpRequest::new("race-1").with_expected_versions(Some(3), Some(2));
                h1.execute_write(req, None, |_ctx| async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Ok("race-1")
                })
                .await
            });
            let t2 = tokio::spawn(async move {
                b2.wait().await;
                let req = WriteOpRequest::new("race-2").with_expected_versions(Some(3), Some(2));
                h2.execute_write(req, None, |_ctx| async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Ok("race-2")
                })
                .await
            });

            let r1 = t1.await.expect("join race-1");
            let r2 = t2.await.expect("join race-2");
            match (r1, r2) {
                (Ok(win), Err(lose)) | (Err(lose), Ok(win)) => {
                    assert_eq!(win.snapshot.state_version, 4);
                    assert_eq!(lose.code, AppErrorCode::StaleState);
                    assert_eq!(lose.latest_state_version, Some(4));
                    assert_eq!(lose.latest_index_version, Some(2));
                }
                other => panic!("expected one winner and one StaleState loser, got {other:?}"),
            }
        });
    }

    #[test]
    fn write_success_failure_and_cancellation_all_rescan_and_advance_versions_monotonically() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("write-three-outcomes");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            let mut rx = handle.subscribe();
            assert_eq!(init_snap.state_version, 1);
            assert_eq!(init_snap.index_version, 1);

            let req_ok = WriteOpRequest::new("op-success");
            let ok_outcome = handle
                .execute_write(req_ok, None, |ctx| async move {
                    fs::write(ctx.worktree_root.join("ok.txt"), "ok-content\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "ok.txt"]);
                    Ok("written")
                })
                .await
                .expect("op-success must succeed");
            assert_eq!(ok_outcome.snapshot.state_version, 2);
            assert_eq!(ok_outcome.snapshot.index_version, 2);
            let ok_entry = find_file(&ok_outcome.snapshot, "ok.txt").expect("ok.txt present");
            assert_eq!(ok_entry.index_status, FileChangeStatus::Added);
            rx.changed()
                .await
                .expect("watch must receive success update");
            assert_eq!(rx.borrow().state_version, 2);

            let req_fail = WriteOpRequest::new("op-failure");
            let fail_err = handle
                .execute_write::<(), _, _>(req_fail, None, |ctx| async move {
                    fs::write(ctx.worktree_root.join("partial-fail.txt"), "partial\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "partial-fail.txt"]);
                    Err(AppError::git_error(
                        "simulated hook failure after partial index write",
                        Some(1),
                        Some("hook failed".to_string()),
                        None,
                        None,
                        None,
                    ))
                })
                .await
                .expect_err("op-failure must return error");
            assert_eq!(fail_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(fail_err.operation_id.as_deref(), Some("op-failure"));
            assert_eq!(fail_err.latest_state_version, Some(3));
            assert_eq!(fail_err.latest_index_version, Some(3));
            rx.changed()
                .await
                .expect("watch must receive failure rescan");
            {
                let snap = rx.borrow();
                assert_eq!(snap.state_version, 3);
                assert_eq!(snap.index_version, 3);
                assert!(has_file_path(&snap, "partial-fail.txt"));
            }

            let pre_cancelled = CancellationToken::new();
            pre_cancelled.cancel();
            let pre_ran = Arc::new(AtomicBool::new(false));
            let pre_ran_clone = Arc::clone(&pre_ran);
            let req_pre = WriteOpRequest::new("op-pre-cancel");
            let pre_cancel_err = handle
                .execute_write::<(), _, _>(req_pre, Some(&pre_cancelled), move |_ctx| async move {
                    pre_ran_clone.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .expect_err("pre-cancelled write must return Cancelled");
            assert_eq!(pre_cancel_err.code, AppErrorCode::Cancelled);
            assert_eq!(
                pre_cancel_err.operation_id.as_deref(),
                Some("op-pre-cancel")
            );
            assert_eq!(pre_cancel_err.latest_state_version, Some(4));
            assert_eq!(pre_cancel_err.latest_index_version, Some(3));
            assert!(!pre_ran.load(Ordering::SeqCst));
            rx.changed()
                .await
                .expect("watch must receive pre-cancel rescan");
            assert_eq!(rx.borrow().state_version, 4);

            let mid_cancel = CancellationToken::new();
            let entered = Arc::new(Notify::new());
            let entered_clone = Arc::clone(&entered);
            let writer_handle = Arc::clone(&handle);
            let mid_cancel_for_task = mid_cancel.clone();

            let mid_task = tokio::spawn(async move {
                let req_mid = WriteOpRequest::new("op-mid-cancel");
                writer_handle
                    .execute_write::<(), _, _>(
                        req_mid,
                        Some(&mid_cancel_for_task),
                        move |ctx| async move {
                            fs::write(ctx.worktree_root.join("partial-cancel.txt"), "mid\n")
                                .map_err(|e| AppError::io_error(e.to_string()))?;
                            run_git(&ctx.worktree_root, &["add", "partial-cancel.txt"]);
                            entered_clone.notify_one();
                            if let Some(token) = ctx.cancel {
                                token.cancelled().await;
                            }
                            Err(AppError::cancelled(
                                Some(ctx.operation_id),
                                "cancelled mid-write",
                                None,
                                None,
                            ))
                        },
                    )
                    .await
            });

            entered.notified().await;
            mid_cancel.cancel();

            let mid_err = mid_task
                .await
                .expect("join mid-cancel task")
                .expect_err("mid-cancel must return Cancelled");
            assert_eq!(mid_err.code, AppErrorCode::Cancelled);
            assert_eq!(mid_err.operation_id.as_deref(), Some("op-mid-cancel"));
            assert_eq!(mid_err.latest_state_version, Some(5));
            assert_eq!(mid_err.latest_index_version, Some(4));
            rx.changed()
                .await
                .expect("watch must receive mid-cancel rescan");
            {
                let snap = rx.borrow();
                assert_eq!(snap.state_version, 5);
                assert_eq!(snap.index_version, 4);
                assert!(has_file_path(&snap, "partial-cancel.txt"));
            }
        });
    }

    #[test]
    fn stale_late_read_scan_is_rejected_and_never_overwrites_newer_version() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("late-read-reject");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let env_state = EnvFixState::new();
            let manager = RepoManager::new_shared(env_state.clone());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert_eq!(init_snap.state_version, 1);

            let stale_ticket = handle.begin_read_ticket();
            let stale_scan = crate::git::reader::scan_repo_snapshot(
                handle.repo_id(),
                handle.worktree_root(),
                stale_ticket.captured_state_version,
                stale_ticket.captured_index_version,
                &env_state,
                None,
            )
            .await
            .expect("stale pre-write scan must succeed");
            assert!(stale_scan.snapshot.files.is_empty());

            let req = WriteOpRequest::new("op-advance-after-read-start");
            let write_outcome = handle
                .execute_write(req, None, |ctx| async move {
                    fs::write(ctx.worktree_root.join("fresh.txt"), "new-version\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "fresh.txt"]);
                    Ok(())
                })
                .await
                .expect("write must succeed");
            assert_eq!(write_outcome.snapshot.state_version, 2);
            assert_eq!(write_outcome.snapshot.index_version, 2);

            let rx = handle.subscribe();

            let commit_outcome = handle
                .try_commit_read_scan(stale_ticket, stale_scan)
                .expect("valid identity late scan must return outcome");
            assert!(!commit_outcome.applied);
            assert!(commit_outcome.rejected_as_stale);
            assert_eq!(commit_outcome.snapshot.state_version, 2);
            assert_eq!(commit_outcome.snapshot.index_version, 2);
            assert!(has_file_path(&commit_outcome.snapshot, "fresh.txt"));

            let latest = handle.latest_snapshot();
            assert_eq!(latest.state_version, 2);
            assert_eq!(latest.index_version, 2);
            assert!(has_file_path(&latest, "fresh.txt"));
            assert_eq!(rx.borrow().state_version, 2);
        });
    }

    #[test]
    fn external_worktree_and_index_mutations_invalidate_cached_snapshot_on_get_snapshot() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("external-mutation");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let initial = manager.open_repo(&repo_dir, None).await.expect("open repo");
            assert_eq!(initial.state_version, 1);
            assert_eq!(initial.index_version, 1);
            assert!(initial.files.is_empty());

            fs::write(repo_dir.join("external.txt"), "from outside\n")
                .expect("external worktree write");
            let after_wt = manager
                .get_snapshot(&initial.repo_id, None)
                .await
                .expect("get_snapshot after external worktree write");
            assert_eq!(after_wt.state_version, 2);
            assert_eq!(after_wt.index_version, 1);
            let wt_entry = find_file(&after_wt, "external.txt").expect("external.txt present");
            assert_eq!(wt_entry.worktree_status, FileChangeStatus::Untracked);

            let steady = manager
                .get_snapshot(&initial.repo_id, None)
                .await
                .expect("steady get_snapshot");
            assert_eq!(steady.state_version, 2);
            assert_eq!(steady.index_version, 1);

            run_git(&repo_dir, &["add", "external.txt"]);
            let after_index = manager
                .get_snapshot(&initial.repo_id, None)
                .await
                .expect("get_snapshot after external index write");
            assert_eq!(after_index.state_version, 3);
            assert_eq!(after_index.index_version, 2);
            let idx_entry = find_file(&after_index, "external.txt").expect("external.txt staged");
            assert_eq!(idx_entry.index_status, FileChangeStatus::Added);

            let fixed = manager
                .read_fixed_index_snapshot(&initial.repo_id, None)
                .await
                .expect("read fixed index snapshot");
            assert_eq!(fixed.index_version, 2);
        });
    }

    #[test]
    fn invalid_paths_and_unknown_repo_id_return_structured_errors() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("invalid-inputs");
            let non_git_dir = tmp.path().join("plain-dir");
            fs::create_dir_all(&non_git_dir).expect("create plain dir");
            let plain_file = non_git_dir.join("file.txt");
            fs::write(&plain_file, "plain").expect("write plain file");

            let manager = RepoManager::new_shared(EnvFixState::new());

            let empty_err = manager
                .open_repo(Path::new(""), None)
                .await
                .expect_err("empty path must fail");
            assert_eq!(empty_err.code, AppErrorCode::InvalidInput);

            let missing_err = manager
                .open_repo(&tmp.path().join("does-not-exist"), None)
                .await
                .expect_err("non-existent path must fail");
            assert_eq!(missing_err.code, AppErrorCode::InvalidInput);

            let file_err = manager
                .open_repo(&plain_file, None)
                .await
                .expect_err("file path must fail");
            assert_eq!(file_err.code, AppErrorCode::InvalidInput);

            let non_git_err = manager
                .open_repo(&non_git_dir, None)
                .await
                .expect_err("non-git dir must fail");
            assert_eq!(non_git_err.code, AppErrorCode::InvalidInput);

            let unknown_id_err = manager
                .get_snapshot("repo-unknown-0000", None)
                .await
                .expect_err("unknown repo_id must fail");
            assert_eq!(unknown_id_err.code, AppErrorCode::InvalidInput);

            let empty_id_err = manager
                .get_snapshot("   ", None)
                .await
                .expect_err("blank repo_id must fail");
            assert_eq!(empty_id_err.code, AppErrorCode::InvalidInput);
        });
    }

    /// P0-01：持写锁关闭并立即重开必须复用唯一写队列与句柄，且完全关闭后重开版本号单调不回退到 1
    #[test]
    fn close_while_writing_and_reopen_preserves_single_write_queue_and_monotonic_versions() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p0-01-close-reopen");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (h1, snap1) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo initially");
            let repo_id = h1.repo_id().to_string();
            assert_eq!(snap1.state_version, 1);
            assert_eq!(snap1.index_version, 1);

            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let w1_entered = Arc::new(Notify::new());
            let w1_release = Arc::new(Notify::new());
            let w2_entered_flag = Arc::new(AtomicBool::new(false));

            let h1_task = Arc::clone(&h1);
            let active_1 = Arc::clone(&active);
            let peak_1 = Arc::clone(&peak);
            let entered_1 = Arc::clone(&w1_entered);
            let release_1 = Arc::clone(&w1_release);

            let write1 = tokio::spawn(async move {
                h1_task
                    .execute_write(WriteOpRequest::new("op-w1"), None, move |ctx| async move {
                        let cur = active_1.fetch_add(1, Ordering::SeqCst) + 1;
                        peak_1.fetch_max(cur, Ordering::SeqCst);
                        entered_1.notify_one();
                        release_1.notified().await;
                        fs::write(ctx.worktree_root.join("w1.txt"), "w1\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        run_git(&ctx.worktree_root, &["add", "w1.txt"]);
                        active_1.fetch_sub(1, Ordering::SeqCst);
                        Ok("w1")
                    })
                    .await
            });

            w1_entered.notified().await;

            // 持写锁期间关闭仓库并立即重开：必须复用同一写队列与句柄，严禁双写并发
            assert!(manager.close_repo(&repo_id));
            assert!(manager.list_open_repo_ids().is_empty());

            let (h2, reopened_during_write) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("reopen during active write must succeed without blocking");
            assert_eq!(reopened_during_write.repo_id, repo_id);
            assert!(
                Arc::ptr_eq(&h1, &h2),
                "reopening while old handle is writing must reuse exact same handle and write queue"
            );

            let h2_task = Arc::clone(&h2);
            let active_2 = Arc::clone(&active);
            let peak_2 = Arc::clone(&peak);
            let entered_2_flag = Arc::clone(&w2_entered_flag);

            let write2 = tokio::spawn(async move {
                h2_task
                    .execute_write(WriteOpRequest::new("op-w2"), None, move |ctx| async move {
                        entered_2_flag.store(true, Ordering::SeqCst);
                        let cur = active_2.fetch_add(1, Ordering::SeqCst) + 1;
                        peak_2.fetch_max(cur, Ordering::SeqCst);
                        fs::write(ctx.worktree_root.join("w2.txt"), "w2\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        run_git(&ctx.worktree_root, &["add", "w2.txt"]);
                        active_2.fetch_sub(1, Ordering::SeqCst);
                        Ok("w2")
                    })
                    .await
            });

            tokio::time::sleep(Duration::from_millis(35)).await;
            assert!(
                !w2_entered_flag.load(Ordering::SeqCst),
                "write2 must wait behind write1 on the single per-repo write queue"
            );

            w1_release.notify_one();
            let res1 = write1
                .await
                .expect("join write1")
                .expect("write1 must succeed");
            let res2 = write2
                .await
                .expect("join write2")
                .expect("write2 must succeed");

            assert_eq!(peak.load(Ordering::SeqCst), 1);
            assert_eq!(res1.snapshot.state_version, 2);
            assert_eq!(res1.snapshot.index_version, 2);
            assert_eq!(res2.snapshot.state_version, 3);
            assert_eq!(res2.snapshot.index_version, 3);

            // 完全关闭并彻底释放全部旧 Arc<RepoHandle> 后再次重开：版本号绝不回退到 1
            assert!(manager.close_repo(&repo_id));
            drop(h1);
            drop(h2);

            let (h3, snap3) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("reopen after complete close must succeed");
            assert_eq!(h3.repo_id(), repo_id);
            assert!(
                snap3.state_version > 3,
                "state_version must advance monotonically after full close/reopen, got {}",
                snap3.state_version
            );
            assert_eq!(
                snap3.index_version, 3,
                "index_version must preserve watermark without regressing to 1"
            );

            let after_reopen_write = h3
                .execute_write(WriteOpRequest::new("op-w3"), None, |_ctx| async move {
                    Ok("w3")
                })
                .await
                .expect("write after full close/reopen must succeed");
            assert_eq!(
                after_reopen_write.snapshot.state_version,
                snap3.state_version + 1
            );
        });
    }

    /// P0-02：跨仓伪造扫描提交与外部篡改 `.git` 指针均必须立即返回 `StaleState` 且绝不篡改 `repo_id`
    #[test]
    fn identity_drift_is_rejected_on_read_commit_refresh_and_write() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p0-02-identity-drift");
            let repo_a = tmp.path().join("repo-a-wt");
            let gitdir_a = tmp.path().join("repo-a-gitdir");
            let repo_b = tmp.path().join("repo-b");
            init_separate_git_dir_repo(&repo_a, &gitdir_a);
            init_test_repo(&repo_b);
            assert!(repo_a.join(".git").is_file());

            let env_state = EnvFixState::new();
            let manager = RepoManager::new_shared(env_state.clone());
            let (handle_a, snap_a) = manager
                .open_repo_handle(&repo_a, None)
                .await
                .expect("open repo A");
            let (handle_b, _) = manager
                .open_repo_handle(&repo_b, None)
                .await
                .expect("open repo B");
            assert_ne!(handle_a.repo_id(), handle_b.repo_id());

            // 1. 将仓库 B 的 RepoScanResult 提交到仓库 A 的 try_commit_read_scan -> StaleState
            let ticket_a = handle_a.begin_read_ticket();
            let mut scan_b = crate::git::reader::scan_repo_snapshot(
                handle_b.repo_id(),
                handle_b.worktree_root(),
                1,
                1,
                &env_state,
                None,
            )
            .await
            .expect("scan repo B");

            let cross_err = handle_a
                .try_commit_read_scan(ticket_a, scan_b.clone())
                .expect_err("submitting repo B scan into repo A handle must return StaleState");
            assert_eq!(cross_err.code, AppErrorCode::StaleState);
            assert_eq!(handle_a.latest_snapshot().repo_id, snap_a.repo_id);

            // 即使伪造 snapshot.repo_id 与 fixed_index_snapshot.repo_id 仍必须被规范路径校验拦下
            scan_b.snapshot.repo_id = handle_a.repo_id().to_string();
            scan_b.fixed_index_snapshot.repo_id = handle_a.repo_id().to_string();
            let spoofed_err = handle_a
                .try_commit_read_scan(handle_a.begin_read_ticket(), scan_b)
                .expect_err("spoofed repo_id scan with mismatched canonical paths must fail");
            assert_eq!(spoofed_err.code, AppErrorCode::StaleState);

            // 2. 外部篡改仓库 A 的 `.git` 指针文件指向仓库 B 的 `.git` 目录
            let repo_b_git_dir =
                fs::canonicalize(repo_b.join(".git")).expect("canonical repo B git");
            fs::write(
                repo_a.join(".git"),
                format!("gitdir: {}\n", repo_b_git_dir.display()),
            )
            .expect("tamper repo A .git pointer to point at repo B");

            let refresh_err = handle_a
                .refresh_snapshot(None)
                .await
                .expect_err("refresh_snapshot must detect drifted .git pointer");
            assert_eq!(refresh_err.code, AppErrorCode::StaleState);

            let fixed_err = handle_a
                .read_fixed_index_snapshot(None)
                .await
                .expect_err("read_fixed_index_snapshot must detect drifted .git pointer");
            assert_eq!(fixed_err.code, AppErrorCode::StaleState);

            let closure_ran = Arc::new(AtomicBool::new(false));
            let ran_flag = Arc::clone(&closure_ran);
            let write_err = handle_a
                .execute_write(
                    WriteOpRequest::new("op-on-drifted-handle"),
                    None,
                    move |_ctx| async move {
                        ran_flag.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .await
                .expect_err("execute_write must reject drifted repository before entering closure");
            assert_eq!(write_err.code, AppErrorCode::StaleState);
            assert_eq!(
                write_err.operation_id.as_deref(),
                Some("op-on-drifted-handle")
            );
            assert!(
                !closure_ran.load(Ordering::SeqCst),
                "write closure must never run on drifted repository"
            );
        });
    }

    /// P1-01：写前队列内实时重验外部 `git add` 与外部 `HEAD` 变更，拒绝携带旧预期版本的写入
    #[test]
    fn pre_write_revalidation_rejects_stale_versions_after_external_git_add_and_head_change() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-01-pre-write-reval");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert_eq!(init_snap.state_version, 1);
            assert_eq!(init_snap.index_version, 1);

            // 1. 外部直接执行 git add（不调用 get_snapshot），旧预期版本 (1, 1) 必须在队列内被拒绝
            fs::write(repo_dir.join("ext_staged.txt"), "from external cli\n")
                .expect("write ext_staged.txt");
            run_git(&repo_dir, &["add", "ext_staged.txt"]);

            let ran_after_add = Arc::new(AtomicBool::new(false));
            let ran_after_add_clone = Arc::clone(&ran_after_add);
            let err_after_add = handle
                .execute_write(
                    WriteOpRequest::new("op-stale-ext-add")
                        .with_expected_versions(Some(1), Some(1)),
                    None,
                    move |_ctx| async move {
                        ran_after_add_clone.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .await
                .expect_err("write with pre-add expected versions must be rejected in queue");
            assert_eq!(err_after_add.code, AppErrorCode::StaleState);
            assert_eq!(
                err_after_add.operation_id.as_deref(),
                Some("op-stale-ext-add")
            );
            assert_eq!(err_after_add.latest_state_version, Some(2));
            assert_eq!(err_after_add.latest_index_version, Some(2));
            assert!(!ran_after_add.load(Ordering::SeqCst));
            assert!(has_file_path(&handle.latest_snapshot(), "ext_staged.txt"));

            // 2. 外部直接执行 git commit 推进 HEAD（不调用 get_snapshot），旧预期版本 (2, 2) 必须被拒绝
            run_git(&repo_dir, &["commit", "-m", "external commit"]);
            let ran_after_commit = Arc::new(AtomicBool::new(false));
            let ran_after_commit_clone = Arc::clone(&ran_after_commit);
            let err_after_commit = handle
                .execute_write(
                    WriteOpRequest::new("op-stale-ext-head")
                        .with_expected_versions(Some(2), Some(2)),
                    None,
                    move |_ctx| async move {
                        ran_after_commit_clone.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .await
                .expect_err("write with pre-commit expected versions must be rejected in queue");
            assert_eq!(err_after_commit.code, AppErrorCode::StaleState);
            assert!(err_after_commit.latest_state_version.unwrap_or(0) >= 3);
            assert!(!ran_after_commit.load(Ordering::SeqCst));
        });
    }

    /// P1-02 & P1-03：写任务 abort/drop 触发 `needs_recovery` 与受监管终态重扫；写后重扫失败保留双重错误并阻断未恢复写入
    #[test]
    fn aborted_write_and_dual_rescan_failure_require_and_complete_recovery() {
        // 阶段 A：单线程确定性验证 Future Drop 立即标记 needs_recovery、写后重扫双重失败阻断后续写入与 recover_snapshot 恢复
        let rt_single = build_current_thread_rt();
        rt_single.block_on(async {
            let tmp = TestTempDir::new("p1-02-03-recovery");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert!(!handle.needs_recovery());

            // 1. 模拟写失败 + 写后重扫同时失败（临时移走 HEAD），保留双重错误与 operation_id，并拒绝后续写入
            let head_path = handle.git_dir().join("HEAD");
            let head_bak = handle.git_dir().join("HEAD.bak");
            let dual_err = handle
                .execute_write::<(), _, _>(
                    WriteOpRequest::new("op-dual-failure"),
                    None,
                    |ctx| async move {
                        fs::rename(ctx.git_dir.join("HEAD"), ctx.git_dir.join("HEAD.bak"))
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        Err(AppError::hook_failed(
                            "simulated primary hook failure",
                            Some(1),
                            Some("hook stderr".to_string()),
                            None,
                            None,
                            None,
                        ))
                    },
                )
                .await
                .expect_err("dual failure must return error");
            assert_eq!(dual_err.code, AppErrorCode::HookFailed);
            assert_eq!(dual_err.operation_id.as_deref(), Some("op-dual-failure"));
            let details = dual_err.details.as_ref().expect("dual failure details");
            assert_eq!(details.get("needsRecovery"), Some(&serde_json::json!(true)));
            assert!(details
                .get("primaryError")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.contains("simulated primary hook failure")));
            assert!(details
                .get("rescanError")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()));

            assert!(handle.needs_recovery());
            let rec_state = handle.recovery_state();
            assert_eq!(
                rec_state.last_failed_op_id.as_deref(),
                Some("op-dual-failure")
            );
            assert!(rec_state.primary_error.is_some());
            assert!(rec_state.rescan_error.is_some());

            // 未恢复前必须拒绝后续写入
            let blocked_ran = Arc::new(AtomicBool::new(false));
            let blocked_ran_clone = Arc::clone(&blocked_ran);
            let blocked_err = handle
                .execute_write(
                    WriteOpRequest::new("op-while-needs-recovery"),
                    None,
                    move |_ctx| async move {
                        blocked_ran_clone.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .await
                .expect_err("write must be rejected while needs_recovery is true");
            assert_eq!(blocked_err.code, AppErrorCode::StaleState);
            assert!(!blocked_ran.load(Ordering::SeqCst));

            // 恢复 HEAD 后执行 recover_snapshot，清除 needs_recovery 并推进版本
            fs::rename(&head_bak, &head_path).expect("restore HEAD");
            let recovered = handle
                .recover_snapshot(None)
                .await
                .expect("recover_snapshot must succeed after HEAD restored");
            assert!(!handle.needs_recovery());
            assert!(recovered.state_version >= 2);

            // 2. 写成功但写后重扫失败：保留原 operation_id 且标记 needs_recovery
            let ok_rescan_err = handle
                .execute_write(
                    WriteOpRequest::new("op-write-ok-rescan-fail"),
                    None,
                    |ctx| async move {
                        fs::rename(ctx.git_dir.join("HEAD"), ctx.git_dir.join("HEAD.bak"))
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        Ok("primary-succeeded")
                    },
                )
                .await
                .expect_err("write-ok + rescan-fail must fail and require recovery");
            assert_eq!(
                ok_rescan_err.operation_id.as_deref(),
                Some("op-write-ok-rescan-fail")
            );
            assert_eq!(
                ok_rescan_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("writeSucceeded")),
                Some(&serde_json::json!(true))
            );
            assert!(handle.needs_recovery());

            fs::rename(&head_bak, &head_path).expect("restore HEAD again");
            let _ = handle
                .recover_snapshot(None)
                .await
                .expect("recover after write-ok rescan failure");
            assert!(!handle.needs_recovery());

            // 3. 单线程确定性 Future Drop：驱动闭包真实进入写临界区并暂存文件后立刻 Drop 该 Future，
            //    验证 Drop 守卫同步置 needs_recovery = true，随后 recover_snapshot 清除并看到部分写入
            let entered_drop = Arc::new(AtomicBool::new(false));
            let entered_drop_clone = Arc::clone(&entered_drop);
            {
                let mut drop_fut = std::pin::pin!(handle.execute_write::<(), _, _>(
                    WriteOpRequest::new("op-dropped-mid-write"),
                    None,
                    move |ctx| async move {
                        fs::write(ctx.worktree_root.join("dropped_partial.txt"), "partial\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        run_git(&ctx.worktree_root, &["add", "dropped_partial.txt"]);
                        entered_drop_clone.store(true, Ordering::SeqCst);
                        std::future::pending::<()>().await;
                        Ok(())
                    },
                ));
                std::future::poll_fn(|cx| match drop_fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(res) => {
                        panic!("execute_write unexpectedly finished before pending: {res:?}")
                    }
                    std::task::Poll::Pending => {
                        if entered_drop.load(Ordering::SeqCst) {
                            std::task::Poll::Ready(())
                        } else {
                            std::task::Poll::Pending
                        }
                    }
                })
                .await;
            }
            assert!(
                handle.needs_recovery(),
                "Drop guard must synchronously mark needs_recovery before background task runs"
            );
            assert_eq!(
                handle.recovery_state().last_failed_op_id.as_deref(),
                Some("op-dropped-mid-write")
            );

            let recovered_drop = handle
                .recover_snapshot(None)
                .await
                .expect("recover_snapshot after Future drop");
            assert!(!handle.needs_recovery());
            assert!(has_file_path(&recovered_drop, "dropped_partial.txt"));
        });

        // 阶段 B：多线程 tokio::spawn + task.abort() 自动触发受监管终态重扫任务并广播最新快照
        let rt_multi = build_multi_thread_rt();
        rt_multi.block_on(async {
            let tmp = TestTempDir::new("p1-02-bg-abort-recovery");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            let mut rx = handle.subscribe();
            let entered = Arc::new(Notify::new());
            let entered_clone = Arc::clone(&entered);
            let writer_handle = Arc::clone(&handle);

            let write_task = tokio::spawn(async move {
                writer_handle
                    .execute_write::<(), _, _>(
                        WriteOpRequest::new("op-aborted-bg"),
                        None,
                        move |ctx| async move {
                            fs::write(ctx.worktree_root.join("aborted_bg.txt"), "bg\n")
                                .map_err(|e| AppError::io_error(e.to_string()))?;
                            run_git(&ctx.worktree_root, &["add", "aborted_bg.txt"]);
                            entered_clone.notify_one();
                            std::future::pending::<()>().await;
                            Ok(())
                        },
                    )
                    .await
            });

            entered.notified().await;
            write_task.abort();
            let join_err = write_task.await.expect_err("aborted task must fail join");
            assert!(join_err.is_cancelled());

            // 独立受监管终态重扫任务应自动完成扫描、推进版本、清除 needs_recovery 并广播
            tokio::time::timeout(Duration::from_secs(5), rx.changed())
                .await
                .expect("supervised background recovery must broadcast within timeout")
                .expect("watch channel must stay open");
            let recovered = rx.borrow().clone();
            assert!(recovered.state_version > init_snap.state_version);
            assert!(recovered.index_version > init_snap.index_version);
            assert!(has_file_path(&recovered, "aborted_bg.txt"));
            assert!(!handle.needs_recovery());
        });
    }

    /// P1-04 & P1-07：持有 `watch::Receiver::borrow()` 同时调用 `current_versions()` 与并发发布绝不死锁，且监听器收到单调版本事件
    #[test]
    fn broadcast_avoids_lock_inversion_with_watch_borrow_and_notifies_listeners() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-04-07-broadcast");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let env_state = EnvFixState::new();
            let manager = RepoManager::new_shared(env_state.clone());

            let recorded_events = Arc::new(StdMutex::new(Vec::<RepoSnapshotUpdatedEvent>::new()));
            let recorded_clone = Arc::clone(&recorded_events);
            let listener_id = manager.register_version_listener(move |event| {
                lock_mutex(&recorded_clone).push(event);
            });

            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let forwarded_versions = Arc::new(StdMutex::new(Vec::<u64>::new()));
            let forwarded_clone = Arc::clone(&forwarded_versions);
            let forward_done = Arc::new(Notify::new());
            let forward_done_clone = Arc::clone(&forward_done);
            let forwarder = manager
                .spawn_version_forwarder(handle.repo_id(), move |event| {
                    assert_eq!(event.state_version, event.snapshot.state_version);
                    lock_mutex(&forwarded_clone).push(event.state_version);
                    forward_done_clone.notify_one();
                })
                .expect("spawn_version_forwarder must succeed");

            // 制造外部变更并提前准备扫描结果
            let ticket = handle.begin_read_ticket();
            fs::write(repo_dir.join("lock-order.txt"), "check\n").expect("write file");
            let scan = crate::git::reader::scan_repo_snapshot(
                handle.repo_id(),
                handle.worktree_root(),
                ticket.captured_state_version,
                ticket.captured_index_version,
                &env_state,
                None,
            )
            .await
            .expect("scan repo");

            let rx = handle.subscribe();
            let borrow_ready = Arc::new(Notify::new());
            let borrow_ready_tx = Arc::clone(&borrow_ready);
            let handle_for_sub = Arc::clone(&handle);

            // 订阅者线程持有 rx.borrow() 期间等待发布者推进状态锁到版本 2，再读取 current_versions()/latest_snapshot()：
            // 若发布者持 state 锁调用 send_replace() 此处必然死锁；释放 state 锁后再广播则立刻读取到版本 2 且无死锁
            let sub_thread = std::thread::spawn(move || {
                let borrowed = rx.borrow();
                assert_eq!(borrowed.state_version, init_snap.state_version);
                borrow_ready_tx.notify_one();
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                let mut versions = handle_for_sub.current_versions();
                while versions.0 < 2 && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                    versions = handle_for_sub.current_versions();
                }
                let latest = handle_for_sub.latest_snapshot();
                drop(borrowed);
                (versions, latest.state_version)
            });

            borrow_ready.notified().await;
            let handle_for_pub = Arc::clone(&handle);
            let pub_task = tokio::spawn(async move {
                handle_for_pub
                    .try_commit_read_scan(ticket, scan)
                    .expect("commit read scan")
            });

            let commit_out = tokio::time::timeout(Duration::from_secs(5), pub_task)
                .await
                .expect("publisher must not deadlock with watch::Receiver::borrow()")
                .expect("join publisher");
            assert!(commit_out.applied);
            assert_eq!(commit_out.snapshot.state_version, 2);

            let (sub_versions, sub_latest_ver) = sub_thread.join().expect("join subscriber thread");
            assert_eq!(sub_versions.0, 2);
            assert_eq!(sub_latest_ver, 2);

            tokio::time::timeout(Duration::from_secs(3), forward_done.notified())
                .await
                .expect("version forwarder must receive update");
            assert_eq!(*lock_mutex(&forwarded_versions), vec![2]);

            {
                let events = lock_mutex(&recorded_events);
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].repo_id, handle.repo_id());
                assert_eq!(events[0].state_version, 2);
                assert_eq!(events[0].index_version, 1);
            }

            assert!(manager.unregister_version_listener(listener_id));
            assert!(!manager.unregister_version_listener(listener_id));
            forwarder.abort();
        });
    }

    /// P1-05：两次外部变化导致并发读取逆序返回，即使较新读 T2 内容无变化未推高 epoch，早发迟到读 T1 仍必须被拒收
    #[test]
    fn concurrent_reads_returning_out_of_order_reject_older_read_even_when_newer_unchanged() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-05-out-of-order-reads");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let env_state = EnvFixState::new();
            let manager = RepoManager::new_shared(env_state.clone());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert_eq!(init_snap.state_version, 1);
            assert!(init_snap.files.is_empty());

            // 外部变化 1：新增临时文件，并发读 T1 启动并扫描到该文件
            let temp_file = repo_dir.join("ephemeral.txt");
            fs::write(&temp_file, "transient\n").expect("write ephemeral");
            let ticket_1 = handle.begin_read_ticket();
            let scan_1 = crate::git::reader::scan_repo_snapshot(
                handle.repo_id(),
                handle.worktree_root(),
                ticket_1.captured_state_version,
                ticket_1.captured_index_version,
                &env_state,
                None,
            )
            .await
            .expect("scan T1");
            assert!(has_file_path(&scan_1.snapshot, "ephemeral.txt"));

            // 外部变化 2：删除临时文件，工作区恢复干净（与缓存 v1 内容一致），后发读 T2 启动并先完成
            fs::remove_file(&temp_file).expect("remove ephemeral");
            let ticket_2 = handle.begin_read_ticket();
            assert!(ticket_2.read_seq > ticket_1.read_seq);
            assert_eq!(ticket_2.captured_epoch, ticket_1.captured_epoch);

            let scan_2 = crate::git::reader::scan_repo_snapshot(
                handle.repo_id(),
                handle.worktree_root(),
                ticket_2.captured_state_version,
                ticket_2.captured_index_version,
                &env_state,
                None,
            )
            .await
            .expect("scan T2");
            assert!(scan_2.snapshot.files.is_empty());

            // T2 先提交：内容无变化，不推进 state_version / publish_epoch，但必须记录 latest_completed_read_seq = ticket_2.read_seq
            let out_2 = handle
                .try_commit_read_scan(ticket_2, scan_2)
                .expect("T2 commit");
            assert!(!out_2.applied);
            assert!(!out_2.rejected_as_stale);
            assert_eq!(out_2.snapshot.state_version, 1);

            // T1 迟到提交：尽管 captured_epoch 仍等于 publish_epoch，但 read_seq <= latest_completed_read_seq，必须拒收
            let out_1 = handle
                .try_commit_read_scan(ticket_1, scan_1)
                .expect("T1 late commit");
            assert!(!out_1.applied);
            assert!(out_1.rejected_as_stale);
            assert_eq!(out_1.snapshot.state_version, 1);
            assert!(
                handle.latest_snapshot().files.is_empty(),
                "stale T1 must not resurrect removed ephemeral.txt"
            );
        });
    }

    /// P1-06 & P2-01：同一已修改文件连续编辑内容必须持续推进 `state_version` 且不虚增 `index_version`
    #[test]
    fn consecutive_edits_to_same_modified_file_advance_state_version_without_index_bump() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-06-consecutive-edits");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let snap_1 = manager.open_repo(&repo_dir, None).await.expect("open repo");
            assert_eq!(snap_1.state_version, 1);
            assert_eq!(snap_1.index_version, 1);

            // 第一次编辑 README.md：Unmodified -> Modified，state_version 1 -> 2，index_version 保持 1
            fs::write(repo_dir.join("README.md"), "first edit content\n")
                .expect("first edit to README.md");
            let snap_2 = manager
                .get_snapshot(&snap_1.repo_id, None)
                .await
                .expect("snapshot after edit 1");
            assert_eq!(snap_2.state_version, 2);
            assert_eq!(snap_2.index_version, 1);
            let entry_2 = find_file(&snap_2, "README.md").expect("README.md modified");
            assert_eq!(entry_2.worktree_status, FileChangeStatus::Modified);

            // 第二次编辑同一 README.md（路径与 Modified 状态均不变，Index 不变）：
            // worktree_fingerprint 发生变化，state_version 必须推进到 3，index_version 仍为 1
            fs::write(
                repo_dir.join("README.md"),
                "second edit with completely new diff payload\n",
            )
            .expect("second edit to README.md");
            let snap_3 = manager
                .get_snapshot(&snap_1.repo_id, None)
                .await
                .expect("snapshot after edit 2");
            assert_eq!(snap_3.state_version, 3);
            assert_eq!(snap_3.index_version, 1);
            let entry_3 = find_file(&snap_3, "README.md").expect("README.md still modified");
            assert_eq!(entry_3.worktree_status, FileChangeStatus::Modified);

            // 无进一步编辑时保持稳定，不虚增版本号
            let snap_steady = manager
                .get_snapshot(&snap_1.repo_id, None)
                .await
                .expect("steady snapshot");
            assert_eq!(snap_steady.state_version, 3);
            assert_eq!(snap_steady.index_version, 1);
        });
    }

    /// 10B P0-02：`.git` 指针文件指向含尾随空格的真实 `gitdir` 目录名时，规范身份解析与打开仓库必须完整保留尾随空格
    #[test]
    fn resolve_canonical_repo_paths_preserves_trailing_space_gitdir_pointer() {
        if std::env::consts::OS == "windows" {
            return;
        }
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p0-02-trailing-space-gitdir");
            let worktree = tmp.path().join("repo-wt");
            let separate_git_dir = tmp.path().join("sep-gitdir ");
            init_separate_git_dir_repo(&worktree, &separate_git_dir);

            let dot_git_raw = fs::read(worktree.join(".git")).expect("read .git pointer file");
            assert!(
                dot_git_raw
                    .windows(b"sep-gitdir ".len())
                    .any(|w| w == b"sep-gitdir "),
                ".git pointer should retain trailing space in gitdir path"
            );

            let canonical = resolve_canonical_repo_paths(&worktree)
                .expect("resolve_canonical_repo_paths must preserve trailing spaces in gitdir");
            let expected_git =
                fs::canonicalize(&separate_git_dir).expect("canonicalize trailing-space gitdir");
            assert_eq!(canonical.git_dir, expected_git);
            assert_eq!(canonical.common_dir, expected_git);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, snap) = manager
                .open_repo_handle(&worktree, None)
                .await
                .expect("open repo with trailing-space gitdir must succeed");
            assert_eq!(handle.git_dir(), expected_git.as_path());
            assert_eq!(snap.head_kind, HeadKind::Normal);
            assert!(snap.head_oid.is_some());
        });
    }

    /// P1-02：所有扫描与发布入口（首次打开、try_commit_read_scan、写前盘面同步、写后重扫与恢复扫描）
    /// 在发布快照前均必须执行实时规范身份复核，杜绝扫描后 `.git` 漂移的快照被发布或广播
    #[test]
    fn all_publish_entries_reject_post_scan_identity_drift_before_publishing() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-02-all-publish-entries-drift");
            let repo_a = tmp.path().join("repo-a-wt");
            let gitdir_a = tmp.path().join("repo-a-gitdir");
            let repo_b = tmp.path().join("repo-b");
            init_separate_git_dir_repo(&repo_a, &gitdir_a);
            init_test_repo(&repo_b);

            let pointer_a = format!(
                "gitdir: {}\n",
                fs::canonicalize(&gitdir_a)
                    .expect("canonical gitdir A")
                    .display()
            );
            let pointer_b = format!(
                "gitdir: {}\n",
                fs::canonicalize(repo_b.join(".git"))
                    .expect("canonical gitdir B")
                    .display()
            );

            let env_state = EnvFixState::new();
            let manager = RepoManager::new_shared(env_state.clone());

            // 1. 首次打开：扫描完成后、发布句柄前 `.git` 漂移到仓 B -> 返回 StaleState 且注册表不残留句柄
            let dot_git_open = repo_a.join(".git");
            let ptr_b_open = pointer_b.clone();
            let open_err = manager
                .open_repo_handle_internal(
                    &repo_a,
                    None,
                    Some(Box::new(move || {
                        fs::write(&dot_git_open, &ptr_b_open)
                            .expect("drift .git pointer during initial open");
                    })),
                )
                .await
                .expect_err("initial open must reject post-scan identity drift before publish");
            assert_eq!(open_err.code, AppErrorCode::StaleState);
            assert!(
                manager.list_open_repo_ids().is_empty(),
                "drifted initial open must not register a RepoHandle"
            );

            // 恢复仓 A `.git` 指针后正常打开句柄
            fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
            let (handle, snap_v1) = manager
                .open_repo_handle(&repo_a, None)
                .await
                .expect("open repo A cleanly");
            assert_eq!(snap_v1.state_version, 1);

            // 2. 直接调用 `try_commit_read_scan`：扫描期间正常，提交前 `.git` 漂移 -> 返回 StaleState 且不升版
            fs::write(repo_a.join("direct_commit.txt"), "changed\n")
                .expect("write direct_commit.txt");
            let ticket = handle.begin_read_ticket();
            let valid_scan = crate::git::reader::scan_repo_snapshot(
                handle.repo_id(),
                handle.worktree_root(),
                ticket.captured_state_version,
                ticket.captured_index_version,
                &env_state,
                None,
            )
            .await
            .expect("scan repo A before drift");
            fs::write(repo_a.join(".git"), &pointer_b).expect("drift before try_commit_read_scan");
            let commit_err = handle
                .try_commit_read_scan(ticket, valid_scan)
                .expect_err("try_commit_read_scan must reject drifted live worktree identity");
            assert_eq!(commit_err.code, AppErrorCode::StaleState);
            assert_eq!(handle.current_versions(), (1, 1));
            assert!(!has_file_path(
                &handle.latest_snapshot(),
                "direct_commit.txt"
            ));

            // 3. 写前盘面同步（`sync_disk_state_before_write`）：外部先 `git add` 触发同步扫描，
            //    扫描完成后、发布前 `.git` 漂移 -> 返回 StaleState，写闭包绝不执行，版本不推进
            fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
            run_git(&repo_a, &["add", "direct_commit.txt"]);
            let dot_git_sync = repo_a.join(".git");
            let ptr_b_sync = pointer_b.clone();
            let sync_closure_ran = Arc::new(AtomicBool::new(false));
            let sync_closure_flag = Arc::clone(&sync_closure_ran);
            let sync_err = handle
                .execute_write_internal(
                    WriteOpRequest::new("op-p1-02-sync-drift"),
                    None,
                    move |_ctx| async move {
                        sync_closure_flag.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                    Some(Box::new(move || {
                        fs::write(&dot_git_sync, &ptr_b_sync)
                            .expect("drift .git pointer after pre-write sync scan");
                    })),
                    None,
                )
                .await
                .expect_err("pre-write sync must reject post-scan identity drift before publish");
            assert_eq!(sync_err.code, AppErrorCode::StaleState);
            assert_eq!(
                sync_err.operation_id.as_deref(),
                Some("op-p1-02-sync-drift")
            );
            assert!(
                !sync_closure_ran.load(Ordering::SeqCst),
                "write closure must not execute when pre-write sync detects drift"
            );
            assert_eq!(handle.current_versions(), (1, 1));

            // 4. 写后重扫（`execute_write`）：写入完成后重扫完毕、发布前 `.git` 漂移 -> 返回 StaleState，
            //    标记 `needs_recovery = true`，绝不发布漂移快照
            fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
            let synced_snap = handle
                .refresh_snapshot(None)
                .await
                .expect("sync repo A snapshot before post-write test");
            let versions_before_write = handle.current_versions();
            let dot_git_rescan = repo_a.join(".git");
            let ptr_b_rescan = pointer_b.clone();
            let rescan_err = handle
                .execute_write_internal(
                    WriteOpRequest::new("op-p1-02-rescan-drift").with_expected_versions(
                        Some(synced_snap.state_version),
                        Some(synced_snap.index_version),
                    ),
                    None,
                    |ctx| async move {
                        fs::write(ctx.worktree_root.join("post_write.txt"), "written\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        Ok(())
                    },
                    None,
                    Some(Box::new(move || {
                        fs::write(&dot_git_rescan, &ptr_b_rescan)
                            .expect("drift .git pointer after post-write rescan");
                    })),
                )
                .await
                .expect_err(
                    "post-write rescan must reject post-scan identity drift before publish",
                );
            assert_eq!(rescan_err.code, AppErrorCode::StaleState);
            assert!(
                handle.needs_recovery(),
                "post-write rescan identity drift must mark needs_recovery"
            );
            assert_eq!(handle.current_versions(), versions_before_write);
            assert!(!has_file_path(&handle.latest_snapshot(), "post_write.txt"));

            // 5. 恢复扫描（`recover_snapshot_locked`）：恢复扫描完成后、发布前 `.git` 漂移 -> 返回 StaleState，
            //    保持 `needs_recovery = true` 且记录 `rescan_error`，绝不清除恢复标记或发布漂移快照
            fs::write(repo_a.join(".git"), &pointer_a)
                .expect("restore repo A pointer for recovery");
            let dot_git_recover = repo_a.join(".git");
            let ptr_b_recover = pointer_b.clone();
            let recover_err = {
                let _write_guard = handle.coordinator.write_mutex.lock().await;
                handle
                    .recover_snapshot_locked_with_post_scan_hook(
                        None,
                        Some(Box::new(move || {
                            fs::write(&dot_git_recover, &ptr_b_recover)
                                .expect("drift .git pointer after recovery scan");
                        })),
                    )
                    .await
                    .expect_err("recovery scan must reject post-scan identity drift before publish")
            };
            assert_eq!(recover_err.code, AppErrorCode::StaleState);
            assert!(
                handle.needs_recovery(),
                "drifted recovery scan must keep needs_recovery = true"
            );
            assert!(
                handle.recovery_state().rescan_error.is_some(),
                "drifted recovery scan must record rescan_error"
            );
            assert_eq!(handle.current_versions(), versions_before_write);

            // 最终恢复真实 `.git` 指针后正常恢复扫描必须成功收口
            fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer cleanly");
            let recovered = handle
                .recover_snapshot(None)
                .await
                .expect("clean recovery scan must succeed");
            assert!(!handle.needs_recovery());
            assert!(recovered.state_version > versions_before_write.0);
            assert!(has_file_path(&recovered, "post_write.txt"));
        });
    }
}
