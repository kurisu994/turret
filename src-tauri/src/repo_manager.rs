//! 仓库注册管理、规范 gitdir 别名收敛、多仓窗口聚焦、书签持久化、每仓串行写队列与单调版本广播模块

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex as AsyncMutex, Notify, OnceCell, Semaphore};

use crate::env_fix::{CancellationToken, EnvFixState, ProcessRunner};
use crate::git::reader::{
    compute_index_fingerprint, scan_repo_snapshot_with_expected_identity_and_envs,
    FixedIndexSnapshot, FrozenRepoIdentity, IndexFingerprint, RepoScanResult,
};
use crate::git::state::resolve_git_paths;
use crate::ipc::{
    sanitize_diagnostic, AppError, AppErrorCode, BookmarkEntry, BookmarkFolder,
    BookmarkMutationRequest, BookmarkRepoSummary, BookmarkStoreSnapshot, HeadKind, RecentRepoEntry,
    RepoSnapshot, WindowFocusOutcome, WindowFocusRequest, WindowFocusResponse, MAX_JS_SAFE_INT,
};
use crate::platform::{self, AuthMode, OsCommandSpec, PathResolutionMode, PlatformTarget};

/// Tauri 仓库快照版本变更广播事件名（严格符合 Tauri v2 事件命名规范，不含 `.`）
pub const REPO_SNAPSHOT_UPDATED_EVENT: &str = "turret:repo-snapshot-updated";

/// 动态新建仓库窗口标签前缀（与 Tauri capabilities `repo-*` / `repo-window-*` 模式严格对齐）
pub const REPO_WINDOW_LABEL_PREFIX: &str = "repo-window-";

/// 符号引用最大解析深度（与 `git/state.rs` 保持一致）
const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 书签、分组与最近打开仓库持久化文件名与结构版本号
const BOOKMARK_STORE_FILE_NAME: &str = "bookmarks.json";
const BOOKMARK_STORE_SCHEMA_VERSION: u32 = 1;

/// 最近打开仓库列表最大保留条数
const MAX_RECENT_REPOS: usize = 32;

/// 书签摘要受监管只读 Git 探测默认单命令超时（防止慢盘或卡死进程阻塞工作线程）
const BOOKMARK_SUMMARY_GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// 异步书签摘要探测最大并发度（通过 Tokio Semaphore 限流，避免大量书签并发引发子进程风暴）
const BOOKMARK_SUMMARY_MAX_CONCURRENCY: usize = 4;

/// 书签存储原子替换临时文件单调序号
static NEXT_BOOKMARK_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 仓库打开会话全局单调递增代次发生器（从 1 开始，确保跨关闭重开与跨独立管理器实例永不碰撞）
static NEXT_SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 单个已打开仓库会话的不可变身份与关闭状态令牌：
/// - 每次打开仓库会话（含持写重开新建会话代次）分配全局单调递增的 `session_generation`（>= 1）；
/// - 关仓时先经 `launch_gate` 互斥协调再原子将 `closed` 置为 `true` 并摘除句柄与清理租约，旧代次令牌永久失效且绝不复活；
/// - 供 `git/reader.rs` 图片预览签发/解析、`git/cli_writer.rs` 写进程启动许可与 `watcher.rs` 防错代停机共用，完全兼容独立非 `shared()` 管理器实例。
#[derive(Debug)]
pub struct RepoSessionToken {
    repo_id: String,
    session_generation: u64,
    closed: Arc<AtomicBool>,
    /// 会话关闭与写进程实际 `spawn` 之间的轻量互斥门控（仅在同步 `spawn` 瞬间持有，绝不跨 `.await` 持有，I-R2-P1-02）
    launch_gate: StdMutex<bool>,
    closed_notify: Arc<Notify>,
}

/// 写命令实际拉起子进程期间持有的短期会话启动许可（I-R2-P1-02）：
/// 持有该许可期间，同一会话的 `mark_closed()` 将等待同步 `spawn` 完成后才继续，
/// 彻底闭合“最后文件系统核验与实际启动子进程之间会话被并发关闭”的竞态窗口。
#[derive(Debug)]
pub struct SessionLaunchPermit<'a> {
    _guard: MutexGuard<'a, bool>,
}

impl RepoSessionToken {
    fn new(repo_id: String) -> Arc<Self> {
        let session_generation = NEXT_SESSION_GENERATION
            .fetch_add(1, Ordering::SeqCst)
            .max(1);
        Arc::new(Self {
            repo_id,
            session_generation,
            closed: Arc::new(AtomicBool::new(false)),
            launch_gate: StdMutex::new(false),
            closed_notify: Arc::new(Notify::new()),
        })
    }

    /// 返回该会话所属仓库的唯一标识 `repo_id`
    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    /// 返回本次打开会话的全局单调递增代次（>= 1）
    pub fn session_generation(&self) -> u64 {
        self.session_generation
    }

    /// 查询该会话是否已被关闭（原子读取）
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// 查询该会话当前是否仍处于有效未关闭状态
    pub fn is_active(&self) -> bool {
        !self.is_closed()
    }

    /// 原子申请“会话仍处于活跃状态”的写进程启动许可（I-R2-P1-02）：
    /// 许可仅覆盖同步 `spawn` 瞬间，绝不跨 `.await` 或子进程等待持有；若会话已关闭则返回 `None`。
    pub fn try_acquire_launch_permit(&self) -> Option<SessionLaunchPermit<'_>> {
        let guard = lock_mutex(&self.launch_gate);
        if *guard || self.is_closed() {
            return None;
        }
        Some(SessionLaunchPermit { _guard: guard })
    }

    /// 返回底层原子关闭标记句柄（供跨模块共享观测）
    pub fn closed_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closed)
    }

    /// 异步等待该打开会话被关闭（先注册 Notify 监听节点再读取原子标记，杜绝并发唤醒丢失，零 `tokio::select!`）
    pub async fn closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            let mut pinned = std::pin::pin!(notified);
            pinned.as_mut().enable();
            if self.is_closed() {
                return;
            }
            pinned.await;
            if self.is_closed() {
                return;
            }
        }
    }

    fn mark_closed(&self) {
        let already_closed = {
            let mut guard = lock_mutex(&self.launch_gate);
            *guard = true;
            self.closed.swap(true, Ordering::SeqCst)
        };
        if !already_closed {
            self.closed_notify.notify_waiters();
        }
    }
}

/// 获取短期内存互斥锁（遇毒化时平滑恢复内部状态，绝不跨 `.await` 持有）
fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 规范化解析后的仓库身份路径与物理目录节点身份集合（I-R2-P1-05）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalRepoPaths {
    /// 经规范化后的工作区根目录
    pub worktree_root: PathBuf,
    /// 经规范化后的 `.git` 元数据目录（linked worktree 指向 `.../worktrees/<name>`）
    pub git_dir: PathBuf,
    /// 经规范化后的共享公共目录
    pub common_dir: PathBuf,
    /// 工作区根目录底层物理文件节点身份（dev/ino 或 Windows volume/file index）
    pub worktree_identity: crate::platform::FileIdentity,
    /// `.git` 元数据目录底层物理文件节点身份
    pub git_dir_identity: crate::platform::FileIdentity,
    /// 共享公共目录底层物理文件节点身份
    pub common_dir_identity: crate::platform::FileIdentity,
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
    /// 当前仓库句柄继承的受控 Git 子进程隔离环境变量覆盖（生产默认为空）
    pub git_env_overrides: Vec<(OsString, OsString)>,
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

    fn has_active_writes(&self) -> bool {
        self.active_write_count.load(Ordering::SeqCst) > 0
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
    worktree_identity: crate::platform::FileIdentity,
    git_dir_identity: crate::platform::FileIdentity,
    common_dir_identity: crate::platform::FileIdentity,
    is_linked_worktree: bool,
    env_state: EnvFixState,
    /// 可选受控 Git 子进程环境变量覆盖（生产默认为空；供隔离测试贯通 HOME / GIT_CONFIG_GLOBAL / 固定时间与身份，P1-10）
    git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
    coordinator: Arc<RepoCoordinatorEntry>,
    /// 当前活动打开会话令牌（关仓时先将旧令牌标记 `closed = true`，持写重开复用句柄时签发新代次令牌）
    session: StdMutex<Arc<RepoSessionToken>>,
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
        git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
        coordinator: Arc<RepoCoordinatorEntry>,
        version_listeners: Arc<VersionListenerHub>,
    ) -> (Arc<Self>, bool) {
        let repo_id = derive_repo_id(&canonical.git_dir);
        let mut wm = lock_mutex(&coordinator.watermarks);

        if let Some(existing) = wm.live_handle.upgrade() {
            if existing.matches_canonical(&canonical)
                && (existing.is_session_active() || coordinator.has_active_writes())
            {
                if existing.is_closed() {
                    let _ = existing.reopen_session();
                }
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

        let session_token = RepoSessionToken::new(repo_id.clone());
        let handle = Arc::new(Self {
            repo_id,
            canonical_worktree_root: canonical.worktree_root,
            canonical_git_dir: canonical.git_dir,
            canonical_common_dir: canonical.common_dir,
            worktree_identity: canonical.worktree_identity,
            git_dir_identity: canonical.git_dir_identity,
            common_dir_identity: canonical.common_dir_identity,
            is_linked_worktree: canonical.is_linked_worktree,
            env_state,
            git_env_overrides,
            coordinator: Arc::clone(&coordinator),
            session: StdMutex::new(session_token),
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

    /// 返回当前活动打开会话的全局单调递增代次（>= 1）
    pub fn session_generation(&self) -> u64 {
        lock_mutex(&self.session).session_generation()
    }

    /// 查询当前句柄关联的打开会话是否已关闭
    pub fn is_closed(&self) -> bool {
        lock_mutex(&self.session).is_closed()
    }

    /// 查询当前句柄关联的打开会话是否处于有效未关闭状态
    pub fn is_session_active(&self) -> bool {
        !self.is_closed()
    }

    /// 捕获当前打开会话的不可变令牌（含 `repo_id`、`session_generation` 与 `Arc<AtomicBool>` 关闭标记），
    /// 供图片预览签发/解析与 watcher 绑定同一有效会话
    pub fn session_token(&self) -> Arc<RepoSessionToken> {
        Arc::clone(&lock_mutex(&self.session))
    }

    /// 校验给定令牌是否仍为当前句柄的有效活动会话（同一 `repo_id`、同一 `session_generation` 且未关闭）
    pub fn is_session_token_current(&self, token: &RepoSessionToken) -> bool {
        if token.is_closed() || token.repo_id() != self.repo_id {
            return false;
        }
        let current = lock_mutex(&self.session);
        current.is_active() && current.session_generation() == token.session_generation()
    }

    /// 原子标记当前会话为已关闭并返回被关闭的会话令牌（P1-07：关仓时先使会话失效再摘除句柄）
    fn mark_session_closed(&self) -> Arc<RepoSessionToken> {
        let token = Arc::clone(&lock_mutex(&self.session));
        token.mark_closed();
        token
    }

    /// 持写期间重开复用句柄时签发严格递增代次的新会话令牌（旧令牌保持永久关闭失效）
    fn reopen_session(&self) -> Arc<RepoSessionToken> {
        let mut guard = lock_mutex(&self.session);
        guard.mark_closed();
        let next = RepoSessionToken::new(self.repo_id.clone());
        *guard = Arc::clone(&next);
        next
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

    /// 返回当前仓库句柄绑定的 `EnvFixState` 只读引用（供同写锁区间内复用同源环境状态执行只读刷新）
    pub fn env_state(&self) -> &EnvFixState {
        &self.env_state
    }

    /// 返回当前仓库句柄生效的受控 Git 子进程环境变量覆盖副本（生产默认为空列表，P1-10）
    pub fn git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        lock_mutex(&self.git_env_overrides).clone()
    }

    /// 配置当前仓库句柄（及同源管理器）的受控 Git 子进程环境变量覆盖（供隔离测试贯通子进程环境，P1-10）
    pub fn set_git_env_overrides(&self, envs: Vec<(OsString, OsString)>) {
        let mut guard = lock_mutex(&self.git_env_overrides);
        *guard = envs;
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
            worktree_identity: self.worktree_identity,
            git_dir_identity: self.git_dir_identity,
            common_dir_identity: self.common_dir_identity,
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
            && self.worktree_identity == canonical.worktree_identity
            && self.git_dir_identity == canonical.git_dir_identity
            && self.common_dir_identity == canonical.common_dir_identity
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
        let extra_envs = self.git_env_overrides();
        let scan = scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &self.env_state,
            &extra_envs,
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
        let extra_envs = self.git_env_overrides();
        let scan = scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &self.env_state,
            &extra_envs,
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
        let extra_envs = self.git_env_overrides();

        let scan = match scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            cur_state.saturating_add(1),
            cur_index,
            &self.env_state,
            &extra_envs,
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
        let extra_envs = self.git_env_overrides();

        let mut scan = scan_repo_snapshot_with_expected_identity_and_envs(
            &self.repo_id,
            &self.canonical_worktree_root,
            Some(&expected_identity),
            cur_state.saturating_add(1),
            cur_index,
            &self.env_state,
            &extra_envs,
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

    /// 校验写前/排队阶段的取消信号与会话归属（取消优先于会话过期，确保回执与终态帧一致）
    fn check_pre_write_cancel_or_session(
        &self,
        operation_id: &str,
        session_token: Option<&RepoSessionToken>,
        cancel: Option<&CancellationToken>,
        cancel_message: &str,
    ) -> Result<(), AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(operation_id.to_string()),
                cancel_message,
                Some(cur_state),
                Some(cur_index),
            ));
        }
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                let (cur_state, cur_index) = self.current_versions();
                return Err(AppError::stale_state(
                    format!(
                        "仓库会话 '{}'（代次 {}）已关闭或已被新会话替代，拒绝执行旧会话写操作 '{}'",
                        self.repo_id,
                        tok.session_generation(),
                        operation_id
                    ),
                    Some(operation_id.to_string()),
                    Some(cur_state),
                    Some(cur_index),
                ));
            }
        }
        Ok(())
    }

    /// 无宏（零 `tokio::select!`）获取本仓库串行写锁，并在排队等待期间实时响应 `cancel` 与 `session_token` 关闭信号。
    ///
    /// 返回 `(guard, waited_in_queue)`：
    /// - 队列空闲时经 `try_lock()` 立刻获取（`waited_in_queue = false`），保持既有空队列 `execute_write` 预取消强制重扫契约；
    /// - 队列繁忙时在 `std::future::poll_fn` 中同时轮询 `write_mutex.lock()`、`cancel.cancelled()` 与 `session_token.closed()`，
    ///   一旦取消或旧会话关闭则立刻中断排队返回错误，绝不阻塞等待前序写操作或在前序写推进版本后误报 `StaleState`（R1-P1-08 / R1-P1-11）。
    async fn acquire_write_mutex_cancellable<'a>(
        &'a self,
        operation_id: &str,
        session_token: Option<&RepoSessionToken>,
        cancel: Option<&CancellationToken>,
        short_circuit_if_already_cancelled: bool,
    ) -> Result<(tokio::sync::MutexGuard<'a, ()>, bool), AppError> {
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{operation_id}' 在进入写队列前已取消"),
                )?;
            }
        }
        if short_circuit_if_already_cancelled && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(operation_id.to_string()),
                format!("写操作 '{operation_id}' 在进入写队列前已取消"),
                Some(cur_state),
                Some(cur_index),
            ));
        }

        if let Ok(guard) = self.coordinator.write_mutex.try_lock() {
            return Ok((guard, false));
        }

        self.check_pre_write_cancel_or_session(
            operation_id,
            session_token,
            cancel,
            &format!("写操作 '{operation_id}' 在排队等待写锁前已取消"),
        )?;

        let mut lock_fut = std::pin::pin!(self.coordinator.write_mutex.lock());
        let mut cancel_fut = std::pin::pin!(async {
            if let Some(tok) = cancel {
                tok.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        });
        let mut session_closed_fut = std::pin::pin!(async {
            if let Some(tok) = session_token {
                tok.closed().await;
            } else {
                std::future::pending::<()>().await;
            }
        });

        let guard = std::future::poll_fn(|cx| {
            if let Err(err) = self.check_pre_write_cancel_or_session(
                operation_id,
                session_token,
                cancel,
                &format!("写操作 '{operation_id}' 在排队等待写锁期间已取消"),
            ) {
                return std::task::Poll::Ready(Err(err));
            }
            if let std::task::Poll::Ready(guard) = lock_fut.as_mut().poll(cx) {
                if let Err(err) = self.check_pre_write_cancel_or_session(
                    operation_id,
                    session_token,
                    cancel,
                    &format!("写操作 '{operation_id}' 在获取写锁瞬间已取消"),
                ) {
                    drop(guard);
                    return std::task::Poll::Ready(Err(err));
                }
                return std::task::Poll::Ready(Ok(guard));
            }
            if cancel.is_some() && cancel_fut.as_mut().poll(cx).is_ready() {
                if let Err(err) = self.check_pre_write_cancel_or_session(
                    operation_id,
                    session_token,
                    cancel,
                    &format!("写操作 '{operation_id}' 在排队等待写锁期间已取消"),
                ) {
                    return std::task::Poll::Ready(Err(err));
                }
            }
            if session_token.is_some() && session_closed_fut.as_mut().poll(cx).is_ready() {
                if let Err(err) = self.check_pre_write_cancel_or_session(
                    operation_id,
                    session_token,
                    cancel,
                    &format!("写操作 '{operation_id}' 在排队等待写锁期间会话已关闭"),
                ) {
                    return std::task::Poll::Ready(Err(err));
                }
            }
            std::task::Poll::Pending
        })
        .await?;

        Ok((guard, true))
    }

    /// 在本仓库独立串行写队列中执行写操作：
    /// 1. 排队等待写锁期间实时响应 `cancel` 立即中断返回 `Cancelled`，拿锁后实时重验仓库规范身份、恢复状态、实际 HEAD 与 Index 内容指纹；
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

    /// 在本仓库独立串行写队列中执行会话绑定写操作，并在写后强制重扫后、释放写锁前执行 `post_publish` 异步收尾回调（R1-P1-08 / R1-P1-10 / R1-P1-11）：
    /// - 入队前、排队等锁期间与拿锁后全程核对不可变 `session_token` 与 `cancel`（零 `tokio::select!`），旧会话关闭或取消触发时立即退出；
    /// - `write_op` 成功且写后重扫成功发布新快照后，**在仍持有 `write_mutex` 未释锁时**调用 `post_publish(val, latest_snapshot, None)`；
    /// - `write_op` 成功但写后重扫失败时，先标记 `needs_recovery` 再**在仍持有 `write_mutex` 时**调用 `post_publish(val, self.latest_snapshot(), Some(rescan_err))`，
    ///   确保已成功的远端同步不会因后续刷新失败被伪装为写入失败；
    /// - `write_op` 返回 `Err(_)` 时不调用 `post_publish`，沿用既有错误与双重错误返回路径。
    pub async fn execute_write_for_session_with_post_publish<T, R, F, Fut, P, PFut>(
        &self,
        request: WriteOpRequest,
        session_token: &RepoSessionToken,
        cancel: Option<&CancellationToken>,
        write_op: F,
        post_publish: P,
    ) -> Result<WriteOpOutcome<R>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        P: FnOnce(T, RepoSnapshot, Option<AppError>) -> PFut,
        PFut: Future<Output = Result<(R, RepoSnapshot), AppError>>,
    {
        self.execute_write_core(
            request,
            Some(session_token),
            cancel,
            true,
            true,
            write_op,
            post_publish,
            None,
            None,
        )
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
        self.execute_write_core(
            request,
            None,
            cancel,
            false,
            false,
            write_op,
            |value, snapshot, _rescan_err| async move { Ok((value, snapshot)) },
            post_sync_scan_hook,
            post_rescan_hook,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_write_core<T, R, F, Fut, P, PFut>(
        &self,
        request: WriteOpRequest,
        session_token: Option<&RepoSessionToken>,
        cancel: Option<&CancellationToken>,
        short_circuit_if_already_cancelled: bool,
        allow_rescan_error_in_post_publish: bool,
        write_op: F,
        post_publish: P,
        post_sync_scan_hook: Option<PostScanHook>,
        post_rescan_hook: Option<PostScanHook>,
    ) -> Result<WriteOpOutcome<R>, AppError>
    where
        F: FnOnce(WriteContext) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
        P: FnOnce(T, RepoSnapshot, Option<AppError>) -> PFut,
        PFut: Future<Output = Result<(R, RepoSnapshot), AppError>>,
    {
        if request.operation_id.trim().is_empty() {
            return Err(AppError::invalid_input(
                "Write operation_id must not be empty",
            ));
        }

        // 入队计数前先拦截已关闭旧会话或需要短路的提前取消，避免无效旧会话拉高 active_write_count
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    &request.operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{}' 在入队前已取消", request.operation_id),
                )?;
            }
        }
        if short_circuit_if_already_cancelled && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "写操作在进入写队列前已取消",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let _active_counter =
            ActiveWriteCounterGuard::enter(Arc::clone(&self.coordinator.active_write_count));
        let (_write_guard, waited_in_queue) = self
            .acquire_write_mutex_cancellable(
                &request.operation_id,
                session_token,
                cancel,
                short_circuit_if_already_cancelled,
            )
            .await?;

        // 拿锁后优先复核会话归属与取消态，避免排队期间被取消或关仓的操作继续执行或误报 StaleState
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    &request.operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{}' 在获取写锁后已取消", request.operation_id),
                )?;
            }
        }
        if (waited_in_queue || short_circuit_if_already_cancelled)
            && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "写操作在获取写锁后、执行前已取消",
                Some(cur_state),
                Some(cur_index),
            ));
        }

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

        // 盘面预同步完成后再次优先核对会话归属与取消态，杜绝取消与 StaleState 竞争矛盾
        if let Some(tok) = session_token {
            if !self.is_session_token_current(tok) {
                self.check_pre_write_cancel_or_session(
                    &request.operation_id,
                    Some(tok),
                    cancel,
                    &format!("写操作 '{}' 在写前状态校验期间已取消", request.operation_id),
                )?;
            }
        }
        if (waited_in_queue || short_circuit_if_already_cancelled)
            && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            let (cur_state, cur_index) = self.current_versions();
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "写操作在写前状态校验期间已取消",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let cancelled_before_entry = cancel.is_some_and(CancellationToken::is_cancelled);

        // 2. 快速校验乐观预期版本（取消态优先于 StaleState；非取消态在外部锁检测前提前拦截明显过期版本）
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
            if !cancelled_before_entry {
                validate_expected_versions(&request, guard.state_version, guard.index_version)?;
            }
            (guard.state_version, guard.index_version)
        };

        // 3. 外部 index.lock 检测：存在时原样保留绝不删除，返回可重试的 ExternalLock 错误
        if !cancelled_before_entry {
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
            if let Some(tok) = session_token {
                if !self.is_session_token_current(tok) {
                    let cur_state = guard.state_version;
                    let cur_index = guard.index_version;
                    drop(guard);
                    if cancel.is_some_and(CancellationToken::is_cancelled) {
                        return Err(AppError::cancelled(
                            Some(request.operation_id),
                            "写操作在进入写临界区前已取消",
                            Some(cur_state),
                            Some(cur_index),
                        ));
                    }
                    return Err(AppError::stale_state(
                        format!(
                            "仓库会话 '{}'（代次 {}）在进入写临界区前已关闭",
                            self.repo_id,
                            tok.session_generation()
                        ),
                        Some(request.operation_id),
                        Some(cur_state),
                        Some(cur_index),
                    ));
                }
            }
            if !cancel.is_some_and(CancellationToken::is_cancelled) {
                validate_expected_versions(&request, guard.state_version, guard.index_version)?;
            }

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
            } else if session_token.is_some_and(|tok| !self.is_session_token_current(tok)) {
                Err(AppError::stale_state(
                    format!(
                        "仓库会话 '{}' 在写操作 '{}' 启动前已关闭",
                        self.repo_id, request.operation_id
                    ),
                    Some(request.operation_id.clone()),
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
                    git_env_overrides: self.git_env_overrides(),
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
                let extra_envs = self.git_env_overrides();
                match scan_repo_snapshot_with_expected_identity_and_envs(
                    &self.repo_id,
                    &self.canonical_worktree_root,
                    Some(&expected_identity),
                    base_state.saturating_add(1),
                    base_index,
                    &self.env_state,
                    &extra_envs,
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
                    Ok(value) => {
                        let (final_value, final_snapshot) =
                            post_publish(value, latest_snapshot, None).await?;
                        Ok(WriteOpOutcome {
                            value: final_value,
                            snapshot: final_snapshot,
                        })
                    }
                    Err(mut err) => {
                        if err.operation_id.is_none() {
                            err.operation_id = Some(request.operation_id);
                        }
                        Err(err.with_latest_versions(Some(latest_state), Some(latest_index)))
                    }
                }
            }
            Err(rescan_err) => {
                let primary_err = write_result.as_ref().err();
                let (fb_state, fb_index) = self.mark_rescan_failure(
                    &request.operation_id,
                    primary_err,
                    &rescan_err,
                    &mut epoch_guard,
                );
                match write_result {
                    Ok(value) if allow_rescan_error_in_post_publish => {
                        let fallback_snapshot = self.latest_snapshot();
                        let rescan_code_str = format!("{:?}", rescan_err.code);
                        let rescan_msg = rescan_err.message.clone();
                        let rescan_details = rescan_err.details.clone();
                        match post_publish(value, fallback_snapshot, Some(rescan_err)).await {
                            Ok((final_value, final_snapshot)) => Ok(WriteOpOutcome {
                                value: final_value,
                                snapshot: final_snapshot,
                            }),
                            Err(mut post_err) => {
                                // I-R2-P1-03 / D-R2-P1-04：post_publish 返回错误时必须完整保留重扫恢复标记、最新版本号与重扫错误诊断，绝不吞掉恢复上下文
                                if post_err.operation_id.is_none() {
                                    post_err.operation_id = Some(request.operation_id);
                                }
                                if post_err.latest_state_version.is_none() {
                                    post_err.latest_state_version = Some(fb_state);
                                }
                                if post_err.latest_index_version.is_none() {
                                    post_err.latest_index_version = Some(fb_index);
                                }
                                if self.needs_recovery() {
                                    let obj = match post_err
                                        .details
                                        .as_mut()
                                        .and_then(serde_json::Value::as_object_mut)
                                    {
                                        Some(existing) => existing,
                                        None => {
                                            post_err.details = Some(serde_json::json!({}));
                                            post_err
                                                .details
                                                .as_mut()
                                                .and_then(serde_json::Value::as_object_mut)
                                                .expect("initialized json object")
                                        }
                                    };
                                    obj.entry("needsRecovery".to_string())
                                        .or_insert(serde_json::Value::Bool(true));
                                    obj.entry("rescanError".to_string())
                                        .or_insert(serde_json::Value::String(rescan_msg));
                                    obj.entry("rescanErrorCode".to_string())
                                        .or_insert(serde_json::Value::String(rescan_code_str));
                                    if let Some(rd) = rescan_details {
                                        obj.entry("rescanDetails".to_string()).or_insert(rd);
                                    }
                                }
                                Err(post_err)
                            }
                        }
                    }
                    Ok(_) => Err(build_rescan_failure_error(
                        request.operation_id,
                        None,
                        rescan_err,
                        fb_state,
                        fb_index,
                    )),
                    Err(primary_err) => Err(build_rescan_failure_error(
                        request.operation_id,
                        Some(primary_err),
                        rescan_err,
                        fb_state,
                        fb_index,
                    )),
                }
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

    /// 在写操作本身已成功但写后刷新（例如分支操作后的 `list_refs` 或版本对齐）失败时，
    /// 原子置位 `recovery.needs_recovery = true` 以在恢复完成前阻止后续写操作重复执行，
    /// 并返回当前最新 `(state_version, index_version)`（C-R1-P1-04）。
    pub fn mark_post_write_refresh_failure(
        &self,
        operation_id: &str,
        refresh_err: &AppError,
    ) -> (u64, u64) {
        let (fb_state, fb_index, next_epoch, next_read_seq) = {
            let mut guard = lock_mutex(&self.state);
            guard.active_write_epoch = None;
            guard.publish_epoch = guard.publish_epoch.saturating_add(1);
            guard.recovery.needs_recovery = true;
            guard.recovery.last_failed_op_id = Some(operation_id.to_string());
            guard.recovery.primary_error = None;
            guard.recovery.rescan_error = Some(sanitize_diagnostic(&refresh_err.message));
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

/// 正在并发打开中的仓库保留位记录（按规范 `repo_id` 唯一占位，防止同仓多窗并发互搏）
#[derive(Debug, Clone)]
struct OpenReservation {
    reservation_id: u64,
    repo_id: String,
    window_label: String,
    canonical_worktree_path: String,
    canonical_git_dir_path: String,
}

/// 窗口与仓库双向绑定表、并发打开保留位及 Clone 待交付核验状态（单一锁管理，统一锁序 `window_bindings -> registry`，绝不跨 `.await` 持有，I-R2-P1-01）
#[derive(Debug)]
struct WindowBindingState {
    next_window_seq: u64,
    next_reservation_id: u64,
    /// `window_label -> repo_id`
    window_to_repo: HashMap<String, String>,
    /// `repo_id -> 已绑定窗口标签列表`（按绑定顺序保留，支持同仓多窗引用计数）
    repo_to_windows: HashMap<String, Vec<String>>,
    /// 正在并发打开中的仓库保留位：`repo_id -> OpenReservation`
    opening_by_repo: HashMap<String, OpenReservation>,
    /// 正在并发打开中已预留的窗口标签：`window_label -> repo_id`
    reserved_windows: HashMap<String, String>,
    /// Clone 成功交付后等待首次开窗接管提交的物理仓库身份与精确会话代次表（并入同锁消除锁序反转，I-R2-P1-01 / I-R2-P1-04）
    pending_clone_deliveries: Vec<ExpectedCloneDelivery>,
    /// 保留位提交或回滚时的状态变更通知（供新窗口启动瞬时等待对应标签完成提交）
    commit_notify: Arc<Notify>,
    /// 无丢唤醒的窗口绑定/交付状态单调序列通道（供已认领 Clone 交付的并发开窗有序等待，RES-R1-P1-02）
    commit_seq_tx: watch::Sender<u64>,
}

impl Default for WindowBindingState {
    fn default() -> Self {
        let (commit_seq_tx, _) = watch::channel(0u64);
        Self {
            next_window_seq: 0,
            next_reservation_id: 0,
            window_to_repo: HashMap::new(),
            repo_to_windows: HashMap::new(),
            opening_by_repo: HashMap::new(),
            reserved_windows: HashMap::new(),
            pending_clone_deliveries: Vec::new(),
            commit_notify: Arc::new(Notify::new()),
            commit_seq_tx,
        }
    }
}

impl WindowBindingState {
    /// 推进单调状态序列并返回 `commit_notify` 句柄，保证任何持锁后订阅的等待方绝不丢失唤醒（RES-R1-P1-02）
    fn signal_state_change_locked(&self) -> Arc<Notify> {
        self.commit_seq_tx.send_modify(|seq| {
            *seq = seq.saturating_add(1);
        });
        Arc::clone(&self.commit_notify)
    }

    fn is_window_label_in_use(&self, label: &str) -> bool {
        self.window_to_repo.contains_key(label) || self.reserved_windows.contains_key(label)
    }

    /// 分配不与已绑定窗口或并发占位窗口冲突的窗口标签（优先采用空闲的 `preferred`）
    fn allocate_window_label(&mut self, preferred: Option<&str>) -> String {
        if let Some(raw) = preferred {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !self.is_window_label_in_use(trimmed) {
                return trimmed.to_string();
            }
        }
        loop {
            self.next_window_seq = self.next_window_seq.saturating_add(1);
            let candidate = format!("{REPO_WINDOW_LABEL_PREFIX}{}", self.next_window_seq);
            if !self.is_window_label_in_use(&candidate) {
                return candidate;
            }
        }
    }

    /// 绑定窗口到目标仓库；若该窗口原绑定了另一旧仓且旧仓不再被任何窗口或并发保留位引用，返回 `Some(prev_repo_id)`
    fn bind_locked(&mut self, window_label: &str, repo_id: &str) -> Option<String> {
        if self
            .window_to_repo
            .get(window_label)
            .is_some_and(|prev_repo| prev_repo == repo_id)
        {
            return None;
        }
        let mut unreferenced_prev = None;
        if let Some(prev_repo) = self
            .window_to_repo
            .insert(window_label.to_string(), repo_id.to_string())
        {
            let became_empty = match self.repo_to_windows.get_mut(&prev_repo) {
                Some(labels) => {
                    labels.retain(|lbl| lbl != window_label);
                    labels.is_empty()
                }
                None => true,
            };
            if became_empty {
                self.repo_to_windows.remove(&prev_repo);
                if !self.opening_by_repo.contains_key(&prev_repo) {
                    unreferenced_prev = Some(prev_repo);
                }
            }
        }
        let labels = self.repo_to_windows.entry(repo_id.to_string()).or_default();
        if !labels.iter().any(|lbl| lbl == window_label) {
            labels.push(window_label.to_string());
        }
        unreferenced_prev
    }

    /// 解除窗口绑定并返回 `(repo_id, still_referenced)`（保留位亦计入引用，防止误关正并发打开中的仓库）
    fn unbind_locked(&mut self, window_label: &str) -> Option<(String, bool)> {
        let repo_id = self.window_to_repo.remove(window_label)?;
        let has_other_windows = if let Some(labels) = self.repo_to_windows.get_mut(&repo_id) {
            labels.retain(|lbl| lbl != window_label);
            if labels.is_empty() {
                self.repo_to_windows.remove(&repo_id);
                false
            } else {
                true
            }
        } else {
            false
        };
        let still_referenced = has_other_windows || self.opening_by_repo.contains_key(&repo_id);
        Some((repo_id, still_referenced))
    }

    fn unbind_all_for_repo_locked(&mut self, repo_id: &str) {
        if let Some(labels) = self.repo_to_windows.remove(repo_id) {
            for label in labels {
                if self
                    .window_to_repo
                    .get(&label)
                    .is_some_and(|owner| owner == repo_id)
                {
                    self.window_to_repo.remove(&label);
                }
            }
        }
    }

    fn window_label_for_repo_locked(&self, repo_id: &str) -> Option<String> {
        self.repo_to_windows
            .get(repo_id)
            .and_then(|labels| labels.first())
            .cloned()
    }

    fn repo_id_for_window_locked(&self, window_label: &str) -> Option<String> {
        self.window_to_repo.get(window_label).cloned()
    }
}

/// 并发打开保留位 RAII 守卫：打开失败、取消、panic 或 Future 提前 Drop 时自动回收占位，绝不留僵尸条目
struct OpenReservationGuard<'a> {
    window_bindings: &'a StdMutex<WindowBindingState>,
    repo_id: String,
    window_label: String,
    reservation_id: u64,
    disarmed: bool,
}

impl OpenReservationGuard<'_> {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for OpenReservationGuard<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let notify = {
            let mut state = lock_mutex(self.window_bindings);
            if state
                .opening_by_repo
                .get(&self.repo_id)
                .is_some_and(|rec| rec.reservation_id == self.reservation_id)
            {
                state.opening_by_repo.remove(&self.repo_id);
            }
            if state
                .reserved_windows
                .get(&self.window_label)
                .is_some_and(|owner| owner == &self.repo_id)
            {
                state.reserved_windows.remove(&self.window_label);
            }
            // 开窗保留位未提交即释放时，恢复被该保留位认领的 Clone 待交付记录，确保重试仍受物理身份核验保护（I-R2-P1-04）
            for entry in &mut state.pending_clone_deliveries {
                if entry.claimed_by_reservation_id == Some(self.reservation_id) {
                    entry.claimed_by_reservation_id = None;
                }
            }
            state.signal_state_change_locked()
        };
        notify.notify_waiters();
    }
}

/// 一次关仓、窗口切仓或最后窗口引用解除后一次性原子摘除的会话资源：
/// 对应会话令牌在摘除前已置为关闭，具体 `watcher` 实例已按精确 `session_generation` 摘除并触发非阻塞 `stop()`，
/// 调用方可在锁外执行 `wait_for_watcher_stop().await`，严禁再按 `repo_id` 二次查找（P1-05）。
#[derive(Debug)]
pub struct ClosedRepoSession {
    /// 被关闭的仓库唯一标识
    pub repo_id: String,
    /// 被关闭会话的精确全局单调代次
    pub session_generation: u64,
    /// 已原子标记为关闭失效的会话令牌
    pub session_token: Option<Arc<RepoSessionToken>>,
    /// 被摘除的仓库句柄（若仓库当时处于已初始化状态）
    pub handle: Option<Arc<RepoHandle>>,
    /// 对应本次会话代次被一次性摘除的具体 watcher 实例
    pub watcher: Option<Arc<crate::watcher::RepoWatcher>>,
}

impl ClosedRepoSession {
    /// 在锁外等待本次被摘除的具体 watcher 实例彻底退出，绝不再按 `repo_id` 二次查找（消除错代停机竞态）
    pub async fn wait_for_watcher_stop(&self) {
        if let Some(ref watcher) = self.watcher {
            watcher.stop_and_wait().await;
        }
    }
}

/// 原子摘除阶段暂存的数据（在释放全部内部锁后转为 `ClosedRepoSession` 并执行锁外收尾）
struct DetachRepoPlan {
    repo_id: String,
    session_generation: u64,
    session_token: Option<Arc<RepoSessionToken>>,
    handle: Option<Arc<RepoHandle>>,
    watcher: Option<Arc<crate::watcher::RepoWatcher>>,
}

/// 两阶段窗口聚焦/开窗的预备结果（P1-01：使开窗保留位全程覆盖 watcher 启动与真实 Webview 建窗）
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum WindowFocusPreparation {
    /// 仓库已绑定既有窗口，可直接聚焦（附带最新句柄与快照）
    FocusedExisting {
        response: WindowFocusResponse,
        handle: Arc<RepoHandle>,
    },
    /// 同仓正处于并发开窗保留期（含 watcher 启动或真实建窗尚未完成），直接返回 `ReservedConcurrent`
    ReservedConcurrent { response: WindowFocusResponse },
    /// 新窗口已打开句柄并持续持有保留位：
    /// 调用方应在启动 watcher 与创建真实 Webview 窗口全部成功后调用 `commit().await` 一次性提交绑定与最近记录；
    /// 任一步失败调用 `rollback()` / `rollback_and_wait().await` 或直接 Drop 均自动回滚保留位与未引用资源。
    ReservedNew(PendingWindowOpen),
}

/// 持有开窗并发保留位的两阶段守卫（覆盖仓库打开、watcher 启动、真实 Webview 建窗及物理身份最终提交全过程，I-R2-P1-04 / I-R2-P1-05）
#[derive(Debug)]
pub struct PendingWindowOpen {
    manager: Arc<RepoManager>,
    reservation_id: u64,
    repo_id: String,
    window_label: String,
    canonical: CanonicalRepoPaths,
    canonical_worktree_path: String,
    canonical_git_dir_path: String,
    handle: Arc<RepoHandle>,
    snapshot: RepoSnapshot,
    /// 本次开窗前该仓库是否尚无已注册句柄（用于失败回滚时判定是否摘除未引用句柄）
    opened_fresh_handle: bool,
    /// 若本次开窗承接了一条活跃 Clone 待交付预期，全程携带至 `commit_with_cleanup()` 最终校验并提交后再移除（I-R2-P1-04 / I-R2-P1-05）
    claimed_clone_delivery: Option<ExpectedCloneDelivery>,
    settled: bool,
}

impl PendingWindowOpen {
    /// 返回本次预备打开的仓库 `repo_id`
    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    /// 返回为本次新窗口预留的 `window_label`
    pub fn window_label(&self) -> &str {
        &self.window_label
    }

    /// 返回冻结的规范工作区路径字符串
    pub fn canonical_worktree_path(&self) -> &str {
        &self.canonical_worktree_path
    }

    /// 返回冻结的规范 `.git` 目录路径字符串
    pub fn canonical_git_dir_path(&self) -> &str {
        &self.canonical_git_dir_path
    }

    /// 返回本次打开的共享仓库句柄引用（供调用方启动 watcher）
    pub fn handle(&self) -> &Arc<RepoHandle> {
        &self.handle
    }

    /// 返回本次打开捕获的仓库快照引用
    pub fn snapshot(&self) -> &RepoSnapshot {
        &self.snapshot
    }

    /// 仅提交窗口绑定与交付消费、不立即写入最近打开记录（供 `lib.rs` 先完成原生窗口 `show`/`set_focus` 后再记录最近仓库，并在激活失败时完整回滚，RES-R1-P1-03）。
    /// 提交前复核会话存活、规范路径、三个底层物理目录身份及预约/交付归属。
    pub async fn commit_binding_only_with_cleanup(
        self,
    ) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>> {
        self.commit_inner(false, None::<fn() -> std::future::Ready<()>>)
            .await
    }

    /// 在 watcher 启动与真实 Webview 建窗全部成功后一次性提交窗口绑定并记录最近打开仓库（含精确代次失败清理返回值，I-R2-P1-04 / I-R2-P1-05 / RES-R1-P1-03）：
    /// - 提交前强制复核会话存活、规范路径及三个底层物理目录身份（`worktree` / `git_dir` / `common_dir`）均未漂移；
    /// - 异步校验完成后，在统一锁序 `window_bindings -> registry` 内重新确认预约 ID、注册句柄、会话代次与交付归属，再提交绑定；
    /// - 若承接 Clone 待交付预期且异步建窗期间发生跨路径或同路径物理替换，立即消费该交付预期、按精确代次摘除原会话并返回 `FocusOrOpenFailure`（含 `ClosedRepoSession`）；
    /// - 仅在最终绑定提交成功时才移除被认领的待交付记录。
    pub async fn commit_with_cleanup(self) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>> {
        self.commit_inner(true, None::<fn() -> std::future::Ready<()>>)
            .await
    }

    /// 测试专用钩子入口：在异步身份校验完成后、统一提交锁获取前注入并发关仓/撤销竞态，验证提交前二次资格确认（RES-R1-P1-03）
    #[cfg(test)]
    pub(crate) async fn commit_with_cleanup_after_async_verify_hook<F, Fut>(
        self,
        after_verify_hook: F,
    ) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        self.commit_inner(true, Some(after_verify_hook)).await
    }

    async fn commit_inner<F, Fut>(
        mut self,
        record_recent: bool,
        after_verify_hook: Option<F>,
    ) -> Result<WindowFocusResponse, Box<FocusOrOpenFailure>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        if self.handle.is_closed()
            || self
                .claimed_clone_delivery
                .as_ref()
                .is_some_and(|d| self.handle.session_generation() != d.session_generation)
        {
            let (state_ver, index_ver) = self.handle.current_versions();
            let closed = self.rollback_inner(self.claimed_clone_delivery.is_some());
            return Err(FocusOrOpenFailure::boxed(
                AppError::stale_state(
                    format!(
                        "Repository session '{}' closed before window '{}' could be committed",
                        self.repo_id, self.window_label
                    ),
                    None,
                    Some(state_ver),
                    Some(index_ver),
                ),
                closed,
            ));
        }

        if let Err(err) = self.handle.verify_matches_canonical(&self.canonical, None) {
            let closed = self.rollback_inner(self.claimed_clone_delivery.is_some());
            return Err(FocusOrOpenFailure::boxed(err, closed));
        }

        if let Some(delivery) = self.claimed_clone_delivery.clone() {
            let expected_canonical = self.canonical.clone();
            let delivery_probe = tokio::task::spawn_blocking(move || {
                let raw_res = resolve_canonical_repo_paths(&delivery.raw_target_path);
                let canon_res = resolve_canonical_repo_paths(&expected_canonical.worktree_root);
                (raw_res, canon_res)
            })
            .await
            .map_err(|err| {
                let closed = self.rollback_inner(false);
                FocusOrOpenFailure::boxed(
                    AppError::internal_error(format!(
                        "Failed joining clone delivery commit identity verification task: {err}"
                    )),
                    closed,
                )
            })?;

            let (raw_res, canon_res) = delivery_probe;
            let live_match_err: Option<AppError> = match (raw_res, canon_res) {
                (Ok(live_raw), Ok(live_canon)) => {
                    let raw_repo_id = derive_repo_id(&live_raw.git_dir);
                    let canon_repo_id = derive_repo_id(&live_canon.git_dir);
                    let paths_match = raw_repo_id == delivery.expected_repo_id
                        && canon_repo_id == delivery.expected_repo_id
                        && live_raw.worktree_root == delivery.canonical_worktree_root
                        && live_raw.git_dir == delivery.canonical_git_dir
                        && live_raw.common_dir == delivery.canonical_common_dir
                        && live_canon.worktree_root == delivery.canonical_worktree_root
                        && live_canon.git_dir == delivery.canonical_git_dir
                        && live_canon.common_dir == delivery.canonical_common_dir;
                    let physical_match = live_raw.worktree_identity == delivery.worktree_identity
                        && live_raw.git_dir_identity == delivery.git_dir_identity
                        && live_raw.common_dir_identity == delivery.common_dir_identity
                        && live_canon.worktree_identity == delivery.worktree_identity
                        && live_canon.git_dir_identity == delivery.git_dir_identity
                        && live_canon.common_dir_identity == delivery.common_dir_identity;
                    if paths_match && physical_match {
                        None
                    } else {
                        let actual_repo_id = if raw_repo_id != delivery.expected_repo_id {
                            raw_repo_id
                        } else {
                            canon_repo_id
                        };
                        let (cur_state, cur_index) = self.handle.current_versions();
                        Some(
                            AppError::stale_state(
                                format!(
                                    "Clone delivery repository identity drifted during async window creation: expected repo '{}' (op '{}'), actual repo '{}' (physical_match={})",
                                    delivery.expected_repo_id,
                                    delivery.operation_id,
                                    actual_repo_id,
                                    physical_match
                                ),
                                None,
                                Some(cur_state),
                                Some(cur_index),
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "clone_delivery_repo_id_mismatch",
                                "expectedRepoId": delivery.expected_repo_id,
                                "actualRepoId": actual_repo_id,
                                "operationId": delivery.operation_id,
                                "cloneGeneration": delivery.clone_generation,
                                "sessionGeneration": delivery.session_generation,
                                "physicalIdentityDrifted": !physical_match,
                            }))
                            .sanitize(),
                        )
                    }
                }
                (Err(err), _) | (_, Err(err)) => {
                    let (cur_state, cur_index) = self.handle.current_versions();
                    Some(
                        AppError::stale_state(
                            format!(
                                "Clone delivery target path became invalid during async window creation for repo '{}': {}",
                                delivery.expected_repo_id, err.message
                            ),
                            None,
                            Some(cur_state),
                            Some(cur_index),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "clone_delivery_repo_id_mismatch",
                            "expectedRepoId": delivery.expected_repo_id,
                            "operationId": delivery.operation_id,
                            "cloneGeneration": delivery.clone_generation,
                            "sessionGeneration": delivery.session_generation,
                            "physicalIdentityDrifted": true,
                        }))
                        .sanitize(),
                    )
                }
            };

            if let Some(drift_err) = live_match_err {
                let closed = self.rollback_inner(true);
                return Err(FocusOrOpenFailure::boxed(drift_err, closed));
            }
        } else if let Err(err) = verify_live_canonical_identity_async(
            self.canonical.clone(),
            self.repo_id.clone(),
            None,
            Some(self.handle.current_versions()),
        )
        .await
        {
            let closed = self.rollback_inner(false);
            return Err(FocusOrOpenFailure::boxed(err, closed));
        }

        if let Some(hook) = after_verify_hook {
            hook().await;
        }

        // RES-R1-P1-03：异步校验完成后，在统一锁序 `window_bindings -> registry` 下重新确认预约 ID、注册句柄、会话代次与交付归属，再提交窗口绑定
        let commit_attempt = {
            let mut state = lock_mutex(&self.manager.window_bindings);
            let reg = lock_mutex(&self.manager.registry);

            let reservation_valid = state
                .opening_by_repo
                .get(&self.repo_id)
                .is_some_and(|rec| rec.reservation_id == self.reservation_id);
            let registered_handle = reg.get(&self.repo_id).and_then(|slot| slot.get());
            let session_valid = !self.handle.is_closed()
                && registered_handle.is_some_and(|registered| {
                    Arc::ptr_eq(registered, &self.handle)
                        && registered.is_session_active()
                        && registered.session_generation() == self.handle.session_generation()
                });
            let delivery_valid = match self.claimed_clone_delivery.as_ref() {
                None => true,
                Some(delivery) => {
                    self.handle.session_generation() == delivery.session_generation
                        && state.pending_clone_deliveries.iter().any(|entry| {
                            entry.operation_id == delivery.operation_id
                                && entry.clone_generation == delivery.clone_generation
                                && entry.expected_repo_id == delivery.expected_repo_id
                                && entry.session_generation == delivery.session_generation
                                && entry.claimed_by_reservation_id == Some(self.reservation_id)
                        })
                }
            };

            if !reservation_valid || !session_valid || !delivery_valid {
                drop(reg);
                if state
                    .opening_by_repo
                    .get(&self.repo_id)
                    .is_some_and(|rec| rec.reservation_id == self.reservation_id)
                {
                    state.opening_by_repo.remove(&self.repo_id);
                }
                if state
                    .reserved_windows
                    .get(&self.window_label)
                    .is_some_and(|owner| owner == &self.repo_id)
                {
                    state.reserved_windows.remove(&self.window_label);
                }
                if let Some(ref delivery) = self.claimed_clone_delivery {
                    if !session_valid {
                        state.pending_clone_deliveries.retain(|entry| {
                            !(entry.operation_id == delivery.operation_id
                                && entry.clone_generation == delivery.clone_generation
                                && entry.expected_repo_id == delivery.expected_repo_id
                                && entry.session_generation == delivery.session_generation)
                        });
                    } else {
                        for entry in &mut state.pending_clone_deliveries {
                            if entry.claimed_by_reservation_id == Some(self.reservation_id) {
                                entry.claimed_by_reservation_id = None;
                            }
                        }
                    }
                }
                self.settled = true;
                let notify = state.signal_state_change_locked();
                Err((notify, reservation_valid, session_valid, delivery_valid))
            } else {
                drop(reg);
                state.opening_by_repo.remove(&self.repo_id);
                if state
                    .reserved_windows
                    .get(&self.window_label)
                    .is_some_and(|owner| owner == &self.repo_id)
                {
                    state.reserved_windows.remove(&self.window_label);
                }

                let (outcome, label) = if let Some(existing_label) =
                    state.window_label_for_repo_locked(&self.repo_id)
                {
                    (WindowFocusOutcome::FocusedExisting, existing_label)
                } else {
                    let effective_label = if state.window_to_repo.contains_key(&self.window_label) {
                        state.allocate_window_label(None)
                    } else {
                        self.window_label.clone()
                    };
                    let _ = state.bind_locked(&effective_label, &self.repo_id);
                    (WindowFocusOutcome::OpenedNew, effective_label)
                };
                // 仅在窗口绑定最终提交成功时消费被本次保留位认领的 Clone 待交付记录（I-R2-P1-04）
                if let Some(ref delivery) = self.claimed_clone_delivery {
                    state.pending_clone_deliveries.retain(|entry| {
                        !(entry.operation_id == delivery.operation_id
                            && entry.clone_generation == delivery.clone_generation
                            && entry.expected_repo_id == delivery.expected_repo_id
                            && entry.session_generation == delivery.session_generation)
                    });
                }
                self.settled = true;
                let notify = state.signal_state_change_locked();
                Ok((outcome, label, notify))
            }
        };

        let (final_outcome, final_window_label, notify) = match commit_attempt {
            Ok(tuple) => tuple,
            Err((notify, reservation_valid, session_valid, delivery_valid)) => {
                notify.notify_waiters();
                let (state_ver, index_ver) = self.handle.current_versions();
                return Err(FocusOrOpenFailure::boxed(
                    AppError::stale_state(
                        format!(
                            "Window commit qualification revoked after async verification for repo '{}' window '{}' (reservation_valid={}, session_valid={}, delivery_valid={})",
                            self.repo_id,
                            self.window_label,
                            reservation_valid,
                            session_valid,
                            delivery_valid
                        ),
                        None,
                        Some(state_ver),
                        Some(index_ver),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "window_commit_qualification_revoked",
                        "repoId": self.repo_id,
                        "windowLabel": self.window_label,
                        "reservationValid": reservation_valid,
                        "sessionValid": session_valid,
                        "deliveryValid": delivery_valid,
                    }))
                    .sanitize(),
                    None,
                ));
            }
        };
        notify.notify_waiters();

        // 仅在调用方要求立即记录（且窗口绑定已提交成功）时持久化最近打开记录（遵循 P0-05 绝不覆写损坏书签）
        if record_recent {
            let _ = self.manager.record_recent_repo_async(&self.handle).await;
        }

        Ok(WindowFocusResponse {
            outcome: final_outcome,
            window_label: final_window_label,
            repo_id: self.handle.repo_id().to_string(),
            canonical_worktree_path: self.canonical_worktree_path.clone(),
            canonical_git_dir_path: self.canonical_git_dir_path.clone(),
            snapshot: Some(self.snapshot.clone()),
        })
    }

    /// 在 watcher 启动与真实 Webview 建窗全部成功后一次性提交窗口绑定并记录最近打开仓库（向后兼容入口，失败时自动等待已摘除会话 watcher 停机）
    pub async fn commit(self) -> Result<WindowFocusResponse, AppError> {
        match self.commit_with_cleanup().await {
            Ok(resp) => Ok(resp),
            Err(failure) => {
                let FocusOrOpenFailure {
                    error,
                    closed_session,
                } = *failure;
                if let Some(closed) = closed_session {
                    closed.wait_for_watcher_stop().await;
                }
                Err(error)
            }
        }
    }

    /// 同步回滚开窗保留位：若为瞬态建窗/watcher 失败则恢复待交付预期记录以支持后续重试，绝不写最近记录（I-R2-P1-04）
    pub fn rollback(mut self) -> Option<ClosedRepoSession> {
        self.rollback_inner(false)
    }

    /// 异步回滚开窗保留位并在锁外等待本次对应代次 watcher 彻底退出，绝不写最近记录
    pub async fn rollback_and_wait(mut self) -> Option<ClosedRepoSession> {
        let closed = self.rollback_inner(false);
        if let Some(ref session) = closed {
            session.wait_for_watcher_stop().await;
        }
        closed
    }

    fn rollback_inner(&mut self, consume_and_close_delivery: bool) -> Option<ClosedRepoSession> {
        if self.settled {
            return None;
        }
        self.settled = true;

        let watcher_mgr = self.manager.effective_watcher_registry();
        let target_gen = self.handle.session_generation();
        let (plan, notify) = {
            let mut state = lock_mutex(&self.manager.window_bindings);
            if state
                .opening_by_repo
                .get(&self.repo_id)
                .is_some_and(|rec| rec.reservation_id == self.reservation_id)
            {
                state.opening_by_repo.remove(&self.repo_id);
            }
            if state
                .reserved_windows
                .get(&self.window_label)
                .is_some_and(|owner| owner == &self.repo_id)
            {
                state.reserved_windows.remove(&self.window_label);
            }

            if let Some(ref delivery) = self.claimed_clone_delivery {
                if consume_and_close_delivery {
                    state.pending_clone_deliveries.retain(|entry| {
                        !(entry.operation_id == delivery.operation_id
                            && entry.clone_generation == delivery.clone_generation
                            && entry.expected_repo_id == delivery.expected_repo_id
                            && entry.session_generation == delivery.session_generation)
                    });
                } else {
                    for entry in &mut state.pending_clone_deliveries {
                        if entry.claimed_by_reservation_id == Some(self.reservation_id) {
                            entry.claimed_by_reservation_id = None;
                        }
                    }
                }
            }

            let unreferenced = !state.repo_to_windows.contains_key(&self.repo_id)
                && !state.opening_by_repo.contains_key(&self.repo_id);
            let plan = if unreferenced && (self.opened_fresh_handle || consume_and_close_delivery) {
                let detach_gen = if consume_and_close_delivery {
                    self.claimed_clone_delivery
                        .as_ref()
                        .map_or(target_gen, |d| d.session_generation)
                } else {
                    target_gen
                };
                self.manager.detach_repo_session_while_bindings_locked(
                    &mut state,
                    &self.repo_id,
                    Some(detach_gen),
                    &watcher_mgr,
                )
            } else if unreferenced {
                watcher_mgr
                    .take_watcher_for_session(&self.repo_id, target_gen)
                    .map(|watcher| DetachRepoPlan {
                        repo_id: self.repo_id.clone(),
                        session_generation: target_gen,
                        session_token: None,
                        handle: None,
                        watcher: Some(watcher),
                    })
            } else {
                None
            };
            (plan, state.signal_state_change_locked())
        };
        notify.notify_waiters();

        plan.map(RepoManager::finalize_detached_repo_session)
    }
}

impl Drop for PendingWindowOpen {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.rollback_inner(false);
        }
    }
}

/// Clone 交付后登记的完整物理仓库身份、操作代次与精确会话代次预期（用于开窗全流程阻断跨路径与同路径目录掉包，I-R2-P1-04 / I-R2-P1-05）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneDeliveryExpectation {
    pub raw_target_path: PathBuf,
    pub canonical_worktree_root: PathBuf,
    pub canonical_git_dir: PathBuf,
    pub canonical_common_dir: PathBuf,
    pub expected_repo_id: String,
    pub session_generation: u64,
    pub operation_id: String,
    pub clone_generation: u64,
    pub worktree_identity: crate::platform::FileIdentity,
    pub git_dir_identity: crate::platform::FileIdentity,
    pub common_dir_identity: crate::platform::FileIdentity,
}

/// Clone 交付后待首次开窗接管提交核验的预期上下文（严格绑定操作代次、物理节点身份、精确会话代次与在途保留位，I-R2-P1-04 / I-R2-P1-05）
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpectedCloneDelivery {
    raw_target_path: PathBuf,
    canonical_worktree_root: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
    expected_repo_id: String,
    session_generation: u64,
    operation_id: String,
    clone_generation: u64,
    worktree_identity: crate::platform::FileIdentity,
    git_dir_identity: crate::platform::FileIdentity,
    common_dir_identity: crate::platform::FileIdentity,
    /// 当前正承接该交付预期的开窗保留位 ID（提交前保留记录，回滚时清零恢复）
    claimed_by_reservation_id: Option<u64>,
}

impl ExpectedCloneDelivery {
    fn matches_input_paths(
        &self,
        raw_input: &Path,
        abs_input: Option<&Path>,
        canonical_wt: Option<&Path>,
    ) -> bool {
        self.raw_target_path == raw_input
            || self.canonical_worktree_root == raw_input
            || abs_input
                .is_some_and(|p| self.raw_target_path == p || self.canonical_worktree_root == p)
            || canonical_wt
                .is_some_and(|p| self.raw_target_path == p || self.canonical_worktree_root == p)
    }
}

/// 两阶段开窗前置失败结果（若命中 Clone 交付漂移，随错误一并返回精确代次的已摘除会话供上层完成完整回收）
#[derive(Debug)]
pub struct FocusOrOpenFailure {
    pub error: AppError,
    pub closed_session: Option<ClosedRepoSession>,
}

impl FocusOrOpenFailure {
    fn boxed(error: AppError, closed_session: Option<ClosedRepoSession>) -> Box<Self> {
        Box::new(Self {
            error,
            closed_session,
        })
    }
}

/// 全局仓库注册与并发调度管理器（按规范 `canonical_git_dir` 原子收敛同一物理仓库句柄、窗口映射、书签存储与持久写队列）
#[derive(Debug)]
pub struct RepoManager {
    env_state: EnvFixState,
    /// 可选受控 Git 子进程环境变量覆盖（生产默认为空；由本管理器打开的全部句柄共享，P1-10）
    git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
    /// 隔离数据目录实例自带的默认 Git 环境隔离根目录（仅 `with_env_and_data_dir` 构造时创建，生产 `new`/`shared` 为 `None`，RES-R1-P1-04）
    _default_isolated_git_env_dir: Option<Arc<crate::platform::ExclusiveTempDir>>,
    registry: StdMutex<HashMap<String, Arc<OnceCell<Arc<RepoHandle>>>>>,
    /// 独立于 `close_repo()` 生命周期的持久协调表：保存每仓唯一写队列、活动写计数、单调版本水位与存活句柄弱引用
    coordinators: StdMutex<HashMap<String, Arc<RepoCoordinatorEntry>>>,
    version_listeners: Arc<VersionListenerHub>,
    /// 显式配置的书签持久化目录（`None` 表示未显式配置；独立测试与 Tauri 生产入口通过构造或 `set_data_dir` 注入）
    data_dir: StdMutex<Option<PathBuf>>,
    /// 未显式配置时按需缓存的默认数据目录（与 `data_dir` 分离，确保 `has_configured_data_dir()` 语义精确）
    fallback_data_dir: StdMutex<Option<PathBuf>>,
    /// 可选绑定的专属 `WatcherManager`（独立 `AppState` 注入自身实例以彻底隔离，未绑定时按精确代次回退 `shared()`）
    watcher_registry: StdMutex<Option<Arc<crate::watcher::WatcherManager>>>,
    /// 书签文件读改写串行互斥锁（使用 `Arc` 包装以支持 `spawn_blocking` 安全持有，绝不跨 `.await` 或子进程探针持有）
    bookmark_lock: Arc<StdMutex<()>>,
    /// 最近一次书签存储读写错误记录（P0-05：损坏/未知版本保护期间向调用方保留明确诊断）
    last_bookmark_error: Arc<StdMutex<Option<AppError>>>,
    /// 书签摘要受监管只读 Git 探测单命令超时（生产默认 5 秒，测试可配置更短超时验证超时边界）
    bookmark_summary_timeout: StdMutex<Duration>,
    /// 多仓窗口绑定表、并发打开保留位表与 Clone 待交付核验表（单一锁，严守 `window_bindings -> registry` 锁序）
    window_bindings: StdMutex<WindowBindingState>,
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

    /// 为隔离应用数据目录实例建立独立于 `data_dir` 之外的默认 Git 隔离环境，阻断首次扫描前的宿主 `HOME`/`~/.gitconfig` 继承（RES-R1-P1-04）
    fn build_default_isolated_git_env() -> (
        Option<Arc<crate::platform::ExclusiveTempDir>>,
        Vec<(OsString, OsString)>,
    ) {
        let Ok(iso_dir) = crate::platform::ExclusiveTempDir::new("turret-state-git-iso") else {
            return (None, Vec::new());
        };
        let home_dir = iso_dir.path().join("home");
        let xdg_dir = iso_dir.path().join("xdg");
        let global_cfg = iso_dir.path().join("global.gitconfig");
        let system_cfg = iso_dir.path().join("system.gitconfig");
        let _ = fs::create_dir_all(&home_dir);
        let _ = fs::create_dir_all(&xdg_dir);
        let _ = fs::write(&global_cfg, b"");
        let _ = fs::write(&system_cfg, b"");
        let envs = vec![
            (OsString::from("HOME"), home_dir.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                system_cfg.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
            (OsString::from("GCM_INTERACTIVE"), OsString::from("never")),
        ];
        (Some(Arc::new(iso_dir)), envs)
    }

    /// 使用指定 `EnvFixState` 构造独立的仓库管理器实例（未显式配置书签数据目录，`record_recent_repo` 不写入宿主目录）
    pub fn new(env_state: EnvFixState) -> Self {
        Self {
            env_state,
            git_env_overrides: Arc::new(StdMutex::new(Vec::new())),
            _default_isolated_git_env_dir: None,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
            data_dir: StdMutex::new(None),
            fallback_data_dir: StdMutex::new(None),
            watcher_registry: StdMutex::new(None),
            bookmark_lock: Arc::new(StdMutex::new(())),
            last_bookmark_error: Arc::new(StdMutex::new(None)),
            bookmark_summary_timeout: StdMutex::new(BOOKMARK_SUMMARY_GIT_TIMEOUT),
            window_bindings: StdMutex::new(WindowBindingState::default()),
        }
    }

    /// 使用指定应用数据目录与独立 `EnvFixState` 构造隔离的仓库管理器实例（供集成测试与单元测试隔离 `bookmarks.json`）
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(EnvFixState::new(), data_dir)
    }

    /// 使用指定应用数据目录构造 `Arc<RepoManager>` 隔离实例
    pub fn with_data_dir_shared(data_dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self::with_data_dir(data_dir))
    }

    /// 使用指定 `EnvFixState` 与独占应用数据目录构造隔离的仓库管理器实例（P0-06 & RES-R1-P1-04：默认预注入隔离 Git 环境变量）
    pub fn with_env_and_data_dir(env_state: EnvFixState, data_dir: impl Into<PathBuf>) -> Self {
        let (iso_dir, default_envs) = Self::build_default_isolated_git_env();
        Self {
            env_state,
            git_env_overrides: Arc::new(StdMutex::new(default_envs)),
            _default_isolated_git_env_dir: iso_dir,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
            data_dir: StdMutex::new(Some(data_dir.into())),
            fallback_data_dir: StdMutex::new(None),
            watcher_registry: StdMutex::new(None),
            bookmark_lock: Arc::new(StdMutex::new(())),
            last_bookmark_error: Arc::new(StdMutex::new(None)),
            bookmark_summary_timeout: StdMutex::new(BOOKMARK_SUMMARY_GIT_TIMEOUT),
            window_bindings: StdMutex::new(WindowBindingState::default()),
        }
    }

    /// 使用指定 `EnvFixState` 与独占应用数据目录构造 `Arc<RepoManager>` 隔离实例
    pub fn with_env_and_data_dir_shared(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self::with_env_and_data_dir(env_state, data_dir))
    }

    /// 使用指定 `EnvFixState`、独占应用数据目录与专属 `WatcherManager` 构造完全隔离的仓库管理器实例
    pub fn with_env_data_dir_and_watcher(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
        watcher_registry: Arc<crate::watcher::WatcherManager>,
    ) -> Self {
        let manager = Self::with_env_and_data_dir(env_state, data_dir);
        manager.set_watcher_registry(watcher_registry);
        manager
    }

    /// 使用指定 `EnvFixState`、独占应用数据目录与专属 `WatcherManager` 构造完全隔离的 `Arc<RepoManager>` 实例
    pub fn with_env_data_dir_and_watcher_shared(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
        watcher_registry: Arc<crate::watcher::WatcherManager>,
    ) -> Arc<Self> {
        Arc::new(Self::with_env_data_dir_and_watcher(
            env_state,
            data_dir,
            watcher_registry,
        ))
    }

    /// 兼容别名：使用指定 `EnvFixState` 与自定义书签数据目录构造独立的仓库管理器实例
    pub fn new_with_data_dir(env_state: EnvFixState, data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(env_state, data_dir)
    }

    /// 获取当前管理器持有的 `EnvFixState` 引用（供受控读写与克隆子进程复用统一环境解析状态）
    pub fn env_state(&self) -> &EnvFixState {
        &self.env_state
    }

    /// 构造 `Arc<RepoManager>` 实例
    pub fn new_shared(env_state: EnvFixState) -> Arc<Self> {
        Arc::new(Self::new(env_state))
    }

    /// 动态更新当前管理器显式配置的书签持久化应用数据目录
    pub fn set_data_dir(&self, data_dir: impl Into<PathBuf>) {
        let mut guard = lock_mutex(&self.data_dir);
        *guard = Some(data_dir.into());
    }

    /// 配置当前管理器及所属句柄的受控 Git 子进程环境变量覆盖（生产默认为空；供隔离测试注入 HOME / GIT_CONFIG_GLOBAL 等，P1-10）
    pub fn set_git_env_overrides(&self, envs: Vec<(OsString, OsString)>) {
        let mut guard = lock_mutex(&self.git_env_overrides);
        *guard = envs;
    }

    /// 读取当前管理器生效的受控 Git 子进程环境变量覆盖副本（P1-10）
    pub fn git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        lock_mutex(&self.git_env_overrides).clone()
    }

    /// 绑定当前管理器关联的专属 `WatcherManager`（关仓摘除 watcher 时严格只操作该注册表，绝不触碰 `shared()`）
    pub fn set_watcher_registry(&self, watcher_registry: Arc<crate::watcher::WatcherManager>) {
        let mut guard = lock_mutex(&self.watcher_registry);
        *guard = Some(watcher_registry);
    }

    /// 查询当前管理器是否已显式配置书签持久化目录
    pub fn has_configured_data_dir(&self) -> bool {
        lock_mutex(&self.data_dir).is_some()
    }

    /// 获取当前管理器显式配置的书签持久化目录（未显式配置时返回 `None`）
    pub fn configured_data_dir(&self) -> Option<PathBuf> {
        lock_mutex(&self.data_dir).clone()
    }

    /// 获取最近一次书签存储读写错误记录（P0-05：用于观测损坏/未知版本文件保护诊断）
    pub fn last_bookmark_store_error(&self) -> Option<AppError> {
        lock_mutex(&self.last_bookmark_error).clone()
    }

    #[cfg(test)]
    fn set_bookmark_summary_timeout(&self, timeout: Duration) {
        let mut guard = lock_mutex(&self.bookmark_summary_timeout);
        *guard = timeout;
    }

    fn bookmark_summary_timeout(&self) -> Duration {
        *lock_mutex(&self.bookmark_summary_timeout)
    }

    fn effective_watcher_registry(&self) -> Arc<crate::watcher::WatcherManager> {
        lock_mutex(&self.watcher_registry)
            .clone()
            .unwrap_or_else(|| Arc::clone(crate::watcher::WatcherManager::shared()))
    }

    /// 获取当前生效的书签持久化应用数据目录（优先返回显式配置目录，未配置时按需解析并缓存默认数据目录）
    pub fn data_dir(&self) -> PathBuf {
        if let Some(configured) = lock_mutex(&self.data_dir).clone() {
            return configured;
        }
        let mut fallback = lock_mutex(&self.fallback_data_dir);
        if let Some(ref existing) = *fallback {
            return existing.clone();
        }
        let resolved = default_bookmark_data_dir();
        *fallback = Some(resolved.clone());
        resolved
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
    /// 同一物理仓库的工作区根目录、子目录、相对路径、`.git` 别名或符号链接并发打开时原子收敛到同一 `Arc<RepoHandle>`；
    /// 关闭后重开时若旧句柄正持有活动写任务则复用同一写队列并推进新会话代次，无写任务时签发全新句柄与新会话代次并保持版本单调递增。
    pub async fn open_repo_handle(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        self.open_repo_handle_internal(path, cancel, None).await
    }

    /// 使用首次解析并冻结的规范仓库身份打开共享句柄（P1-02）：
    /// 打开前后均强制复核实时 worktree、gitdir、common_dir 与 `repo_id` 精确一致，拒绝任何打开期身份漂移。
    pub async fn open_repo_handle_with_expected_identity(
        &self,
        expected: CanonicalRepoPaths,
        cancel: Option<&CancellationToken>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "Repository open cancelled before identity verification",
                None,
                None,
            ));
        }
        let expected_repo_id = derive_repo_id(&expected.git_dir);
        verify_live_canonical_identity_async(expected.clone(), expected_repo_id, None, None)
            .await?;
        self.open_repo_handle_for_canonical(expected, cancel, None)
            .await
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

        self.open_repo_handle_for_canonical(canonical, cancel, post_scan_hook)
            .await
    }

    async fn open_repo_handle_for_canonical(
        &self,
        canonical: CanonicalRepoPaths,
        cancel: Option<&CancellationToken>,
        mut post_scan_hook: Option<PostScanHook>,
    ) -> Result<(Arc<RepoHandle>, RepoSnapshot), AppError> {
        let repo_id = derive_repo_id(&canonical.git_dir);
        let coordinator = self.get_or_create_coordinator(&repo_id);

        for _attempt in 0..4usize {
            let cell = {
                let mut map = lock_mutex(&self.registry);
                let slot = map
                    .entry(repo_id.clone())
                    .or_insert_with(|| Arc::new(OnceCell::new()));
                Arc::clone(slot)
            };

            // 已初始化且未关闭的仓库直接复用共享句柄（校验身份未漂移，非写期间执行实时只读刷新以感知外部写入）
            if let Some(existing) = cell.get() {
                if existing.is_closed() {
                    continue;
                }
                let handle = Arc::clone(existing);
                handle.verify_matches_canonical(&canonical, None)?;
                let snapshot = if handle.is_write_active() {
                    handle.verify_live_worktree_identity_async(None).await?;
                    handle.latest_snapshot()
                } else {
                    handle.refresh_snapshot(cancel).await?
                };
                if handle.is_closed() {
                    continue;
                }
                return Ok((handle, snapshot));
            }

            let env_state = self.env_state.clone();
            let git_env_overrides = Arc::clone(&self.git_env_overrides);
            let version_listeners = Arc::clone(&self.version_listeners);
            let init_repo_id = repo_id.clone();
            let init_canonical = canonical.clone();
            let init_coordinator = Arc::clone(&coordinator);
            let reused_live = Arc::new(AtomicBool::new(false));
            let reused_flag = Arc::clone(&reused_live);
            let hook_for_init = post_scan_hook.take();

            let init_result = cell
                .get_or_try_init(|| async move {
                    if let Some(live) = init_coordinator.upgrade_live_handle() {
                        if live.matches_canonical(&init_canonical)
                            && (live.is_session_active() || init_coordinator.has_active_writes())
                        {
                            if live.is_closed() {
                                let _ = live.reopen_session();
                            }
                            reused_flag.store(true, Ordering::SeqCst);
                            return Ok::<Arc<RepoHandle>, AppError>(live);
                        }
                    }

                    let (hint_state, hint_index) = init_coordinator.next_open_version_hints();
                    let expected_identity = init_canonical.to_frozen_identity();
                    let initial_extra_envs = lock_mutex(&git_env_overrides).clone();
                    let scan = scan_repo_snapshot_with_expected_identity_and_envs(
                        &init_repo_id,
                        &init_canonical.worktree_root,
                        Some(&expected_identity),
                        hint_state,
                        hint_index,
                        &env_state,
                        &initial_extra_envs,
                        cancel,
                    )
                    .await?;
                    verify_initial_scan_identity(&init_canonical, &init_repo_id, &scan)?;

                    if let Some(hook) = hook_for_init {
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
                        git_env_overrides,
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
                    if handle.is_closed() {
                        continue;
                    }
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
                    if handle.is_closed() {
                        continue;
                    }
                    return Ok((handle, snapshot));
                }
                Err(err) => {
                    self.cleanup_uninitialized_slot(&repo_id, &cell);
                    return Err(err);
                }
            }
        }

        Err(AppError::stale_state(
            format!(
                "Repository '{}' was closed concurrently during open; retry open",
                canonical.worktree_root.display()
            ),
            None,
            None,
            None,
        ))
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

    /// 根据 `repo_id` 查找已注册且未关闭的共享仓库句柄
    pub fn get_handle(&self, repo_id: &str) -> Result<Arc<RepoHandle>, AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::invalid_input("Repository id must not be empty"));
        }
        let cell = {
            let map = lock_mutex(&self.registry);
            map.get(trimmed).cloned()
        };
        cell.and_then(|slot| slot.get().cloned())
            .filter(|handle| handle.is_session_active())
            .ok_or_else(|| {
                AppError::invalid_input(format!("Repository is not registered or open: {trimmed}"))
            })
    }

    /// 查询指定 `(repo_id, session_generation)` 是否为当前管理器中仍处于打开且未关闭的活动会话（P1-07）
    pub fn is_session_active(&self, repo_id: &str, session_generation: u64) -> bool {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() || session_generation == 0 {
            return false;
        }
        self.get_handle(trimmed).is_ok_and(|handle| {
            handle.is_session_active() && handle.session_generation() == session_generation
        })
    }

    /// 获取指定已打开仓库的实时只读快照；当仓库处于 `needs_recovery` 状态时自动执行受串行写队列保护的恢复重扫并解除阻塞标记（RES-R1-P1-01）
    pub async fn get_snapshot(
        &self,
        repo_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = self.get_handle(repo_id)?;
        if handle.needs_recovery() {
            handle.recover_snapshot(cancel).await
        } else {
            handle.refresh_snapshot(cancel).await
        }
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
            .filter_map(|(id, slot)| {
                slot.get()
                    .filter(|h| h.is_session_active())
                    .map(|_| id.clone())
            })
            .collect();
        ids.sort();
        ids
    }

    /// 在已持有 `window_bindings` 锁的临界区内原子摘除句柄、先标记会话失效、同步清理同代次待交付预期并按精确 `session_generation` 摘除对应 watcher：
    /// 锁序严格为 `window_bindings -> registry -> watcher_mgr.watchers`，绝不在任何锁内执行 `stop()` 或清理回调（I-R2-P1-01）。
    fn detach_repo_session_while_bindings_locked(
        &self,
        bindings: &mut WindowBindingState,
        repo_id: &str,
        expected_generation: Option<u64>,
        watcher_mgr: &crate::watcher::WatcherManager,
    ) -> Option<DetachRepoPlan> {
        let mut map = lock_mutex(&self.registry);
        if let Some(expected_gen) = expected_generation {
            let matches = map
                .get(repo_id)
                .and_then(|slot| slot.get())
                .is_some_and(|handle| handle.session_generation() == expected_gen);
            if !matches {
                return None;
            }
        }
        let removed_slot = map.remove(repo_id)?;
        let handle = removed_slot.get().cloned();
        let (session_generation, session_token) = match handle.as_ref() {
            Some(h) => {
                let token = h.mark_session_closed();
                (token.session_generation(), Some(token))
            }
            None => (0, None),
        };
        // 原 Clone 交付会话一旦被摘除/关闭，同步在已持有的 `window_bindings` 锁内清理归属该 `(repo_id, session_generation)` 的待交付预期记录，
        // 绝不再次获取外层锁导致锁序反转，也绝不残留干扰后续普通路径打开或重开后的新代次会话（I-R2-P1-01 / I-R2-P1-04）
        bindings.pending_clone_deliveries.retain(|entry| {
            !(entry.expected_repo_id == repo_id
                && (session_generation == 0 || entry.session_generation == session_generation))
        });
        bindings.commit_seq_tx.send_modify(|seq| {
            *seq = seq.saturating_add(1);
        });
        let watcher = if session_generation > 0 {
            watcher_mgr.take_watcher_for_session(repo_id, session_generation)
        } else {
            None
        };
        Some(DetachRepoPlan {
            repo_id: repo_id.to_string(),
            session_generation,
            session_token,
            handle,
            watcher,
        })
    }

    /// 在已持有 `window_bindings` 锁的前提下，按 `window_bindings -> registry` 统一锁序淘汰已失效（原会话已关闭、已被新代次取代、或已绑定窗口）的待交付预期记录（I-R2-P1-01 / I-R2-P1-04）
    fn prune_stale_clone_deliveries_locked(&self, bindings: &mut WindowBindingState) {
        if bindings.pending_clone_deliveries.is_empty() {
            return;
        }
        let reg = lock_mutex(&self.registry);
        bindings.pending_clone_deliveries.retain(|entry| {
            let session_still_current = reg
                .get(&entry.expected_repo_id)
                .and_then(|slot| slot.get())
                .is_some_and(|h| {
                    h.is_session_active() && h.session_generation() == entry.session_generation
                });
            let unbound = !bindings
                .repo_to_windows
                .contains_key(&entry.expected_repo_id);
            let claim_alive = entry.claimed_by_reservation_id.is_none_or(|res_id| {
                bindings
                    .opening_by_repo
                    .get(&entry.expected_repo_id)
                    .is_some_and(|rec| rec.reservation_id == res_id)
            });
            session_still_current && unbound && claim_alive
        });
    }

    /// 锁外完成关仓收尾：同步协调器水位、清理该仓图片预览租约、非阻塞触发已摘除的具体 watcher 停止并返回 `ClosedRepoSession`
    fn finalize_detached_repo_session(plan: DetachRepoPlan) -> ClosedRepoSession {
        if let Some(ref handle) = plan.handle {
            handle.sync_watermarks_to_coordinator();
        }
        let _ = crate::git::reader::release_image_previews_for_repo(&plan.repo_id);
        if let Some(ref watcher) = plan.watcher {
            watcher.stop();
        }
        ClosedRepoSession {
            repo_id: plan.repo_id,
            session_generation: plan.session_generation,
            session_token: plan.session_token,
            handle: plan.handle,
            watcher: plan.watcher,
        }
    }

    /// 一次性原子关闭指定仓库并返回 `ClosedRepoSession`（P1-05 / P1-07）：
    /// 在单一临界区内解绑该仓全部窗口、先原子标记会话失效、摘除句柄并按精确 `session_generation` 摘除对应 watcher 实例；
    /// 锁外同步水位、清理图片预览并触发具体 watcher 停止，调用方可在锁外 `wait_for_watcher_stop().await`，绝不误伤重开后的新 watcher。
    pub fn close_repo_session(&self, repo_id: &str) -> Option<ClosedRepoSession> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            bindings.unbind_all_for_repo_locked(trimmed);
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                trimmed,
                None,
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }

    /// 从打开注册表中移除指定仓库句柄（返回是否实际移除了条目）：
    /// 内部委托 `close_repo_session` 完成会话失效、窗口解绑、按精确代次摘除 watcher 与图片预览清理；
    /// 持久协调表中的同仓写队列 `write_mutex` 与单调版本水位绝不丢弃。
    pub fn close_repo(&self, repo_id: &str) -> bool {
        self.close_repo_session(repo_id).is_some()
    }

    /// 将窗口标签绑定到指定仓库 `repo_id`；若该窗口此前绑定了另一旧仓且旧仓不再被任何窗口或并发保留位引用，
    /// 在同一临界区内原子摘除旧仓句柄、使旧会话失效并按精确代次摘除旧仓 watcher，返回 `Some(ClosedRepoSession)`（P1-03 / P1-05）。
    pub fn bind_window_repo_and_release_previous(
        &self,
        window_label: &str,
        repo_id: &str,
    ) -> Option<ClosedRepoSession> {
        let label = window_label.trim();
        let repo = repo_id.trim();
        if label.is_empty() || repo.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            let unreferenced_prev = bindings.bind_locked(label, repo)?;
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                &unreferenced_prev,
                None,
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }

    /// 将窗口标签绑定到指定仓库 `repo_id`（若原旧仓失去最后引用将同步原子释放旧仓句柄与旧代次 watcher）
    pub fn bind_window_repo(&self, window_label: &str, repo_id: &str) {
        let _ = self.bind_window_repo_and_release_previous(window_label, repo_id);
    }

    /// 解除指定窗口标签的仓库绑定，返回原绑定的 `repo_id`（不关闭对应仓库）
    pub fn unbind_window(&self, window_label: &str) -> Option<String> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        let mut bindings = lock_mutex(&self.window_bindings);
        bindings.unbind_locked(label).map(|(repo_id, _)| repo_id)
    }

    /// 查询当前绑定到指定 `repo_id` 的窗口标签（多窗绑定时按绑定顺序返回首个窗口）
    pub fn window_label_for_repo(&self, repo_id: &str) -> Option<String> {
        let repo = repo_id.trim();
        if repo.is_empty() {
            return None;
        }
        let bindings = lock_mutex(&self.window_bindings);
        bindings.window_label_for_repo_locked(repo)
    }

    /// 按窗口标签同步查询当前已提交绑定的仓库 `repo_id`（P1-04）
    pub fn repo_id_for_window(&self, window_label: &str) -> Option<String> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        let bindings = lock_mutex(&self.window_bindings);
        bindings.repo_id_for_window_locked(label)
    }

    /// 按窗口标签异步查询绑定的仓库 `repo_id`（P1-04）：
    /// 若该窗口正处于两阶段开窗 `ReservedNew` 提交瞬时窗口内，无轮询等待其提交或回滚落定后再返回最终权威结果。
    pub async fn wait_repo_id_for_window(&self, window_label: &str) -> Option<String> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        loop {
            let (notify, committed, is_reserved) = {
                let state = lock_mutex(&self.window_bindings);
                let committed = state.repo_id_for_window_locked(label);
                let is_reserved = state.reserved_windows.contains_key(label);
                (Arc::clone(&state.commit_notify), committed, is_reserved)
            };
            if committed.is_some() || !is_reserved {
                return committed;
            }
            let notified = notify.notified();
            let mut pinned = std::pin::pin!(notified);
            pinned.as_mut().enable();
            {
                let state = lock_mutex(&self.window_bindings);
                let committed = state.repo_id_for_window_locked(label);
                let is_reserved = state.reserved_windows.contains_key(label);
                if committed.is_some() || !is_reserved {
                    return committed;
                }
            }
            pinned.await;
        }
    }

    /// 按窗口标签直接查询已绑定且仍活跃的共享仓库句柄（P1-04）
    pub fn handle_for_window(&self, window_label: &str) -> Option<Arc<RepoHandle>> {
        let repo_id = self.repo_id_for_window(window_label)?;
        self.get_handle(&repo_id).ok()
    }

    /// 按统一锁序 `window_bindings -> registry` 核对指定窗口是否仍绑定到处于活跃状态且代次匹配的仓库会话（供原生显示/聚焦前有效性守卫，RES-R1-P1-03）
    pub fn is_window_bound_to_active_session(
        &self,
        window_label: &str,
        repo_id: &str,
        expected_generation: u64,
    ) -> bool {
        let label = window_label.trim();
        let repo = repo_id.trim();
        if label.is_empty() || repo.is_empty() || expected_generation == 0 {
            return false;
        }
        let bindings = lock_mutex(&self.window_bindings);
        if !bindings
            .window_to_repo
            .get(label)
            .is_some_and(|owner| owner == repo)
        {
            return false;
        }
        let reg = lock_mutex(&self.registry);
        reg.get(repo)
            .and_then(|slot| slot.get())
            .is_some_and(|h| h.is_session_active() && h.session_generation() == expected_generation)
    }

    /// 原生窗口显示/聚焦失败或激活前会话失效时的统一回滚入口（RES-R1-P1-03）：
    /// 按 `window_bindings -> registry` 锁序解绑失败窗口，若目标仓已无其他窗口或并发保留位引用则按精确代次摘除会话与 watcher。
    pub fn rollback_window_after_native_activation_failure(
        &self,
        window_label: &str,
        repo_id: &str,
        expected_generation: u64,
    ) -> Option<ClosedRepoSession> {
        let label = window_label.trim();
        let repo = repo_id.trim();
        if label.is_empty() || repo.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let (plan, notify) = {
            let mut bindings = lock_mutex(&self.window_bindings);
            let unreferenced = if bindings
                .window_to_repo
                .get(label)
                .is_some_and(|owner| owner == repo)
            {
                bindings
                    .unbind_locked(label)
                    .is_some_and(|(_, still_ref)| !still_ref)
            } else {
                !bindings.repo_to_windows.contains_key(repo)
                    && !bindings.opening_by_repo.contains_key(repo)
            };
            let plan = if unreferenced && expected_generation > 0 {
                self.detach_repo_session_while_bindings_locked(
                    &mut bindings,
                    repo,
                    Some(expected_generation),
                    &watcher_mgr,
                )
            } else {
                None
            };
            let notify = bindings.signal_state_change_locked();
            (plan, notify)
        };
        notify.notify_waiters();
        plan.map(Self::finalize_detached_repo_session)
    }

    /// 在同一原子临界区内完成窗口解绑、最后引用判定、会话失效、句柄与对应代次 watcher 一次性摘除（P1-05）；
    /// 若原仓库仍被其他窗口或开窗保留位引用则返回 `None`，否则返回 `Some(ClosedRepoSession)` 供调用方锁外等待停机。
    pub fn release_window_and_close_session(
        &self,
        window_label: &str,
    ) -> Option<ClosedRepoSession> {
        let label = window_label.trim();
        if label.is_empty() {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            let (repo_id, still_referenced) = bindings.unbind_locked(label)?;
            if still_referenced {
                return None;
            }
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                &repo_id,
                None,
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }

    /// 释放指定窗口绑定；仅当其原绑定的 `repo_id` 不再被任何其他窗口引用时原子关闭该仓库并返回 `Some(repo_id)`
    pub fn release_window_and_close_if_unreferenced(&self, window_label: &str) -> Option<String> {
        self.release_window_and_close_session(window_label)
            .map(|session| session.repo_id)
    }

    /// 记录 Clone 刚刚成功交付的仓库物理目录身份、操作代次、规范路径与精确会话代次，供随后首次开窗全流程核验（I-R2-P1-01 / I-R2-P1-04 / I-R2-P1-05）：
    /// - 严格按 `(operation_id, clone_generation, expected_repo_id, session_generation)` 归属，绝不因新克隆复用既有 `operation_id` 而误删另一仓库或另一代次的活跃预期。
    pub fn record_clone_delivery_expectation(&self, expectation: CloneDeliveryExpectation) {
        let mut bindings = lock_mutex(&self.window_bindings);
        self.prune_stale_clone_deliveries_locked(&mut bindings);
        bindings.pending_clone_deliveries.retain(|existing| {
            let same_clone_op_instance = existing.operation_id == expectation.operation_id
                && existing.clone_generation == expectation.clone_generation
                && existing.expected_repo_id == expectation.expected_repo_id;
            let same_repo_session = existing.expected_repo_id == expectation.expected_repo_id
                && existing.session_generation == expectation.session_generation;
            !same_clone_op_instance && !same_repo_session
        });
        bindings
            .pending_clone_deliveries
            .push(ExpectedCloneDelivery {
                raw_target_path: expectation.raw_target_path,
                canonical_worktree_root: expectation.canonical_worktree_root,
                canonical_git_dir: expectation.canonical_git_dir,
                canonical_common_dir: expectation.canonical_common_dir,
                expected_repo_id: expectation.expected_repo_id,
                session_generation: expectation.session_generation,
                operation_id: expectation.operation_id,
                clone_generation: expectation.clone_generation,
                worktree_identity: expectation.worktree_identity,
                git_dir_identity: expectation.git_dir_identity,
                common_dir_identity: expectation.common_dir_identity,
                claimed_by_reservation_id: None,
            });
    }

    /// 严格按精确 `(repo_id, expected_generation)` 摘除未被任何窗口或并发开窗保留位引用的孤立 Clone 交付会话，
    /// 返回完整 `ClosedRepoSession` 交由上层完成在途任务取消与 watcher 停机等待（I-R2-P1-04：供 Clone 登记漂移路径与开窗漂移路径共用）
    pub(crate) fn close_unreferenced_repo_session_for_generation(
        &self,
        repo_id: &str,
        expected_generation: u64,
    ) -> Option<ClosedRepoSession> {
        if expected_generation == 0 {
            return None;
        }
        let watcher_mgr = self.effective_watcher_registry();
        let plan = {
            let mut bindings = lock_mutex(&self.window_bindings);
            if bindings.repo_to_windows.contains_key(repo_id)
                || bindings.opening_by_repo.contains_key(repo_id)
            {
                return None;
            }
            self.detach_repo_session_while_bindings_locked(
                &mut bindings,
                repo_id,
                Some(expected_generation),
                &watcher_mgr,
            )
        }?;
        Some(Self::finalize_detached_repo_session(plan))
    }

    /// 两阶段聚焦或开窗入口（含失败时的精确代次已摘除会话返回值，供 `lib.rs` 执行完整在途资源与 watcher 停机回收）：
    /// - 保留 `requestId` 的纯净请求标识语义，并在单一 `window_bindings -> registry` 锁序临界区内完成交付预期核验、漂移判定与窗口保留位认领（I-R2-P1-01 / P1-04 / P1-05）；
    /// - 匹配通过时仅将交付预期标记为被本次保留位认领而不提前删除，直至 `commit_with_cleanup()` 最终物理身份复核通过才移除；
    /// - 若建窗或 watcher 启动瞬态失败回滚，恢复待交付预期记录供后续重试继续校验。
    pub async fn begin_focus_or_open_repo_with_cleanup(
        self: &Arc<Self>,
        request: WindowFocusRequest,
    ) -> Result<WindowFocusPreparation, Box<FocusOrOpenFailure>> {
        let raw_path = validate_non_empty_path_field(&request.path, "path")
            .map_err(|error| FocusOrOpenFailure::boxed(error, None))?;
        let req_id = validate_non_empty_field(&request.request_id, "requestId")
            .map_err(|error| FocusOrOpenFailure::boxed(error, None))?;
        if request
            .preferred_window_label
            .as_deref()
            .is_some_and(|preferred| preferred.chars().any(char::is_control))
        {
            return Err(FocusOrOpenFailure::boxed(
                AppError::invalid_input("preferredWindowLabel must not contain control characters"),
                None,
            ));
        }

        let input_path = PathBuf::from(&raw_path);
        // RES-R1-P1-02：已认领的 Clone 交付预期持续保护原路径与预期仓库；并发请求等待在途交付完成或失败，超时即拒绝绝不绕过
        const CLAIMED_CLONE_DELIVERY_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
        let wait_deadline = Instant::now() + CLAIMED_CLONE_DELIVERY_WAIT_TIMEOUT;

        loop {
            let input_path_for_resolve = input_path.clone();
            let resolved_probe = tokio::task::spawn_blocking(move || {
                let abs_input = if input_path_for_resolve.is_absolute() {
                    Some(input_path_for_resolve.clone())
                } else {
                    std::env::current_dir()
                        .ok()
                        .map(|cwd| cwd.join(&input_path_for_resolve))
                };
                let canonical_res = resolve_canonical_repo_paths(&input_path_for_resolve);
                (abs_input, canonical_res)
            })
            .await
            .map_err(|err| {
                FocusOrOpenFailure::boxed(
                    AppError::internal_error(format!(
                        "Failed joining canonical repository path resolution task: {err}"
                    )),
                    None,
                )
            })?;

            let (abs_input, canonical_outcome) = resolved_probe;
            let canonical = match canonical_outcome {
                Ok(canonical) => canonical,
                Err(resolve_err) => {
                    // RES-R1-P1-02：无论交付预期是否已被其他保留位认领，路径失效时均拒绝放行；仅在未被认领时消费条目并摘除原会话
                    let watcher_mgr = self.effective_watcher_registry();
                    let drift_cleanup = {
                        let mut bindings = lock_mutex(&self.window_bindings);
                        self.prune_stale_clone_deliveries_locked(&mut bindings);
                        let matched_idx =
                            bindings.pending_clone_deliveries.iter().position(|entry| {
                                entry.matches_input_paths(&input_path, abs_input.as_deref(), None)
                            });
                        if let Some(idx) = matched_idx {
                            let unclaimed_and_idle = bindings.pending_clone_deliveries[idx]
                                .claimed_by_reservation_id
                                .is_none()
                                && !bindings.opening_by_repo.contains_key(
                                    &bindings.pending_clone_deliveries[idx].expected_repo_id,
                                );
                            if unclaimed_and_idle {
                                let delivery = bindings.pending_clone_deliveries.remove(idx);
                                let plan = self.detach_repo_session_while_bindings_locked(
                                    &mut bindings,
                                    &delivery.expected_repo_id,
                                    Some(delivery.session_generation),
                                    &watcher_mgr,
                                );
                                let notify = bindings.signal_state_change_locked();
                                Some((delivery, plan, Some(notify)))
                            } else {
                                let delivery = bindings.pending_clone_deliveries[idx].clone();
                                Some((delivery, None, None))
                            }
                        } else {
                            None
                        }
                    };
                    if let Some((delivery, plan, notify)) = drift_cleanup {
                        if let Some(n) = notify {
                            n.notify_waiters();
                        }
                        let closed_session = plan.map(Self::finalize_detached_repo_session);
                        return Err(FocusOrOpenFailure::boxed(
                            AppError::stale_state(
                                format!(
                                    "Clone delivery target path became invalid before window open for repo '{}': {}",
                                    delivery.expected_repo_id, resolve_err.message
                                ),
                                Some(req_id),
                                None,
                                None,
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "clone_delivery_repo_id_mismatch",
                                "expectedRepoId": delivery.expected_repo_id,
                                "operationId": delivery.operation_id,
                                "cloneGeneration": delivery.clone_generation,
                                "sessionGeneration": delivery.session_generation,
                                "physicalIdentityDrifted": true,
                            }))
                            .sanitize(),
                            closed_session,
                        ));
                    }
                    return Err(FocusOrOpenFailure::boxed(resolve_err, None));
                }
            };

            let repo_id = derive_repo_id(&canonical.git_dir);
            let canonical_worktree_path = canonical_path_to_string(&canonical.worktree_root);
            let canonical_git_dir_path = canonical_path_to_string(&canonical.git_dir);

            enum FocusSlotDecision {
                CloneDeliveryDrifted {
                    delivery: ExpectedCloneDelivery,
                    physical_match: bool,
                    plan: Option<DetachRepoPlan>,
                    notify: Option<Arc<Notify>>,
                },
                WaitClaimedCloneDelivery {
                    delivery: ExpectedCloneDelivery,
                    state_rx: watch::Receiver<u64>,
                },
                ExistingWindow(String),
                ConcurrentReservation(OpenReservation),
                ReservedNew {
                    window_label: String,
                    reservation_id: u64,
                    claimed_clone_delivery: Option<ExpectedCloneDelivery>,
                },
            }

            let watcher_mgr = self.effective_watcher_registry();
            let decision = {
                let mut state = lock_mutex(&self.window_bindings);
                self.prune_stale_clone_deliveries_locked(&mut state);

                // RES-R1-P1-02 / I-R2-P1-01 / P1-04 / P1-05：匹配任何活跃待交付预期（包括已被并发开窗认领者），杜绝并发绕过替换仓打开
                let matched_delivery_idx =
                    state.pending_clone_deliveries.iter().position(|entry| {
                        entry.matches_input_paths(
                            &input_path,
                            abs_input.as_deref(),
                            Some(&canonical.worktree_root),
                        )
                    });

                if let Some(idx) = matched_delivery_idx {
                    let paths_match = {
                        let delivery = &state.pending_clone_deliveries[idx];
                        delivery.expected_repo_id == repo_id
                            && delivery.canonical_worktree_root == canonical.worktree_root
                            && delivery.canonical_git_dir == canonical.git_dir
                            && delivery.canonical_common_dir == canonical.common_dir
                    };
                    let physical_match = {
                        let delivery = &state.pending_clone_deliveries[idx];
                        canonical.worktree_identity == delivery.worktree_identity
                            && canonical.git_dir_identity == delivery.git_dir_identity
                            && canonical.common_dir_identity == delivery.common_dir_identity
                    };
                    let unclaimed_and_idle = state.pending_clone_deliveries[idx]
                        .claimed_by_reservation_id
                        .is_none()
                        && !state
                            .opening_by_repo
                            .contains_key(&state.pending_clone_deliveries[idx].expected_repo_id);

                    if !paths_match || !physical_match {
                        if unclaimed_and_idle {
                            let delivery = state.pending_clone_deliveries.remove(idx);
                            let plan = self.detach_repo_session_while_bindings_locked(
                                &mut state,
                                &delivery.expected_repo_id,
                                Some(delivery.session_generation),
                                &watcher_mgr,
                            );
                            let notify = state.signal_state_change_locked();
                            FocusSlotDecision::CloneDeliveryDrifted {
                                delivery,
                                physical_match,
                                plan,
                                notify: Some(notify),
                            }
                        } else {
                            // 交付已被另一在途请求认领，但目标路径已漂移：立即拒绝本请求，绝不绕过打开替代仓（保留原认领由原请求提交期一并清理）
                            let delivery = state.pending_clone_deliveries[idx].clone();
                            FocusSlotDecision::CloneDeliveryDrifted {
                                delivery,
                                physical_match,
                                plan: None,
                                notify: None,
                            }
                        }
                    } else if !unclaimed_and_idle {
                        // 目标路径与物理身份仍合法，但前序请求正认领此交付：订阅状态变更后有界等待其完成或失败
                        let delivery = state.pending_clone_deliveries[idx].clone();
                        let state_rx = state.commit_seq_tx.subscribe();
                        FocusSlotDecision::WaitClaimedCloneDelivery { delivery, state_rx }
                    } else {
                        // 校验通过且空闲：认领但不删除，保留至 `commit_with_cleanup()` 最终提交成功才移除
                        let window_label =
                            state.allocate_window_label(request.preferred_window_label.as_deref());
                        state.next_reservation_id = state.next_reservation_id.saturating_add(1);
                        let reservation_id = state.next_reservation_id;
                        state.opening_by_repo.insert(
                            repo_id.clone(),
                            OpenReservation {
                                reservation_id,
                                repo_id: repo_id.clone(),
                                window_label: window_label.clone(),
                                canonical_worktree_path: canonical_worktree_path.clone(),
                                canonical_git_dir_path: canonical_git_dir_path.clone(),
                            },
                        );
                        state
                            .reserved_windows
                            .insert(window_label.clone(), repo_id.clone());
                        state.pending_clone_deliveries[idx].claimed_by_reservation_id =
                            Some(reservation_id);
                        let claimed = state.pending_clone_deliveries[idx].clone();
                        FocusSlotDecision::ReservedNew {
                            window_label,
                            reservation_id,
                            claimed_clone_delivery: Some(claimed),
                        }
                    }
                } else if let Some(existing_label) = state.window_label_for_repo_locked(&repo_id) {
                    FocusSlotDecision::ExistingWindow(existing_label)
                } else if let Some(existing_res) = state.opening_by_repo.get(&repo_id).cloned() {
                    FocusSlotDecision::ConcurrentReservation(existing_res)
                } else {
                    let window_label =
                        state.allocate_window_label(request.preferred_window_label.as_deref());
                    state.next_reservation_id = state.next_reservation_id.saturating_add(1);
                    let reservation_id = state.next_reservation_id;
                    state.opening_by_repo.insert(
                        repo_id.clone(),
                        OpenReservation {
                            reservation_id,
                            repo_id: repo_id.clone(),
                            window_label: window_label.clone(),
                            canonical_worktree_path: canonical_worktree_path.clone(),
                            canonical_git_dir_path: canonical_git_dir_path.clone(),
                        },
                    );
                    state
                        .reserved_windows
                        .insert(window_label.clone(), repo_id.clone());
                    FocusSlotDecision::ReservedNew {
                        window_label,
                        reservation_id,
                        claimed_clone_delivery: None,
                    }
                }
            };

            match decision {
                FocusSlotDecision::WaitClaimedCloneDelivery {
                    delivery,
                    mut state_rx,
                } => {
                    let remaining = wait_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(FocusOrOpenFailure::boxed(
                            AppError::stale_state(
                                format!(
                                    "Timed out waiting for in-flight clone delivery open for repo '{}' (op '{}')",
                                    delivery.expected_repo_id, delivery.operation_id
                                ),
                                Some(req_id),
                                None,
                                None,
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "clone_delivery_in_flight_timeout",
                                "expectedRepoId": delivery.expected_repo_id,
                                "operationId": delivery.operation_id,
                                "cloneGeneration": delivery.clone_generation,
                                "sessionGeneration": delivery.session_generation,
                            }))
                            .sanitize(),
                            None,
                        ));
                    }
                    match tokio::time::timeout(remaining, state_rx.changed()).await {
                        Ok(Ok(())) => continue,
                        Ok(Err(_)) | Err(_) => {
                            return Err(FocusOrOpenFailure::boxed(
                                AppError::stale_state(
                                    format!(
                                        "Timed out waiting for in-flight clone delivery open for repo '{}' (op '{}')",
                                        delivery.expected_repo_id, delivery.operation_id
                                    ),
                                    Some(req_id),
                                    None,
                                    None,
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "clone_delivery_in_flight_timeout",
                                    "expectedRepoId": delivery.expected_repo_id,
                                    "operationId": delivery.operation_id,
                                    "cloneGeneration": delivery.clone_generation,
                                    "sessionGeneration": delivery.session_generation,
                                }))
                                .sanitize(),
                                None,
                            ));
                        }
                    }
                }
                FocusSlotDecision::CloneDeliveryDrifted {
                    delivery,
                    physical_match,
                    plan,
                    notify,
                } => {
                    if let Some(n) = notify {
                        n.notify_waiters();
                    }
                    let closed_session = plan.map(Self::finalize_detached_repo_session);
                    return Err(FocusOrOpenFailure::boxed(
                        AppError::stale_state(
                            format!(
                                "Clone delivery repository identity drifted before window open: expected repo '{}' (op '{}'), actual repo '{}' (physical_match={})",
                                delivery.expected_repo_id,
                                delivery.operation_id,
                                repo_id,
                                physical_match
                            ),
                            Some(req_id),
                            None,
                            None,
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "clone_delivery_repo_id_mismatch",
                            "expectedRepoId": delivery.expected_repo_id,
                            "actualRepoId": repo_id,
                            "operationId": delivery.operation_id,
                            "cloneGeneration": delivery.clone_generation,
                            "sessionGeneration": delivery.session_generation,
                            "physicalIdentityDrifted": !physical_match,
                        }))
                        .sanitize(),
                        closed_session,
                    ));
                }
                FocusSlotDecision::ConcurrentReservation(res) => {
                    return Ok(WindowFocusPreparation::ReservedConcurrent {
                        response: WindowFocusResponse {
                            outcome: WindowFocusOutcome::ReservedConcurrent,
                            window_label: res.window_label,
                            repo_id: res.repo_id,
                            canonical_worktree_path: res.canonical_worktree_path,
                            canonical_git_dir_path: res.canonical_git_dir_path,
                            snapshot: None,
                        },
                    });
                }
                FocusSlotDecision::ExistingWindow(existing_label) => {
                    let (handle, snapshot) = self
                        .open_repo_handle_with_expected_identity(canonical, None)
                        .await
                        .map_err(|error| FocusOrOpenFailure::boxed(error, None))?;
                    return Ok(WindowFocusPreparation::FocusedExisting {
                        response: WindowFocusResponse {
                            outcome: WindowFocusOutcome::FocusedExisting,
                            window_label: existing_label,
                            repo_id: handle.repo_id().to_string(),
                            canonical_worktree_path,
                            canonical_git_dir_path,
                            snapshot: Some(snapshot),
                        },
                        handle,
                    });
                }
                FocusSlotDecision::ReservedNew {
                    window_label,
                    reservation_id,
                    claimed_clone_delivery,
                } => {
                    let mut reservation_guard = OpenReservationGuard {
                        window_bindings: &self.window_bindings,
                        repo_id: repo_id.clone(),
                        window_label: window_label.clone(),
                        reservation_id,
                        disarmed: false,
                    };

                    let had_existing_handle = self.get_handle(&repo_id).is_ok();
                    let (handle, snapshot) = match self
                        .open_repo_handle_with_expected_identity(canonical.clone(), None)
                        .await
                    {
                        Ok(pair) => pair,
                        Err(error) => {
                            if let Some(delivery) = claimed_clone_delivery {
                                if error.code == AppErrorCode::StaleState {
                                    let watcher_mgr = self.effective_watcher_registry();
                                    let (plan, notify) = {
                                        let mut state = lock_mutex(&self.window_bindings);
                                        if state
                                            .opening_by_repo
                                            .get(&repo_id)
                                            .is_some_and(|rec| rec.reservation_id == reservation_id)
                                        {
                                            state.opening_by_repo.remove(&repo_id);
                                        }
                                        if state
                                            .reserved_windows
                                            .get(&window_label)
                                            .is_some_and(|owner| owner == &repo_id)
                                        {
                                            state.reserved_windows.remove(&window_label);
                                        }
                                        state.pending_clone_deliveries.retain(|entry| {
                                            !(entry.operation_id == delivery.operation_id
                                                && entry.clone_generation
                                                    == delivery.clone_generation
                                                && entry.expected_repo_id
                                                    == delivery.expected_repo_id
                                                && entry.session_generation
                                                    == delivery.session_generation)
                                        });
                                        reservation_guard.disarm();
                                        let plan = self.detach_repo_session_while_bindings_locked(
                                            &mut state,
                                            &delivery.expected_repo_id,
                                            Some(delivery.session_generation),
                                            &watcher_mgr,
                                        );
                                        let notify = state.signal_state_change_locked();
                                        (plan, notify)
                                    };
                                    notify.notify_waiters();
                                    let closed = plan.map(Self::finalize_detached_repo_session);
                                    return Err(FocusOrOpenFailure::boxed(
                                        AppError::stale_state(
                                            format!(
                                                "Clone delivery repository identity drifted during handle open for repo '{}': {}",
                                                delivery.expected_repo_id, error.message
                                            ),
                                            Some(req_id),
                                            error.latest_state_version,
                                            error.latest_index_version,
                                        )
                                        .with_sanitized_details(serde_json::json!({
                                            "reason": "clone_delivery_repo_id_mismatch",
                                            "expectedRepoId": delivery.expected_repo_id,
                                            "actualRepoId": repo_id,
                                            "operationId": delivery.operation_id,
                                            "cloneGeneration": delivery.clone_generation,
                                            "sessionGeneration": delivery.session_generation,
                                            "physicalIdentityDrifted": true,
                                        }))
                                        .sanitize(),
                                        closed,
                                    ));
                                }
                            }
                            return Err(FocusOrOpenFailure::boxed(error, None));
                        }
                    };

                    let pending = PendingWindowOpen {
                        manager: Arc::clone(self),
                        reservation_id,
                        repo_id,
                        window_label,
                        canonical,
                        canonical_worktree_path,
                        canonical_git_dir_path,
                        handle,
                        snapshot,
                        opened_fresh_handle: !had_existing_handle,
                        claimed_clone_delivery,
                        settled: false,
                    };
                    reservation_guard.disarm();
                    return Ok(WindowFocusPreparation::ReservedNew(pending));
                }
            }
        }
    }

    /// 两阶段聚焦或开窗入口（向后兼容签名，失败时自动等待已摘除会话的 watcher 停机）
    pub async fn begin_focus_or_open_repo(
        self: &Arc<Self>,
        request: WindowFocusRequest,
    ) -> Result<WindowFocusPreparation, AppError> {
        match self.begin_focus_or_open_repo_with_cleanup(request).await {
            Ok(prep) => Ok(prep),
            Err(failure) => {
                let FocusOrOpenFailure {
                    error,
                    closed_session,
                } = *failure;
                if let Some(closed) = closed_session {
                    closed.wait_for_watcher_stop().await;
                }
                Err(error)
            }
        }
    }

    /// 按仓库路径聚焦已有窗口或开启新仓库窗口（无真实 Webview 建窗步骤的同步收敛入口，兼容既有调用方）：
    /// - 保留原始路径不裁剪（P1-10），首次解析冻结规范身份并在提交前复核（P1-02）；
    /// - 同仓已绑定窗口时返回 `FocusedExisting`；并发打开中返回 `ReservedConcurrent`；
    /// - 打开失败、身份漂移或任务取消时自动回收保留位与未引用句柄，绝不留僵尸条目或脏最近记录。
    pub async fn focus_or_open_repo_async(
        &self,
        request: WindowFocusRequest,
    ) -> Result<WindowFocusResponse, AppError> {
        self.focus_or_open_repo_with_hook(request, None::<fn() -> std::future::Ready<()>>)
            .await
    }

    async fn focus_or_open_repo_with_hook<F, Fut>(
        &self,
        request: WindowFocusRequest,
        after_reserve_hook: Option<F>,
    ) -> Result<WindowFocusResponse, AppError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let raw_path = validate_non_empty_path_field(&request.path, "path")?;
        let _req_id = validate_non_empty_field(&request.request_id, "requestId")?;
        if request
            .preferred_window_label
            .as_deref()
            .is_some_and(|preferred| preferred.chars().any(char::is_control))
        {
            return Err(AppError::invalid_input(
                "preferredWindowLabel must not contain control characters",
            ));
        }

        let input_path = PathBuf::from(&raw_path);
        let canonical =
            tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&input_path))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining canonical repository path resolution task: {err}"
                    ))
                })??;

        let repo_id = derive_repo_id(&canonical.git_dir);
        let canonical_worktree_path = canonical_path_to_string(&canonical.worktree_root);
        let canonical_git_dir_path = canonical_path_to_string(&canonical.git_dir);

        enum FocusSlotDecision {
            ExistingWindow(String),
            ConcurrentReservation(OpenReservation),
            ReservedNew {
                window_label: String,
                reservation_id: u64,
            },
        }

        let decision = {
            let mut state = lock_mutex(&self.window_bindings);
            if let Some(existing_label) = state.window_label_for_repo_locked(&repo_id) {
                FocusSlotDecision::ExistingWindow(existing_label)
            } else if let Some(existing_res) = state.opening_by_repo.get(&repo_id).cloned() {
                FocusSlotDecision::ConcurrentReservation(existing_res)
            } else {
                let window_label =
                    state.allocate_window_label(request.preferred_window_label.as_deref());
                state.next_reservation_id = state.next_reservation_id.saturating_add(1);
                let reservation_id = state.next_reservation_id;
                state.opening_by_repo.insert(
                    repo_id.clone(),
                    OpenReservation {
                        reservation_id,
                        repo_id: repo_id.clone(),
                        window_label: window_label.clone(),
                        canonical_worktree_path: canonical_worktree_path.clone(),
                        canonical_git_dir_path: canonical_git_dir_path.clone(),
                    },
                );
                state
                    .reserved_windows
                    .insert(window_label.clone(), repo_id.clone());
                FocusSlotDecision::ReservedNew {
                    window_label,
                    reservation_id,
                }
            }
        };

        match decision {
            FocusSlotDecision::ConcurrentReservation(res) => Ok(WindowFocusResponse {
                outcome: WindowFocusOutcome::ReservedConcurrent,
                window_label: res.window_label,
                repo_id: res.repo_id,
                canonical_worktree_path: res.canonical_worktree_path,
                canonical_git_dir_path: res.canonical_git_dir_path,
                snapshot: None,
            }),
            FocusSlotDecision::ExistingWindow(existing_label) => {
                let (handle, snapshot) = self
                    .open_repo_handle_with_expected_identity(canonical, None)
                    .await?;
                let _ = self.record_recent_repo_async(&handle).await;
                Ok(WindowFocusResponse {
                    outcome: WindowFocusOutcome::FocusedExisting,
                    window_label: existing_label,
                    repo_id: handle.repo_id().to_string(),
                    canonical_worktree_path,
                    canonical_git_dir_path,
                    snapshot: Some(snapshot),
                })
            }
            FocusSlotDecision::ReservedNew {
                window_label,
                reservation_id,
            } => {
                let mut reservation_guard = OpenReservationGuard {
                    window_bindings: &self.window_bindings,
                    repo_id: repo_id.clone(),
                    window_label: window_label.clone(),
                    reservation_id,
                    disarmed: false,
                };

                if let Some(hook) = after_reserve_hook {
                    hook().await;
                }

                let had_existing_handle = self.get_handle(&repo_id).is_ok();
                let (handle, snapshot) = self
                    .open_repo_handle_with_expected_identity(canonical.clone(), None)
                    .await?;

                // P1-02：提交绑定前再次复核冻结规范身份与实时磁盘身份完全一致，漂移则拒绝并回滚未引用句柄
                if let Err(err) = verify_live_canonical_identity_async(
                    canonical,
                    repo_id.clone(),
                    None,
                    Some(handle.current_versions()),
                )
                .await
                {
                    let watcher_mgr = self.effective_watcher_registry();
                    let target_gen = handle.session_generation();
                    let (plan, notify) = {
                        let mut state = lock_mutex(&self.window_bindings);
                        if state
                            .opening_by_repo
                            .get(&repo_id)
                            .is_some_and(|rec| rec.reservation_id == reservation_id)
                        {
                            state.opening_by_repo.remove(&repo_id);
                        }
                        if state
                            .reserved_windows
                            .get(&window_label)
                            .is_some_and(|owner| owner == &repo_id)
                        {
                            state.reserved_windows.remove(&window_label);
                        }
                        reservation_guard.disarm();
                        let unreferenced = !state.repo_to_windows.contains_key(&repo_id)
                            && !state.opening_by_repo.contains_key(&repo_id);
                        let plan = if unreferenced && !had_existing_handle {
                            self.detach_repo_session_while_bindings_locked(
                                &mut state,
                                &repo_id,
                                Some(target_gen),
                                &watcher_mgr,
                            )
                        } else {
                            None
                        };
                        (plan, Arc::clone(&state.commit_notify))
                    };
                    notify.notify_waiters();
                    if let Some(detached) = plan.map(Self::finalize_detached_repo_session) {
                        detached.wait_for_watcher_stop().await;
                    }
                    return Err(err);
                }

                let (final_outcome, final_window_label, notify) = {
                    let mut state = lock_mutex(&self.window_bindings);
                    if state
                        .opening_by_repo
                        .get(&repo_id)
                        .is_some_and(|rec| rec.reservation_id == reservation_id)
                    {
                        state.opening_by_repo.remove(&repo_id);
                    }
                    if state
                        .reserved_windows
                        .get(&window_label)
                        .is_some_and(|owner| owner == &repo_id)
                    {
                        state.reserved_windows.remove(&window_label);
                    }

                    let (outcome, label) = if let Some(existing_label) =
                        state.window_label_for_repo_locked(&repo_id)
                    {
                        (WindowFocusOutcome::FocusedExisting, existing_label)
                    } else {
                        let effective_label = if state.window_to_repo.contains_key(&window_label) {
                            state.allocate_window_label(None)
                        } else {
                            window_label.clone()
                        };
                        let _ = state.bind_locked(&effective_label, &repo_id);
                        (WindowFocusOutcome::OpenedNew, effective_label)
                    };
                    reservation_guard.disarm();
                    (outcome, label, Arc::clone(&state.commit_notify))
                };
                notify.notify_waiters();

                let _ = self.record_recent_repo_async(&handle).await;
                Ok(WindowFocusResponse {
                    outcome: final_outcome,
                    window_label: final_window_label,
                    repo_id: handle.repo_id().to_string(),
                    canonical_worktree_path,
                    canonical_git_dir_path,
                    snapshot: Some(snapshot),
                })
            }
        }
    }

    /// 同步记录指定仓库句柄到持久化最近打开列表，遇到损坏书签、未知 schema 或 I/O 错误时保留原文件并记录/返回错误（P0-05 / P0-06）：
    /// 若管理器尚未显式配置 `data_dir`（如未注入临时目录的旧测试），跳过落盘直接返回 `Ok(())`，绝不污染宿主用户应用数据目录。
    pub fn try_record_recent_repo(&self, handle: &RepoHandle) -> Result<(), AppError> {
        let Some(raw_dir) = self.configured_data_dir() else {
            return Ok(());
        };
        let open_handles = self.snapshot_open_handles();
        let entry_info = RecentRepoWriteSpec::from_handle(handle);
        record_recent_repo_on_disk(
            &raw_dir,
            &open_handles,
            &self.bookmark_lock,
            &self.last_bookmark_error,
            entry_info,
        )
    }

    /// 异步非阻塞记录指定仓库句柄到持久化最近打开列表（磁盘读写在 `spawn_blocking` 中执行，P0-05 / P0-06 / P2-07）
    pub async fn record_recent_repo_async(&self, handle: &RepoHandle) -> Result<(), AppError> {
        let Some(raw_dir) = self.configured_data_dir() else {
            return Ok(());
        };
        let open_handles = self.snapshot_open_handles();
        let bookmark_lock = Arc::clone(&self.bookmark_lock);
        let last_err = Arc::clone(&self.last_bookmark_error);
        let entry_info = RecentRepoWriteSpec::from_handle(handle);

        tokio::task::spawn_blocking(move || {
            record_recent_repo_on_disk(
                &raw_dir,
                &open_handles,
                &bookmark_lock,
                &last_err,
                entry_info,
            )
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining recent repository persistence task: {err}"
            ))
        })?
    }

    /// 记录指定仓库句柄到持久化最近打开列表（兼容入口；遇损坏书签文件绝不覆写，错误保留在 `last_bookmark_store_error()`）
    pub fn record_recent_repo(&self, handle: &RepoHandle) {
        if let Err(err) = self.try_record_recent_repo(handle) {
            eprintln!(
                "[turret:bookmarks] 跳过最近仓库落盘以保护书签文件: {}",
                err.message
            );
        }
    }

    /// 同步读取持久化书签、分组文件夹与最近打开列表，并为有效仓库填充 `BookmarkRepoSummary`（兼容同步测试调用）
    pub fn list_bookmarks(&self) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.data_dir();
        let store = load_bookmark_store_on_disk(
            &raw_dir,
            &open_handles,
            &self.bookmark_lock,
            &self.last_bookmark_error,
        )?;
        Ok(self.enrich_bookmark_store(store, &open_handles))
    }

    /// 异步非阻塞读取持久化书签、分组文件夹与最近打开列表（P2-07）：
    /// 磁盘读取在 `spawn_blocking` 中执行，书签仓库摘要经受监管子进程、超时保护与有界并发计算，绝不阻塞 Tokio 工作线程。
    pub async fn list_bookmarks_async(&self) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.data_dir();
        let bookmark_lock = Arc::clone(&self.bookmark_lock);
        let last_err = Arc::clone(&self.last_bookmark_error);
        let handles_for_load = open_handles.clone();

        let store = tokio::task::spawn_blocking(move || {
            load_bookmark_store_on_disk(&raw_dir, &handles_for_load, &bookmark_lock, &last_err)
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining bookmark store read task: {err}"))
        })??;

        Ok(self.enrich_bookmark_store_async(store, &open_handles).await)
    }

    /// 同步变更持久化书签、分组文件夹或排序（真实 Git 身份校验、保留原始路径、损坏文件保护、原子落盘）并返回最新快照
    pub fn mutate_bookmarks(
        &self,
        request: BookmarkMutationRequest,
    ) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.data_dir();
        let timeout = self.bookmark_summary_timeout();

        // 若为新增书签，在持书签文件锁之前保留原始路径并执行真实 Git 仓库身份校验（P1-09 / P1-10）
        let prepared_add = match &request {
            BookmarkMutationRequest::AddBookmark {
                name,
                worktree_path,
                ..
            } => {
                let valid_name = validate_non_empty_field(name, "name")?;
                let valid_path = validate_non_empty_path_field(worktree_path, "worktreePath")?;
                let canonical = resolve_canonical_repo_paths(Path::new(&valid_path))?;
                let extra_envs = self.git_env_overrides();
                verify_real_git_repo_identity_sync(
                    &self.env_state,
                    &extra_envs,
                    &canonical,
                    timeout,
                )?;
                Some((valid_name, canonical))
            }
            _ => None,
        };

        let store = mutate_bookmark_store_on_disk(
            &raw_dir,
            &open_handles,
            &self.bookmark_lock,
            &self.last_bookmark_error,
            request,
            prepared_add,
        )?;

        Ok(self.enrich_bookmark_store(store, &open_handles))
    }

    /// 异步非阻塞变更持久化书签、分组文件夹或排序并返回异步填充摘要后的最新快照（P0-05 / P1-09 / P1-10 / P2-07）
    pub async fn mutate_bookmarks_async(
        &self,
        request: BookmarkMutationRequest,
    ) -> Result<BookmarkStoreSnapshot, AppError> {
        let open_handles = self.snapshot_open_handles();
        let raw_dir = self.data_dir();
        let timeout = self.bookmark_summary_timeout();

        let prepared_add = match &request {
            BookmarkMutationRequest::AddBookmark {
                name,
                worktree_path,
                ..
            } => {
                let valid_name = validate_non_empty_field(name, "name")?;
                let valid_path = validate_non_empty_path_field(worktree_path, "worktreePath")?;
                let path_buf = PathBuf::from(&valid_path);
                let canonical =
                    tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&path_buf))
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining bookmark repository path resolution task: {err}"
                            ))
                        })??;
                let extra_envs = self.git_env_overrides();
                verify_real_git_repo_identity_async(
                    &self.env_state,
                    &extra_envs,
                    &canonical,
                    timeout,
                )
                .await?;
                Some((valid_name, canonical))
            }
            _ => None,
        };

        let bookmark_lock = Arc::clone(&self.bookmark_lock);
        let last_err = Arc::clone(&self.last_bookmark_error);
        let handles_for_mutate = open_handles.clone();
        let store = tokio::task::spawn_blocking(move || {
            mutate_bookmark_store_on_disk(
                &raw_dir,
                &handles_for_mutate,
                &bookmark_lock,
                &last_err,
                request,
                prepared_add,
            )
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining bookmark mutation task: {err}"))
        })??;

        Ok(self.enrich_bookmark_store_async(store, &open_handles).await)
    }

    fn snapshot_open_handles(&self) -> Vec<Arc<RepoHandle>> {
        let map = lock_mutex(&self.registry);
        map.values()
            .filter_map(|slot| slot.get().filter(|h| h.is_session_active()).cloned())
            .collect()
    }

    fn enrich_bookmark_store(
        &self,
        mut store: BookmarkStoreSnapshot,
        open_handles: &[Arc<RepoHandle>],
    ) -> BookmarkStoreSnapshot {
        let open_by_key: HashMap<String, Arc<RepoHandle>> = open_handles
            .iter()
            .filter(|handle| handle.is_session_active())
            .map(|handle| {
                let key = canonical_dedup_key(&canonical_path_to_string(handle.git_dir()));
                (key, Arc::clone(handle))
            })
            .collect();
        let timeout = self.bookmark_summary_timeout();
        let extra_envs = self.git_env_overrides();

        for bookmark in &mut store.bookmarks {
            bookmark.summary = compute_bookmark_summary_sync(
                &self.env_state,
                &extra_envs,
                bookmark,
                open_by_key.get(&canonical_dedup_key(&bookmark.canonical_git_dir_path)),
                timeout,
            );
        }
        store
    }

    async fn enrich_bookmark_store_async(
        &self,
        mut store: BookmarkStoreSnapshot,
        open_handles: &[Arc<RepoHandle>],
    ) -> BookmarkStoreSnapshot {
        if store.bookmarks.is_empty() {
            return store;
        }
        let open_by_key: HashMap<String, Arc<RepoHandle>> = open_handles
            .iter()
            .filter(|handle| handle.is_session_active())
            .map(|handle| {
                let key = canonical_dedup_key(&canonical_path_to_string(handle.git_dir()));
                (key, Arc::clone(handle))
            })
            .collect();
        let timeout = self.bookmark_summary_timeout();
        let extra_envs = self.git_env_overrides();
        let semaphore = Arc::new(Semaphore::new(BOOKMARK_SUMMARY_MAX_CONCURRENCY));
        let mut tasks = Vec::with_capacity(store.bookmarks.len());

        for (idx, bookmark) in store.bookmarks.iter().cloned().enumerate() {
            let sem = Arc::clone(&semaphore);
            let env_state = self.env_state.clone();
            let task_envs = extra_envs.clone();
            let open_handle = open_by_key
                .get(&canonical_dedup_key(&bookmark.canonical_git_dir_path))
                .cloned();
            tasks.push(tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return (idx, None);
                };
                let summary = compute_bookmark_summary_async(
                    env_state,
                    task_envs,
                    bookmark,
                    open_handle,
                    timeout,
                )
                .await;
                (idx, summary)
            }));
        }

        for task in tasks {
            if let Ok((idx, summary)) = task.await {
                if let Some(slot) = store.bookmarks.get_mut(idx) {
                    slot.summary = summary;
                }
            }
        }
        store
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
            // C-R1-P1-04：若主错误（如 post-checkout Hook 失败）已证实写入成功，双重错误不得将其覆写为 false
            let write_succeeded = primary
                .details
                .as_ref()
                .and_then(|d| d.get("writeSucceeded"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let mut details = serde_json::json!({
                "needsRecovery": true,
                "writeSucceeded": write_succeeded,
                "operationId": effective_op_id,
                "primaryError": primary.message,
                "primaryErrorCode": primary_code_str,
                "primaryDetails": primary.details,
                "rescanError": rescan_err.message,
                "rescanErrorCode": rescan_code_str,
                "rescanDetails": rescan_err.details,
            });
            // 保留单仓身份写后回读/重扫失败时的逐项落盘明细到顶层 details，避免被双重错误包装遮蔽
            if let (Some(dst), Some(src)) = (
                details.as_object_mut(),
                primary
                    .details
                    .as_ref()
                    .and_then(serde_json::Value::as_object),
            ) {
                if src.get("reason").and_then(serde_json::Value::as_str)
                    == Some("identity_post_write_failure")
                {
                    for key in [
                        "reason",
                        "stage",
                        "repoId",
                        "anyConfigMutated",
                        "maybeConfigMutated",
                        "writeOutcomeUncertain",
                        "allSucceeded",
                        "succeededFields",
                        "failedFields",
                        "fieldResults",
                        "snapshot",
                        "recoveryHint",
                    ] {
                        if let Some(val) = src.get(key) {
                            dst.insert(key.to_string(), val.clone());
                        }
                    }
                } else if !dst.contains_key("reason") {
                    if let Some(reason_val) = src.get("reason") {
                        dst.insert("reason".to_string(), reason_val.clone());
                    }
                }
            }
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

    let paths_match = actual.worktree_root == expected.worktree_root
        && actual.git_dir == expected.git_dir
        && actual.common_dir == expected.common_dir
        && actual.is_linked_worktree == expected.is_linked_worktree
        && derive_repo_id(&actual.git_dir) == expected_repo_id;
    let physical_match = actual.worktree_identity == expected.worktree_identity
        && actual.git_dir_identity == expected.git_dir_identity
        && actual.common_dir_identity == expected.common_dir_identity;

    if paths_match && physical_match {
        return Ok(());
    }

    Err(AppError::stale_state(
        format!(
            "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={}, physical_match={})",
            expected_repo_id,
            expected.worktree_root.display(),
            expected.git_dir.display(),
            expected.common_dir.display(),
            expected.is_linked_worktree,
            actual.worktree_root.display(),
            actual.git_dir.display(),
            actual.common_dir.display(),
            actual.is_linked_worktree,
            physical_match,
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
    let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&dir.join("config")) else {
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

/// 校验规范化的 `git_dir` 与 `common_dir` 是否具备真实 Git 元数据目录基本结构（拒绝空 `.git` 目录等伪仓库）
fn has_valid_git_dir_layout(git_dir: &Path, common_dir: &Path) -> bool {
    git_dir.join("HEAD").is_file()
        && common_dir.join("objects").is_dir()
        && (common_dir.join("refs").is_dir()
            || common_dir.join("reftable").is_dir()
            || git_dir.join("reftable").is_dir())
}

/// 验证指定文件是否为合法的 Git `.git` 指针文件（内容形如 `gitdir: <non-empty-path>`，保留尾随空格）
fn is_valid_dot_git_pointer_file(dot_git_file: &Path) -> Result<bool, AppError> {
    let raw = fs::read(dot_git_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read .git pointer file '{}': {err}",
            dot_git_file.display()
        ))
    })?;
    let stripped_bom = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    let mut line = stripped_bom;
    while let Some(&last) = line.last() {
        if last == b'\n' || last == b'\r' {
            line = &line[..line.len() - 1];
        } else {
            break;
        }
    }
    let Some(prefix) = line.get(..7) else {
        return Ok(false);
    };
    if !prefix.eq_ignore_ascii_case(b"gitdir:") {
        return Ok(false);
    }
    let mut target = &line[7..];
    while let Some(&first) = target.first() {
        if first == b' ' || first == b'\t' {
            target = &target[1..];
        } else {
            break;
        }
    }
    Ok(!target.is_empty() && !target.contains(&0))
}

/// 将任意用户输入路径（工作区根、子目录、相对路径、含 `..`、符号链接别名、普通 `.git` 目录或 linked worktree `.git` 指针文件）
/// 解析为规范的仓库路径集合（P1-09 / P2-09）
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

    let worktree_candidate = if canonical_input.is_dir() {
        find_nearest_git_worktree_root(&canonical_input).ok_or_else(|| {
            AppError::invalid_input(format!(
                "No Git repository (.git) found at or above: {}",
                canonical_input.display()
            ))
        })?
    } else if canonical_input.is_file() && canonical_input.file_name() == Some(OsStr::new(".git")) {
        // P2-09：允许明确指向 linked worktree / separate-git-dir 的 `<worktree>/.git` 指针文件别名
        if !is_valid_dot_git_pointer_file(&canonical_input)? {
            return Err(AppError::invalid_input(format!(
                "Invalid .git pointer file format: {}",
                canonical_input.display()
            )));
        }
        let parent = canonical_input.parent().ok_or_else(|| {
            AppError::invalid_input(format!(
                "Cannot resolve parent worktree directory for .git pointer file: {}",
                canonical_input.display()
            ))
        })?;
        if !parent.is_dir() {
            return Err(AppError::invalid_input(format!(
                "Parent of .git pointer file is not a directory: {}",
                parent.display()
            )));
        }
        parent.to_path_buf()
    } else {
        return Err(AppError::invalid_input(format!(
            "Repository path is not a directory: {}",
            canonical_input.display()
        )));
    };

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

    if !has_valid_git_dir_layout(&git_dir, &common_dir) {
        return Err(AppError::invalid_input(format!(
            "Invalid Git metadata directory (missing HEAD/objects/refs): {}",
            git_dir.display()
        )));
    }

    let worktree_identity = platform::symlink_file_identity(&worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect worktree identity '{}': {err}",
            worktree_root.display()
        ))
    })?;
    let git_dir_identity = platform::symlink_file_identity(&git_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect git_dir identity '{}': {err}",
            git_dir.display()
        ))
    })?;
    let common_dir_identity = platform::symlink_file_identity(&common_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect common_dir identity '{}': {err}",
            common_dir.display()
        ))
    })?;

    Ok(CanonicalRepoPaths {
        worktree_root,
        git_dir,
        common_dir,
        worktree_identity,
        git_dir_identity,
        common_dir_identity,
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

/// 探测候选应用数据目录是否安全且真实可创建可写（P1-08）：
/// 必须先完成规范化与 Git 工作树 / `.git` / 裸仓库边界校验，校验通过后才允许 `create_dir_all` 或写入探针文件，
/// 彻底杜绝目录指向仓库时先落盘再报错。
fn is_app_data_dir_writable(candidate: &Path) -> bool {
    let Ok(validated) = validate_bookmark_data_dir(candidate, &[]) else {
        return false;
    };
    if fs::create_dir_all(&validated).is_err() {
        return false;
    }
    let probe_path = validated.join(format!(
        ".turret-dir-probe-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    }
}

/// 解析应用默认书签数据目录（零平台条件编译，统一经 `crate::platform::current_platform()` 分派；
/// 若标准应用数据目录受限不可写则平滑回退至系统临时目录下的应用数据子目录）
fn default_bookmark_data_dir() -> PathBuf {
    let primary = match platform::current_platform() {
        PlatformTarget::MacOs => std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("dev.turret.app")
            }),
        PlatformTarget::Windows => std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()))
            .map(|base| PathBuf::from(base).join("dev.turret.app"))
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(|home| {
                        PathBuf::from(home)
                            .join("AppData")
                            .join("Roaming")
                            .join("dev.turret.app")
                    })
            }),
        PlatformTarget::Linux => std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("dev.turret.app"))
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|home| {
                        PathBuf::from(home)
                            .join(".local")
                            .join("share")
                            .join("dev.turret.app")
                    })
            }),
    };

    if let Some(dir) = primary.filter(|dir| is_app_data_dir_writable(dir)) {
        return dir;
    }
    std::env::temp_dir().join("dev.turret.app")
}

/// 将规范路径格式化为跨平台一致的字符串（剥离 Windows 扩展前缀并复用 `crate::platform::normalize_os_path`）
fn canonical_path_to_string(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc_rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    platform::normalize_os_path(&stripped, platform::current_platform()).git_path
}

/// 生成跨平台路径去重键（P1-10：绝不静默裁剪路径前后空格；Windows 按 ASCII 大小写折叠，POSIX 严格区分大小写）
fn canonical_dedup_key(canonical_path: &str) -> String {
    if canonical_path.trim().is_empty() {
        return String::new();
    }
    let normalized =
        platform::normalize_os_path(canonical_path, platform::current_platform()).git_path;
    if platform::current_platform() == PlatformTarget::Windows {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// 从工作区根目录提取人类可读的默认仓库展示名称
fn default_repo_display_name(worktree_root: &Path) -> String {
    worktree_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| canonical_path_to_string(worktree_root))
}

/// 获取当前 Unix 毫秒时间戳（钳制在 JS 安全整数上界内）
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
        .min(MAX_JS_SAFE_INT)
}

/// 校验必填非空且不含控制字符的普通文本字段（如名称、ID，允许裁剪首尾空白）
fn validate_non_empty_field(raw: &str, field_name: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// 校验必填非空且不含控制字符的文件系统路径字段（P1-10：非空判定使用 `trim()`，返回值完整保留原始路径前后空格）
fn validate_non_empty_path_field(raw: &str, field_name: &str) -> Result<String, AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(raw.to_string())
}

/// 校验可选文件夹 ID（非空、无控制字符且存在于当前文件夹列表中）
fn validate_optional_folder_id(
    raw: Option<String>,
    folders: &[BookmarkFolder],
) -> Result<Option<String>, AppError> {
    let Some(raw_id) = raw else {
        return Ok(None);
    };
    let id = validate_non_empty_field(&raw_id, "folderId")?;
    if !folders.iter().any(|folder| folder.id == id) {
        return Err(AppError::invalid_input(format!(
            "Bookmark folder not found: {id}"
        )));
    }
    Ok(Some(id))
}

/// 检测将 `folder_id` 的父目录设置为 `candidate_parent_id` 是否会形成自环或祖先环路
fn would_create_folder_cycle(
    folders: &[BookmarkFolder],
    folder_id: &str,
    candidate_parent_id: Option<&str>,
) -> bool {
    let Some(start_parent) = candidate_parent_id else {
        return false;
    };
    if start_parent == folder_id {
        return true;
    }
    let parent_map: HashMap<&str, Option<&str>> = folders
        .iter()
        .map(|folder| (folder.id.as_str(), folder.parent_id.as_deref()))
        .collect();
    let mut visited = HashSet::with_capacity(folders.len().saturating_add(1));
    visited.insert(folder_id);
    let mut cursor = Some(start_parent);
    while let Some(curr) = cursor {
        if !visited.insert(curr) {
            return true;
        }
        cursor = parent_map.get(curr).copied().flatten();
    }
    false
}

/// 紧凑重编文件夹与书签的 `sort_order`（从 0 起连续递增）
fn normalize_sort_orders(store: &mut BookmarkStoreSnapshot) {
    for (idx, folder) in store.folders.iter_mut().enumerate() {
        folder.sort_order = u32::try_from(idx).unwrap_or(u32::MAX);
    }
    for (idx, bookmark) in store.bookmarks.iter_mut().enumerate() {
        bookmark.sort_order = u32::try_from(idx).unwrap_or(u32::MAX);
    }
}

/// 按请求顺序稳定重排切片元素（拒绝空 ID、重复 ID 或未知 ID；未列出的剩余项保持原相对顺序附于末尾）
fn apply_reorder_ids<T, F>(
    items: &mut [T],
    ordered_ids: &[String],
    get_id: F,
    kind_label: &str,
) -> Result<(), AppError>
where
    F: Fn(&T) -> &str,
{
    let mut requested_pos: HashMap<String, usize> = HashMap::with_capacity(ordered_ids.len());
    for (idx, raw_id) in ordered_ids.iter().enumerate() {
        let id = validate_non_empty_field(raw_id, kind_label)?;
        if requested_pos.insert(id.clone(), idx).is_some() {
            return Err(AppError::invalid_input(format!(
                "Duplicate {kind_label} id in reorder request: {id}"
            )));
        }
    }
    for id in requested_pos.keys() {
        if !items.iter().any(|item| get_id(item) == id.as_str()) {
            return Err(AppError::invalid_input(format!(
                "Unknown {kind_label} id in reorder request: {id}"
            )));
        }
    }

    // 切片 `sort_by_key` 为稳定排序：未在请求中出现的项保持原相对顺序附于末尾
    items.sort_by_key(|item| {
        requested_pos
            .get(get_id(item))
            .copied()
            .unwrap_or(usize::MAX)
    });
    Ok(())
}

/// 清洗持久化书签存储快照（打断成环或悬空父文件夹、按规范路径去重书签与最近列表、清空落盘摘要；P0-05 严禁擅自改写已有 `schema_version`）
fn sanitize_bookmark_store(store: &mut BookmarkStoreSnapshot) {
    store.folders.sort_by_key(|folder| folder.sort_order);
    let mut seen_folder_ids: HashSet<String> = HashSet::with_capacity(store.folders.len());
    store.folders.retain(|folder| {
        let trimmed = folder.id.trim();
        !trimmed.is_empty() && seen_folder_ids.insert(trimmed.to_string())
    });

    let valid_folder_ids: HashSet<String> = store
        .folders
        .iter()
        .map(|folder| folder.id.clone())
        .collect();
    for folder in &mut store.folders {
        if folder
            .parent_id
            .as_deref()
            .is_some_and(|pid| pid == folder.id || !valid_folder_ids.contains(pid))
        {
            folder.parent_id = None;
        }
    }

    for idx in 0..store.folders.len() {
        let folder_id = store.folders[idx].id.clone();
        let candidate_parent = store.folders[idx].parent_id.clone();
        if would_create_folder_cycle(&store.folders, &folder_id, candidate_parent.as_deref()) {
            store.folders[idx].parent_id = None;
        }
    }

    store.bookmarks.sort_by_key(|bm| bm.sort_order);
    let mut seen_bm_ids: HashSet<String> = HashSet::with_capacity(store.bookmarks.len());
    let mut seen_bm_keys: HashSet<String> = HashSet::with_capacity(store.bookmarks.len());
    store.bookmarks.retain(|bm| {
        let id_ok = !bm.id.trim().is_empty() && seen_bm_ids.insert(bm.id.clone());
        let key = canonical_dedup_key(&bm.canonical_git_dir_path);
        let key_ok = !key.is_empty() && seen_bm_keys.insert(key);
        id_ok && key_ok
    });
    for bm in &mut store.bookmarks {
        if bm
            .folder_id
            .as_deref()
            .is_some_and(|fid| !valid_folder_ids.contains(fid))
        {
            bm.folder_id = None;
        }
        bm.summary = None;
    }

    store
        .recents
        .sort_by_key(|entry| std::cmp::Reverse(entry.last_opened_at_ms));
    let mut seen_recent_keys: HashSet<String> = HashSet::with_capacity(store.recents.len());
    store.recents.retain(|entry| {
        let key = canonical_dedup_key(&entry.canonical_git_dir_path);
        !key.is_empty() && seen_recent_keys.insert(key)
    });
    if store.recents.len() > MAX_RECENT_REPOS {
        store.recents.truncate(MAX_RECENT_REPOS);
    }

    normalize_sort_orders(store);
}

fn empty_bookmark_store() -> BookmarkStoreSnapshot {
    BookmarkStoreSnapshot {
        schema_version: BOOKMARK_STORE_SCHEMA_VERSION,
        folders: Vec::new(),
        bookmarks: Vec::new(),
        recents: Vec::new(),
    }
}

fn is_bare_git_repo_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

fn path_is_within_or_equal(candidate: &Path, base: &Path) -> bool {
    candidate == base || candidate.starts_with(base)
}

/// 校验书签持久化数据目录边界：绝不允许写入任何 Git 工作区、`.git` 管理目录或裸仓库内部（遵循 Q11 隔离约定）
fn validate_bookmark_data_dir(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
) -> Result<PathBuf, AppError> {
    if raw_dir.as_os_str().is_empty() {
        return Err(AppError::invalid_input(
            "Bookmark data directory path must not be empty",
        ));
    }
    for comp in raw_dir.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(AppError::invalid_input(format!(
                "Bookmark data directory must not contain '..' traversal segments: '{}'",
                raw_dir.display()
            )));
        }
    }

    let abs_dir = if raw_dir.is_absolute() {
        raw_dir.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|err| {
            AppError::io_error(format!(
                "Failed to resolve current working directory for bookmark data dir '{}': {err}",
                raw_dir.display()
            ))
        })?;
        cwd.join(raw_dir)
    };

    let mut existing = abs_dir.clone();
    let mut suffix: Vec<OsString> = Vec::new();
    while fs::symlink_metadata(&existing).is_err() {
        let Some(name) = existing.file_name() else {
            return Err(AppError::io_error(format!(
                "Bookmark data directory root is inaccessible: '{}'",
                abs_dir.display()
            )));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return Err(AppError::io_error(format!(
                "Bookmark data directory lacks canonicalizable ancestor: '{}'",
                abs_dir.display()
            )));
        };
        existing = parent.to_path_buf();
    }

    let mut canonical = fs::canonicalize(&existing).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize bookmark data directory '{}': {err}",
            existing.display()
        ))
    })?;
    for part in suffix.into_iter().rev() {
        canonical.push(part);
    }

    let has_dot_git_component = canonical.components().any(|comp| {
        matches!(
            comp,
            std::path::Component::Normal(seg) if seg.to_string_lossy().eq_ignore_ascii_case(".git")
        )
    });
    if has_dot_git_component {
        return Err(AppError::invalid_input(format!(
            "Refusing to read or write bookmarks inside .git directory: '{}'",
            canonical.display()
        )));
    }

    for ancestor in canonical.ancestors() {
        let dot_git = ancestor.join(".git");
        let has_git_marker = match fs::symlink_metadata(&dot_git) {
            Ok(meta) if meta.file_type().is_dir() => {
                dot_git.join("HEAD").is_file()
                    || (dot_git.join("objects").is_dir() && dot_git.join("refs").is_dir())
            }
            Ok(_) => true,
            Err(_) => false,
        };
        if has_git_marker || is_bare_git_repo_dir(ancestor) {
            return Err(AppError::invalid_input(format!(
                "Refusing to read or write bookmarks inside a Git repository: '{}'",
                canonical.display()
            )));
        }
    }

    for handle in open_handles {
        if path_is_within_or_equal(&canonical, handle.worktree_root())
            || path_is_within_or_equal(&canonical, handle.git_dir())
            || path_is_within_or_equal(&canonical, handle.common_dir())
        {
            return Err(AppError::invalid_input(format!(
                "Refusing to read or write bookmarks inside open repository '{}': '{}'",
                handle.repo_id(),
                canonical.display()
            )));
        }
    }

    Ok(canonical)
}

/// 书签临时文件独占清理守卫：仅在 `create_new` 成功后激活，替换前若失败自动清理临时文件
struct OwnedBookmarkTempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedBookmarkTempFileGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedBookmarkTempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 从磁盘读取书签存储文件（P0-05）：
/// - 仅文件不存在（`ErrorKind::NotFound`）时初始化空存储；
/// - 真实 I/O 错误、JSON 损坏、结构不合法、未知 `schema_version` 均区分返回明确错误并完整保留磁盘原文件，绝不静默返回空存储。
fn read_bookmark_store_file(store_path: &Path) -> Result<BookmarkStoreSnapshot, AppError> {
    let bytes = match fs::read(store_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(empty_bookmark_store()),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to read bookmark store '{}' (original file preserved): {err}",
                store_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "bookmark_store_io_error",
            })));
        }
    };

    let raw_value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|err| {
        AppError::serialization_error(format!(
            "Bookmark store '{}' contains corrupt or unreadable JSON (original file preserved): {err}",
            store_path.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_corrupt_json",
        }))
    })?;

    let Some(obj) = raw_value.as_object() else {
        return Err(AppError::serialization_error(format!(
            "Bookmark store '{}' root value must be a JSON object (original file preserved)",
            store_path.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_corrupt_structure",
        })));
    };

    match obj.get("schemaVersion") {
        Some(ver_val) => {
            let Some(found_ver) = ver_val.as_u64() else {
                return Err(AppError::serialization_error(format!(
                    "Bookmark store '{}' has non-integer schemaVersion (original file preserved)",
                    store_path.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "bookmark_store_invalid_schema_version",
                })));
            };
            if found_ver != u64::from(BOOKMARK_STORE_SCHEMA_VERSION) {
                return Err(AppError::invalid_input(format!(
                    "Unsupported bookmark store schema_version {found_ver} in '{}' (expected {}, original file preserved)",
                    store_path.display(),
                    BOOKMARK_STORE_SCHEMA_VERSION
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "bookmark_store_unsupported_schema_version",
                    "foundSchemaVersion": found_ver,
                    "expectedSchemaVersion": BOOKMARK_STORE_SCHEMA_VERSION,
                })));
            }
        }
        None => {
            return Err(AppError::serialization_error(format!(
                "Bookmark store '{}' is missing required schemaVersion field (original file preserved)",
                store_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "bookmark_store_missing_schema_version",
            })));
        }
    }

    let mut parsed: BookmarkStoreSnapshot = serde_json::from_value(raw_value).map_err(|err| {
        AppError::serialization_error(format!(
            "Bookmark store '{}' has incompatible structure (original file preserved): {err}",
            store_path.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_corrupt_structure",
        }))
    })?;

    if parsed.schema_version != BOOKMARK_STORE_SCHEMA_VERSION {
        return Err(AppError::invalid_input(format!(
            "Unsupported bookmark store schema_version {} in '{}' (expected {}, original file preserved)",
            parsed.schema_version,
            store_path.display(),
            BOOKMARK_STORE_SCHEMA_VERSION
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "bookmark_store_unsupported_schema_version",
            "foundSchemaVersion": parsed.schema_version,
            "expectedSchemaVersion": BOOKMARK_STORE_SCHEMA_VERSION,
        })));
    }

    sanitize_bookmark_store(&mut parsed);
    Ok(parsed)
}

/// 最近打开仓库待落盘记录信息（与 `RepoHandle` 解耦以便安全传入 `spawn_blocking`）
struct RecentRepoWriteSpec {
    worktree_path: String,
    canonical_git_dir_path: String,
    display_name: String,
    dedup_key: String,
}

impl RecentRepoWriteSpec {
    fn from_handle(handle: &RepoHandle) -> Self {
        let worktree_path = canonical_path_to_string(handle.worktree_root());
        let canonical_git_dir_path = canonical_path_to_string(handle.git_dir());
        let display_name = default_repo_display_name(handle.worktree_root());
        let dedup_key = canonical_dedup_key(&canonical_git_dir_path);
        Self {
            worktree_path,
            canonical_git_dir_path,
            display_name,
            dedup_key,
        }
    }
}

fn store_bookmark_error(slot: &StdMutex<Option<AppError>>, err: &AppError) {
    *lock_mutex(slot) = Some(err.clone());
}

fn clear_bookmark_error_slot(slot: &StdMutex<Option<AppError>>) {
    *lock_mutex(slot) = None;
}

/// 磁盘侧读取书签存储文件并同步更新最近错误槽（遇损坏/未知版本/I/O 错误保留原文件）
fn load_bookmark_store_on_disk(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
    bookmark_lock: &StdMutex<()>,
    last_error_slot: &StdMutex<Option<AppError>>,
) -> Result<BookmarkStoreSnapshot, AppError> {
    let validated_dir = validate_bookmark_data_dir(raw_dir, open_handles)?;
    let store_path = validated_dir.join(BOOKMARK_STORE_FILE_NAME);
    let _lock = lock_mutex(bookmark_lock);
    match read_bookmark_store_file(&store_path) {
        Ok(store) => {
            clear_bookmark_error_slot(last_error_slot);
            Ok(store)
        }
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            Err(err)
        }
    }
}

/// 磁盘侧更新最近打开记录（遇损坏/未知版本/I/O 错误直接拒绝并返回错误，绝不覆写磁盘原文件）
fn record_recent_repo_on_disk(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
    bookmark_lock: &StdMutex<()>,
    last_error_slot: &StdMutex<Option<AppError>>,
    spec: RecentRepoWriteSpec,
) -> Result<(), AppError> {
    let validated_dir = validate_bookmark_data_dir(raw_dir, open_handles)?;
    let store_path = validated_dir.join(BOOKMARK_STORE_FILE_NAME);
    let _lock = lock_mutex(bookmark_lock);
    let mut store = match read_bookmark_store_file(&store_path) {
        Ok(store) => store,
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            return Err(err);
        }
    };

    let max_existing = store
        .recents
        .iter()
        .map(|r| r.last_opened_at_ms)
        .max()
        .unwrap_or(0);
    let last_opened_at_ms = now_unix_ms()
        .max(max_existing.saturating_add(1))
        .min(MAX_JS_SAFE_INT);

    store
        .recents
        .retain(|entry| canonical_dedup_key(&entry.canonical_git_dir_path) != spec.dedup_key);
    store.recents.insert(
        0,
        RecentRepoEntry {
            worktree_path: spec.worktree_path,
            canonical_git_dir_path: spec.canonical_git_dir_path,
            display_name: spec.display_name,
            last_opened_at_ms,
        },
    );
    store
        .recents
        .sort_by_key(|entry| std::cmp::Reverse(entry.last_opened_at_ms));
    if store.recents.len() > MAX_RECENT_REPOS {
        store.recents.truncate(MAX_RECENT_REPOS);
    }

    match write_bookmark_store_file(&store_path, &store) {
        Ok(()) => {
            clear_bookmark_error_slot(last_error_slot);
            Ok(())
        }
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            Err(err)
        }
    }
}

/// 将单次书签变更请求应用到已读取的 `BookmarkStoreSnapshot`（由同步与异步变更路径共用）
fn apply_bookmark_mutation_to_store(
    store: &mut BookmarkStoreSnapshot,
    request: BookmarkMutationRequest,
    prepared_add: Option<(String, CanonicalRepoPaths)>,
) -> Result<(), AppError> {
    match request {
        BookmarkMutationRequest::AddBookmark { folder_id, .. } => {
            let (valid_name, canonical) = prepared_add.expect("prepared AddBookmark data");
            let target_folder_id = validate_optional_folder_id(folder_id, &store.folders)?;
            let canonical_worktree = canonical_path_to_string(&canonical.worktree_root);
            let canonical_git_dir = canonical_path_to_string(&canonical.git_dir);
            let dedup_key = canonical_dedup_key(&canonical_git_dir);

            if let Some(existing) = store
                .bookmarks
                .iter_mut()
                .find(|bm| canonical_dedup_key(&bm.canonical_git_dir_path) == dedup_key)
            {
                existing.name = valid_name;
                existing.worktree_path = canonical_worktree;
                existing.canonical_git_dir_path = canonical_git_dir;
                existing.folder_id = target_folder_id;
            } else {
                let next_order = u32::try_from(store.bookmarks.len()).unwrap_or(u32::MAX);
                store.bookmarks.push(BookmarkEntry {
                    id: format!("bm-{}", uuid::Uuid::new_v4().simple()),
                    name: valid_name,
                    worktree_path: canonical_worktree,
                    canonical_git_dir_path: canonical_git_dir,
                    folder_id: target_folder_id,
                    sort_order: next_order,
                    added_at_ms: now_unix_ms(),
                    summary: None,
                });
            }
        }
        BookmarkMutationRequest::UpdateBookmark {
            bookmark_id,
            name,
            folder_id,
        } => {
            let id = validate_non_empty_field(&bookmark_id, "bookmarkId")?;
            let valid_name = validate_non_empty_field(&name, "name")?;
            let target_folder_id = validate_optional_folder_id(folder_id, &store.folders)?;
            let Some(existing) = store.bookmarks.iter_mut().find(|bm| bm.id == id) else {
                return Err(AppError::invalid_input(format!("Bookmark not found: {id}")));
            };
            existing.name = valid_name;
            existing.folder_id = target_folder_id;
        }
        BookmarkMutationRequest::RemoveBookmark { bookmark_id } => {
            let id = validate_non_empty_field(&bookmark_id, "bookmarkId")?;
            store.bookmarks.retain(|bm| bm.id != id);
            normalize_sort_orders(store);
        }
        BookmarkMutationRequest::CreateFolder { name, parent_id } => {
            let valid_name = validate_non_empty_field(&name, "name")?;
            let target_parent_id = validate_optional_folder_id(parent_id, &store.folders)?;
            let new_id = format!("folder-{}", uuid::Uuid::new_v4().simple());
            if would_create_folder_cycle(&store.folders, &new_id, target_parent_id.as_deref()) {
                return Err(AppError::invalid_input(
                    "Creating folder would form a circular parent relationship",
                ));
            }
            let next_order = u32::try_from(store.folders.len()).unwrap_or(u32::MAX);
            store.folders.push(BookmarkFolder {
                id: new_id,
                name: valid_name,
                parent_id: target_parent_id,
                sort_order: next_order,
            });
        }
        BookmarkMutationRequest::RenameFolder { folder_id, name } => {
            let id = validate_non_empty_field(&folder_id, "folderId")?;
            let valid_name = validate_non_empty_field(&name, "name")?;
            let Some(folder) = store.folders.iter_mut().find(|f| f.id == id) else {
                return Err(AppError::invalid_input(format!(
                    "Bookmark folder not found: {id}"
                )));
            };
            folder.name = valid_name;
        }
        BookmarkMutationRequest::RemoveFolder { folder_id } => {
            let id = validate_non_empty_field(&folder_id, "folderId")?;
            if let Some(pos) = store.folders.iter().position(|f| f.id == id) {
                let removed = store.folders.remove(pos);
                let promoted_parent = removed.parent_id;
                for folder in &mut store.folders {
                    if folder.parent_id.as_deref() == Some(id.as_str()) {
                        folder.parent_id = promoted_parent.clone();
                    }
                }
                for bookmark in &mut store.bookmarks {
                    if bookmark.folder_id.as_deref() == Some(id.as_str()) {
                        bookmark.folder_id = promoted_parent.clone();
                    }
                }
                normalize_sort_orders(store);
            }
        }
        BookmarkMutationRequest::Reorder {
            folder_ids,
            bookmark_ids,
        } => {
            if !folder_ids.is_empty() {
                apply_reorder_ids(
                    &mut store.folders,
                    &folder_ids,
                    |f: &BookmarkFolder| f.id.as_str(),
                    "folder",
                )?;
            }
            if !bookmark_ids.is_empty() {
                apply_reorder_ids(
                    &mut store.bookmarks,
                    &bookmark_ids,
                    |b: &BookmarkEntry| b.id.as_str(),
                    "bookmark",
                )?;
            }
            normalize_sort_orders(store);
        }
    }
    Ok(())
}

/// 磁盘侧执行书签变更并原子落盘（遇损坏/未知版本/I/O 错误直接返回并保留原文件）
fn mutate_bookmark_store_on_disk(
    raw_dir: &Path,
    open_handles: &[Arc<RepoHandle>],
    bookmark_lock: &StdMutex<()>,
    last_error_slot: &StdMutex<Option<AppError>>,
    request: BookmarkMutationRequest,
    prepared_add: Option<(String, CanonicalRepoPaths)>,
) -> Result<BookmarkStoreSnapshot, AppError> {
    let validated_dir = validate_bookmark_data_dir(raw_dir, open_handles)?;
    let store_path = validated_dir.join(BOOKMARK_STORE_FILE_NAME);
    let _lock = lock_mutex(bookmark_lock);
    let mut store = match read_bookmark_store_file(&store_path) {
        Ok(store) => store,
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            return Err(err);
        }
    };
    apply_bookmark_mutation_to_store(&mut store, request, prepared_add)?;
    sanitize_bookmark_store(&mut store);
    match write_bookmark_store_file(&store_path, &store) {
        Ok(()) => {
            clear_bookmark_error_slot(last_error_slot);
            Ok(store)
        }
        Err(err) => {
            store_bookmark_error(last_error_slot, &err);
            Err(err)
        }
    }
}

/// 采用同目录独占临时文件 + `sync_all` + 平台原生原子替换写入 `bookmarks.json`
fn write_bookmark_store_file(
    store_path: &Path,
    store: &BookmarkStoreSnapshot,
) -> Result<(), AppError> {
    let parent = store_path
        .parent()
        .ok_or_else(|| AppError::io_error("Bookmark store path has no parent directory"))?;
    fs::create_dir_all(parent).map_err(|err| {
        AppError::io_error(format!(
            "Failed to create bookmark data directory '{}': {err}",
            parent.display()
        ))
    })?;

    let bytes = serde_json::to_vec_pretty(store).map_err(|err| {
        AppError::serialization_error(format!("Failed to serialize bookmark store JSON: {err}"))
    })?;

    let seq = NEXT_BOOKMARK_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let tmp_path = parent.join(format!(".bookmarks.{pid}.{seq}.{nonce}.tmp"));

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| {
            AppError::io_error(format!(
                "Failed to create temporary bookmark store file '{}': {err}",
                tmp_path.display()
            ))
        })?;
    let mut guard = OwnedBookmarkTempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    file.write_all(&bytes).map_err(|err| {
        AppError::io_error(format!(
            "Failed to write temporary bookmark store file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    file.flush().map_err(|err| {
        AppError::io_error(format!(
            "Failed to flush temporary bookmark store file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        AppError::io_error(format!(
            "Failed to sync temporary bookmark store file '{}': {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    platform::atomic_replace_file(&tmp_path, store_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to atomically replace bookmark store '{}': {err}",
            store_path.display()
        ))
    })?;
    guard.disarm();
    Ok(())
}

/// 读取 `FETCH_HEAD` 最后修改时间戳（毫秒）；linked worktree 同时检查 `git_dir` 与 `common_dir` 取较新值
fn read_last_fetch_timestamp_ms(git_dir: &Path, common_dir: &Path) -> Option<u64> {
    let read_ts = |dir: &Path| -> Option<u64> {
        let modified = fs::metadata(dir.join("FETCH_HEAD")).ok()?.modified().ok()?;
        let millis = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
        u64::try_from(millis)
            .ok()
            .map(|val| val.min(MAX_JS_SAFE_INT))
    };

    let local_ts = read_ts(git_dir);
    let common_ts = if common_dir != git_dir {
        read_ts(common_dir)
    } else {
        None
    };

    match (local_ts, common_ts) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn is_summary_protected_env_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_DIR"
            | "GIT_WORK_TREE"
            | "GIT_COMMON_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_OBJECT_DIRECTORY"
            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | "GIT_OPTIONAL_LOCKS"
            | "GIT_TERMINAL_PROMPT"
            | "GCM_INTERACTIVE"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "SSH_ASKPASS_REQUIRE"
            | "GIT_SSH_COMMAND"
            | "GIT_SSH"
    )
}

/// 构造轻量只读 Git 摘要探测命令（应用跨平台进程策略、背景非交互、受控隔离环境变量覆盖、严禁刷新 Index；可选是否显式绑定 `--git-dir`）
fn build_readonly_git_summary_command(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    worktree_root: &Path,
    explicit_git_dir: Option<&Path>,
    args: &[&str],
) -> std::process::Command {
    let target = platform::current_platform();
    let program = env_state.resolve_git_program_os(None);
    let template_spec = platform::build_git_command_spec(
        target,
        None,
        &[],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    let mut os_args: Vec<OsString> = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("gc.auto=0"),
        OsString::from("-c"),
        OsString::from("diff.autoRefreshIndex=false"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
    ];
    if let Some(git_dir) = explicit_git_dir {
        os_args.push(OsString::from("--git-dir"));
        os_args.push(git_dir.as_os_str().to_os_string());
        os_args.push(OsString::from("--work-tree"));
        os_args.push(worktree_root.as_os_str().to_os_string());
    } else {
        os_args.push(OsString::from("-C"));
        os_args.push(worktree_root.as_os_str().to_os_string());
    }
    for arg in args {
        os_args.push(OsString::from(arg));
    }

    let os_spec = OsCommandSpec {
        program,
        args: os_args,
        cwd: Some(worktree_root.to_path_buf()),
        policy: template_spec.policy,
    };
    let mut cmd = platform::build_std_command_os(&os_spec);
    for (k, v) in extra_envs {
        if !is_summary_protected_env_key(k) {
            cmd.env(k, v);
        }
    }
    cmd.env("PATH", env_state.merged_path_env());
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd
}

#[derive(Default)]
struct SyncPipeCollector {
    buf: Vec<u8>,
    done: bool,
    failed: bool,
}

fn spawn_sync_summary_pipe_reader(
    mut reader: fs::File,
    pipe_monitor: platform::PipeEofMonitor,
    is_stdout: bool,
) -> Arc<(StdMutex<SyncPipeCollector>, Condvar)> {
    let shared = Arc::new((StdMutex::new(SyncPipeCollector::default()), Condvar::new()));
    let worker_shared = Arc::clone(&shared);
    // 线程启动失败分支仍需使用 pipe_monitor，这里克隆一份移入读取线程
    let thread_pipe_monitor = pipe_monitor.clone();
    let spawn_res = std::thread::Builder::new()
        .name(if is_stdout {
            "turret-bm-stdout".to_string()
        } else {
            "turret-bm-stderr".to_string()
        })
        .spawn(move || {
            let mut chunk = [0u8; 4096];
            let mut saw_eof = false;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        saw_eof = true;
                        if is_stdout {
                            thread_pipe_monitor.mark_stdout_eof();
                        } else {
                            thread_pipe_monitor.mark_stderr_eof();
                        }
                        break;
                    }
                    Ok(n) => {
                        let mut guard = lock_mutex(&worker_shared.0);
                        guard.buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => {
                        if is_stdout {
                            thread_pipe_monitor.mark_stdout_failed();
                        } else {
                            thread_pipe_monitor.mark_stderr_failed();
                        }
                        break;
                    }
                }
            }
            let mut guard = lock_mutex(&worker_shared.0);
            guard.done = true;
            guard.failed = !saw_eof;
            worker_shared.1.notify_all();
        });
    if spawn_res.is_err() {
        if is_stdout {
            pipe_monitor.mark_stdout_failed();
        } else {
            pipe_monitor.mark_stderr_failed();
        }
        let mut guard = lock_mutex(&shared.0);
        guard.done = true;
        guard.failed = true;
        shared.1.notify_all();
    }
    shared
}

fn wait_sync_pipe_until(
    collector: &(StdMutex<SyncPipeCollector>, Condvar),
    deadline: Instant,
) -> (bool, bool, Vec<u8>) {
    let mut guard = lock_mutex(&collector.0);
    while !guard.done {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let (next_guard, wait_res) = collector
            .1
            .wait_timeout(guard, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
        if wait_res.timed_out() && !guard.done {
            break;
        }
    }
    (guard.done, guard.failed, guard.buf.clone())
}

/// 通过 `crate::platform::spawn_supervised_std` 受监管并带超时执行同步只读 Git 摘要命令（超时自动整树终止）
fn run_supervised_std_summary_cmd(
    cmd: std::process::Command,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let (mut child, mut tree) = platform::spawn_supervised_std(cmd).ok()?;
    let stdout_file = child.take_stdout();
    let stderr_file = child.take_stderr();
    let pipe_monitor = platform::PipeEofMonitor::new(stdout_file.is_some(), stderr_file.is_some());
    let stdout_collector =
        stdout_file.map(|file| spawn_sync_summary_pipe_reader(file, pipe_monitor.clone(), true));
    let stderr_collector =
        stderr_file.map(|file| spawn_sync_summary_pipe_reader(file, pipe_monitor.clone(), false));
    tree.set_pipe_eof_monitor(pipe_monitor);

    let mut poll_sleep = Duration::from_millis(1);
    let mut exit_status: Option<std::process::ExitStatus> = None;
    let mut timed_out = false;

    loop {
        let pre_reap = platform::ProcessTreeHandle::sample_pre_reap_bound();
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap);
                break;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(poll_sleep.min(remaining));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }

    let mut stdout_bytes = Vec::new();
    let mut pipe_failed = false;
    if !timed_out {
        if let Some(ref c) = stdout_collector {
            let (done, failed, bytes) = wait_sync_pipe_until(c, deadline);
            stdout_bytes = bytes;
            if !done {
                timed_out = true;
            }
            pipe_failed |= failed;
        }
        if !timed_out {
            if let Some(ref c) = stderr_collector {
                let (done, failed, _) = wait_sync_pipe_until(c, deadline);
                if !done {
                    timed_out = true;
                }
                pipe_failed |= failed;
            }
        }
    }

    if timed_out {
        let root_exited_early = exit_status.is_some();
        let _ = tree.terminate_tree_sync(
            root_exited_early,
            Duration::from_millis(150),
            Duration::from_millis(300),
            || {
                if exit_status.is_none() {
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                    }
                }
            },
        );
        if exit_status.is_none() {
            let _ = child.kill();
            let _ = child.try_wait();
        }
        return None;
    }

    if pipe_failed {
        return None;
    }
    if exit_status.is_some_and(|status| status.success()) {
        Some(stdout_bytes)
    } else {
        None
    }
}

/// 通过 `ProcessRunner`（底层 `platform::spawn_supervised_async`）受监管并带超时异步执行只读 Git 摘要命令
async fn run_supervised_async_summary_cmd(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let runner = ProcessRunner::new(env_state.clone());
    let output = runner.run_command(cmd, None, Some(timeout)).await.ok()?;
    if output.success && !output.cancelled && !output.timed_out && !output.stream_drain_timed_out {
        Some(output.stdout)
    } else {
        None
    }
}

/// 校验 `git rev-parse --show-toplevel --git-dir --git-common-dir --is-inside-work-tree` 原始输出是否与预期规范身份精确一致（P1-09 / P1-10）
fn verify_rev_parse_identity_output(
    expected: &CanonicalRepoPaths,
    stdout: &[u8],
) -> Result<(), AppError> {
    let mut raw_lines: Vec<&[u8]> = stdout
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    if raw_lines.last().is_some_and(|line| line.is_empty()) {
        raw_lines.pop();
    }
    if raw_lines.len() != 4 {
        return Err(AppError::invalid_input(format!(
            "Path is not a valid Git repository (unexpected rev-parse output): {}",
            expected.worktree_root.display()
        )));
    }
    if raw_lines[3] != b"true" {
        return Err(AppError::invalid_input(format!(
            "Path is not inside a valid Git worktree: {}",
            expected.worktree_root.display()
        )));
    }

    let parse_and_canon =
        |raw: &[u8], base_for_relative: Option<&Path>| -> Result<PathBuf, AppError> {
            let p = platform::path_buf_from_raw_bytes(raw).map_err(|err| {
                AppError::invalid_input(format!("Invalid path returned by git rev-parse: {err}"))
            })?;
            let resolved = if p.is_absolute() {
                p
            } else if let Some(base) = base_for_relative {
                base.join(p)
            } else {
                p
            };
            fs::canonicalize(&resolved).map_err(|err| {
                AppError::invalid_input(format!(
                    "Failed to canonicalize git rev-parse path '{}': {err}",
                    resolved.display()
                ))
            })
        };

    let actual_wt = parse_and_canon(raw_lines[0], None)?;
    let actual_git = parse_and_canon(raw_lines[1], Some(&expected.worktree_root))?;
    let actual_common = parse_and_canon(raw_lines[2], Some(&expected.worktree_root))?;

    if actual_wt == expected.worktree_root
        && actual_git == expected.git_dir
        && actual_common == expected.common_dir
    {
        Ok(())
    } else {
        Err(AppError::invalid_input(format!(
            "Real Git identity mismatch at '{}': expected git_dir='{}', actual git_dir='{}'",
            expected.worktree_root.display(),
            expected.git_dir.display(),
            actual_git.display()
        )))
    }
}

/// 同步通过真实 Git `rev-parse` 验证候选规范仓库的真实工作区、`git_dir` 与 `common_dir` 身份（拒绝空 `.git` 等伪仓库，P1-09）
fn verify_real_git_repo_identity_sync(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    expected: &CanonicalRepoPaths,
    timeout: Duration,
) -> Result<(), AppError> {
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        &expected.worktree_root,
        None,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
            "--is-inside-work-tree",
        ],
    );
    let stdout = run_supervised_std_summary_cmd(cmd, timeout).ok_or_else(|| {
        AppError::invalid_input(format!(
            "Path is not a valid Git repository: {}",
            expected.worktree_root.display()
        ))
    })?;
    verify_rev_parse_identity_output(expected, &stdout)
}

/// 异步通过受监管真实 Git `rev-parse` 验证候选规范仓库身份（P1-09 / P2-07）
async fn verify_real_git_repo_identity_async(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    expected: &CanonicalRepoPaths,
    timeout: Duration,
) -> Result<(), AppError> {
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        &expected.worktree_root,
        None,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
            "--is-inside-work-tree",
        ],
    );
    let stdout = run_supervised_async_summary_cmd(env_state, cmd, timeout)
        .await
        .ok_or_else(|| {
            AppError::invalid_input(format!(
                "Path is not a valid Git repository: {}",
                expected.worktree_root.display()
            ))
        })?;
    let expected_owned = expected.clone();
    tokio::task::spawn_blocking(move || verify_rev_parse_identity_output(&expected_owned, &stdout))
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining real git identity verification task: {err}"
            ))
        })?
}

fn parse_ahead_behind_stdout(stdout: &[u8]) -> (u32, u32) {
    let text = String::from_utf8_lossy(stdout);
    let mut parts = text.split_whitespace();
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let behind = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (ahead, behind)
}

fn parse_symbolic_ref_line(stdout: &[u8]) -> Option<String> {
    let line = stdout
        .split(|&b| b == b'\n')
        .next()
        .map(|raw| raw.strip_suffix(b"\r").unwrap_or(raw))?;
    let text = std::str::from_utf8(line).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// 同步纯只读计算当前 HEAD 相对上游追踪分支的 `(ahead, behind)` 计数（受监管带超时，无上游返回 `(0, 0)`）
fn probe_head_ahead_behind_sync(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    worktree_root: &Path,
    git_dir: &Path,
    timeout: Duration,
) -> (u32, u32) {
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        worktree_root,
        Some(git_dir),
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    );
    match run_supervised_std_summary_cmd(cmd, timeout) {
        Some(stdout) => parse_ahead_behind_stdout(&stdout),
        None => (0, 0),
    }
}

/// 异步纯只读计算当前 HEAD 相对上游追踪分支的 `(ahead, behind)` 计数（受监管带超时，无上游返回 `(0, 0)`）
async fn probe_head_ahead_behind_async(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    worktree_root: &Path,
    git_dir: &Path,
    timeout: Duration,
) -> (u32, u32) {
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        worktree_root,
        Some(git_dir),
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    );
    match run_supervised_async_summary_cmd(env_state, cmd, timeout).await {
        Some(stdout) => parse_ahead_behind_stdout(&stdout),
        None => (0, 0),
    }
}

/// 同步计算单个书签的 `BookmarkRepoSummary`（P1-09：严格匹配已保存规范 `git_dir`、真实 Git 校验、探测失败返回 `None` 绝不伪造 `dirty=false`）
fn compute_bookmark_summary_sync(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    entry: &BookmarkEntry,
    open_handle: Option<&Arc<RepoHandle>>,
    timeout: Duration,
) -> Option<BookmarkRepoSummary> {
    let dedup_key = canonical_dedup_key(&entry.canonical_git_dir_path);

    if let Some(handle) = open_handle {
        if handle.is_session_active()
            && verify_live_worktree_identity_sync(
                &handle.canonical_paths(),
                handle.repo_id(),
                None,
                None,
            )
            .is_ok()
        {
            let snap = handle.latest_snapshot();
            let head_ref = snap
                .head_branch
                .as_ref()
                .map(|branch| format!("refs/heads/{branch}"));
            let dirty = !snap.files.is_empty() || snap.conflict_count > 0;
            let last_fetch_timestamp_ms =
                read_last_fetch_timestamp_ms(handle.git_dir(), handle.common_dir());
            let (ahead, behind) =
                if snap.head_kind == HeadKind::Normal && snap.head_branch.is_some() {
                    probe_head_ahead_behind_sync(
                        env_state,
                        extra_envs,
                        handle.worktree_root(),
                        handle.git_dir(),
                        timeout,
                    )
                } else {
                    (0, 0)
                };
            return Some(BookmarkRepoSummary {
                repo_id: Some(handle.repo_id().to_string()),
                head_ref,
                ahead,
                behind,
                diverged: ahead > 0 && behind > 0,
                dirty,
                last_fetch_timestamp_ms,
            });
        }
    }

    // 未打开但磁盘仍可达的仓库：核验规范 git_dir 精确匹配书签记录（杜绝子仓 `.git` 消失后向上发现父仓）
    let canonical = resolve_canonical_repo_paths(Path::new(&entry.worktree_path)).ok()?;
    if canonical_dedup_key(&canonical_path_to_string(&canonical.git_dir)) != dedup_key {
        return None;
    }
    verify_real_git_repo_identity_sync(env_state, extra_envs, &canonical, timeout).ok()?;

    // 脏状态探测失败或超时必须返回 None，绝不伪造 dirty=false
    let status_cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        &canonical.worktree_root,
        Some(&canonical.git_dir),
        &["status", "--porcelain=v1", "-z", "-uall"],
    );
    let status_stdout = run_supervised_std_summary_cmd(status_cmd, timeout)?;
    let dirty = !status_stdout.is_empty();

    let (head_ref, is_normal_branch) =
        match probe_disk_head_fast(&canonical.git_dir, &canonical.common_dir) {
            Ok(DiskHeadProbe::Resolved(kind, branch, _)) => {
                let full_ref = branch.map(|b| format!("refs/heads/{b}"));
                let normal = kind == HeadKind::Normal && full_ref.is_some();
                (full_ref, normal)
            }
            _ => {
                let sym_cmd = build_readonly_git_summary_command(
                    env_state,
                    extra_envs,
                    &canonical.worktree_root,
                    Some(&canonical.git_dir),
                    &["symbolic-ref", "-q", "HEAD"],
                );
                let parsed = run_supervised_std_summary_cmd(sym_cmd, timeout)
                    .and_then(|bytes| parse_symbolic_ref_line(&bytes));
                let has_branch = parsed.is_some();
                (parsed, has_branch)
            }
        };

    let last_fetch_timestamp_ms =
        read_last_fetch_timestamp_ms(&canonical.git_dir, &canonical.common_dir);
    let (ahead, behind) = if is_normal_branch {
        probe_head_ahead_behind_sync(
            env_state,
            extra_envs,
            &canonical.worktree_root,
            &canonical.git_dir,
            timeout,
        )
    } else {
        (0, 0)
    };

    Some(BookmarkRepoSummary {
        repo_id: Some(derive_repo_id(&canonical.git_dir)),
        head_ref,
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
        dirty,
        last_fetch_timestamp_ms,
    })
}

/// 异步非阻塞计算单个书签的 `BookmarkRepoSummary`（P1-09 / P2-07）
async fn compute_bookmark_summary_async(
    env_state: EnvFixState,
    extra_envs: Vec<(OsString, OsString)>,
    entry: BookmarkEntry,
    open_handle: Option<Arc<RepoHandle>>,
    timeout: Duration,
) -> Option<BookmarkRepoSummary> {
    let dedup_key = canonical_dedup_key(&entry.canonical_git_dir_path);

    if let Some(handle) = open_handle {
        if handle.is_session_active() {
            let paths = handle.canonical_paths();
            let repo_id_for_check = handle.repo_id().to_string();
            let live_ok = tokio::task::spawn_blocking(move || {
                verify_live_worktree_identity_sync(&paths, &repo_id_for_check, None, None).is_ok()
            })
            .await
            .unwrap_or(false);
            if live_ok {
                let snap = handle.latest_snapshot();
                let head_ref = snap
                    .head_branch
                    .as_ref()
                    .map(|branch| format!("refs/heads/{branch}"));
                let dirty = !snap.files.is_empty() || snap.conflict_count > 0;
                let git_dir_for_fetch = handle.git_dir().to_path_buf();
                let common_dir_for_fetch = handle.common_dir().to_path_buf();
                let last_fetch_timestamp_ms = tokio::task::spawn_blocking(move || {
                    read_last_fetch_timestamp_ms(&git_dir_for_fetch, &common_dir_for_fetch)
                })
                .await
                .ok()
                .flatten();
                let (ahead, behind) =
                    if snap.head_kind == HeadKind::Normal && snap.head_branch.is_some() {
                        probe_head_ahead_behind_async(
                            &env_state,
                            &extra_envs,
                            handle.worktree_root(),
                            handle.git_dir(),
                            timeout,
                        )
                        .await
                    } else {
                        (0, 0)
                    };
                return Some(BookmarkRepoSummary {
                    repo_id: Some(handle.repo_id().to_string()),
                    head_ref,
                    ahead,
                    behind,
                    diverged: ahead > 0 && behind > 0,
                    dirty,
                    last_fetch_timestamp_ms,
                });
            }
        }
    }

    let wt_path = PathBuf::from(&entry.worktree_path);
    let canonical = tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&wt_path))
        .await
        .ok()?
        .ok()?;
    if canonical_dedup_key(&canonical_path_to_string(&canonical.git_dir)) != dedup_key {
        return None;
    }

    verify_real_git_repo_identity_async(&env_state, &extra_envs, &canonical, timeout)
        .await
        .ok()?;

    let status_cmd = build_readonly_git_summary_command(
        &env_state,
        &extra_envs,
        &canonical.worktree_root,
        Some(&canonical.git_dir),
        &["status", "--porcelain=v1", "-z", "-uall"],
    );
    let status_stdout = run_supervised_async_summary_cmd(&env_state, status_cmd, timeout).await?;
    let dirty = !status_stdout.is_empty();

    let git_dir_for_disk = canonical.git_dir.clone();
    let common_dir_for_disk = canonical.common_dir.clone();
    let (disk_head, last_fetch_timestamp_ms) = tokio::task::spawn_blocking(move || {
        let head = probe_disk_head_fast(&git_dir_for_disk, &common_dir_for_disk);
        let fetch_ts = read_last_fetch_timestamp_ms(&git_dir_for_disk, &common_dir_for_disk);
        (head, fetch_ts)
    })
    .await
    .ok()?;

    let (head_ref, is_normal_branch) = match disk_head {
        Ok(DiskHeadProbe::Resolved(kind, branch, _)) => {
            let full_ref = branch.map(|b| format!("refs/heads/{b}"));
            let normal = kind == HeadKind::Normal && full_ref.is_some();
            (full_ref, normal)
        }
        _ => {
            let sym_cmd = build_readonly_git_summary_command(
                &env_state,
                &extra_envs,
                &canonical.worktree_root,
                Some(&canonical.git_dir),
                &["symbolic-ref", "-q", "HEAD"],
            );
            let parsed = run_supervised_async_summary_cmd(&env_state, sym_cmd, timeout)
                .await
                .and_then(|bytes| parse_symbolic_ref_line(&bytes));
            let has_branch = parsed.is_some();
            (parsed, has_branch)
        }
    };

    let (ahead, behind) = if is_normal_branch {
        probe_head_ahead_behind_async(
            &env_state,
            &extra_envs,
            &canonical.worktree_root,
            &canonical.git_dir,
            timeout,
        )
        .await
    } else {
        (0, 0)
    };

    Some(BookmarkRepoSummary {
        repo_id: Some(derive_repo_id(&canonical.git_dir)),
        head_ref,
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
        dirty,
        last_fetch_timestamp_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::Component;
    use std::process::Command;

    use tokio::sync::Barrier;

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
            // 移走 HEAD 后重扫的实时身份复核判定仓库不可用并返回 StaleState；按既有双重失败约定，
            // 重扫为 StaleState 时对外错误码取 StaleState，原始 HookFailed 保留在 details.primaryErrorCode
            assert_eq!(dual_err.code, AppErrorCode::StaleState);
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
            assert_eq!(
                details.get("primaryErrorCode"),
                Some(&serde_json::json!("HookFailed"))
            );
            assert_eq!(
                details.get("rescanErrorCode"),
                Some(&serde_json::json!("StaleState"))
            );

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

    /// 11A.1 b01：多仓隔离、符号链接/子目录别名聚焦去重、窗口标签防冲突与 linked worktree 独立身份
    #[test]
    fn b01_multi_repo_isolation_alias_dedup_and_linked_worktree_independence() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("b01-multi-repo-isolation");
            let data_dir = tmp.path().join("app-data");
            let repo_a = tmp.path().join("repo-a");
            let repo_b = tmp.path().join("repo-b");
            init_test_repo(&repo_a);
            init_test_repo(&repo_b);

            let sub_a = repo_a.join("src").join("nested");
            fs::create_dir_all(&sub_a).expect("create repo A subdir");

            let symlink_a = tmp.path().join("repo-a-symlink");
            let symlink_created = create_dir_symlink(&repo_a, &symlink_a).is_ok();
            if platform::current_platform() != PlatformTarget::Windows {
                assert!(symlink_created, "POSIX symlink alias must succeed");
            }

            let linked_wt = tmp.path().join("repo-a-linked-wt");
            let linked_wt_str = linked_wt.to_string_lossy().into_owned();
            run_git(
                &repo_a,
                &["worktree", "add", "-b", "feat/linked-b01", &linked_wt_str],
            );

            let manager = RepoManager::with_data_dir(&data_dir);

            // 1. 首次打开仓 A -> OpenedNew 并采用空闲 preferred_window_label
            let open_a = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-repo-a".to_string()),
                    request_id: "req-b01-open-a".to_string(),
                })
                .await
                .expect("open repo A must succeed");
            assert_eq!(open_a.outcome, WindowFocusOutcome::OpenedNew);
            assert_eq!(open_a.window_label, "win-repo-a");
            assert!(open_a.snapshot.is_some());
            assert_eq!(
                manager.window_label_for_repo(&open_a.repo_id).as_deref(),
                Some("win-repo-a")
            );

            // 2. 通过子目录与符号链接别名再次打开仓 A -> FocusedExisting 且聚焦同一窗口与 repo_id
            let focus_sub = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: sub_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-should-not-open".to_string()),
                    request_id: "req-b01-focus-sub".to_string(),
                })
                .await
                .expect("focus repo A via subdir must succeed");
            assert_eq!(focus_sub.outcome, WindowFocusOutcome::FocusedExisting);
            assert_eq!(focus_sub.window_label, "win-repo-a");
            assert_eq!(focus_sub.repo_id, open_a.repo_id);
            assert_eq!(
                focus_sub.canonical_worktree_path,
                open_a.canonical_worktree_path
            );
            assert_eq!(
                focus_sub.canonical_git_dir_path,
                open_a.canonical_git_dir_path
            );
            assert!(focus_sub.snapshot.is_some());

            if symlink_created {
                let focus_link = manager
                    .focus_or_open_repo_async(WindowFocusRequest {
                        path: symlink_a.to_string_lossy().into_owned(),
                        preferred_window_label: None,
                        request_id: "req-b01-focus-link".to_string(),
                    })
                    .await
                    .expect("focus repo A via symlink must succeed");
                assert_eq!(focus_link.outcome, WindowFocusOutcome::FocusedExisting);
                assert_eq!(focus_link.window_label, "win-repo-a");
                assert_eq!(focus_link.repo_id, open_a.repo_id);
                assert!(focus_link.snapshot.is_some());
            }

            // 3. 打开仓 B 时传入已被占用的 preferred_window_label -> 自动分配不冲突的新窗口标签
            let open_b = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_b.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-repo-a".to_string()),
                    request_id: "req-b01-open-b".to_string(),
                })
                .await
                .expect("open repo B must succeed");
            assert_eq!(open_b.outcome, WindowFocusOutcome::OpenedNew);
            assert_ne!(open_b.repo_id, open_a.repo_id);
            assert_ne!(open_b.window_label, open_a.window_label);
            assert!(open_b.snapshot.is_some());

            // 4. 打开 linked worktree -> 共享 common gitdir 但保持独立 repo_id 与独立窗口，互不覆盖
            let open_wt = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: linked_wt.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-linked-wt".to_string()),
                    request_id: "req-b01-open-wt".to_string(),
                })
                .await
                .expect("open linked worktree must succeed");
            assert_eq!(open_wt.outcome, WindowFocusOutcome::OpenedNew);
            assert_eq!(open_wt.window_label, "win-linked-wt");
            assert_ne!(open_wt.repo_id, open_a.repo_id);
            assert_ne!(open_wt.repo_id, open_b.repo_id);
            assert_ne!(
                open_wt.canonical_worktree_path,
                open_a.canonical_worktree_path
            );
            assert_ne!(
                open_wt.canonical_git_dir_path,
                open_a.canonical_git_dir_path
            );
            assert!(open_wt.snapshot.is_some());
            assert!(manager
                .get_handle(&open_wt.repo_id)
                .expect("linked worktree handle")
                .is_linked_worktree());

            assert_eq!(manager.list_open_repo_ids().len(), 3);
            assert_eq!(
                manager.window_label_for_repo(&open_a.repo_id).as_deref(),
                Some("win-repo-a")
            );
            assert_eq!(
                manager.window_label_for_repo(&open_b.repo_id).as_deref(),
                Some(open_b.window_label.as_str())
            );
            assert_eq!(
                manager.window_label_for_repo(&open_wt.repo_id).as_deref(),
                Some("win-linked-wt")
            );
        });
    }

    /// 11A.1 b01：并发打开保留位命中 `ReservedConcurrent` 与任务取消/失败后 RAII 守卫清理无僵尸条目
    #[test]
    fn b01_concurrent_open_reservation_and_failure_cleanup_leave_no_zombie() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("b01-concurrent-reservation");
            let data_dir = tmp.path().join("app-data");
            let repo_a = tmp.path().join("repo-a");
            let repo_b = tmp.path().join("repo-b");
            let non_git = tmp.path().join("not-a-repo");
            init_test_repo(&repo_a);
            init_test_repo(&repo_b);
            fs::create_dir_all(&non_git).expect("create plain dir");
            let sub_a = repo_a.join("subdir");
            fs::create_dir_all(&sub_a).expect("create subdir");

            let manager = Arc::new(RepoManager::with_data_dir(&data_dir));

            // 1. 确定性并发打开同一仓库（通过子目录别名）：第二个并发请求必须复用保留位返回 ReservedConcurrent
            let reserved_entered = Arc::new(Notify::new());
            let release_open = Arc::new(Notify::new());
            let entered_clone = Arc::clone(&reserved_entered);
            let release_clone = Arc::clone(&release_open);
            let mgr_t1 = Arc::clone(&manager);
            let repo_a_str = repo_a.to_string_lossy().into_owned();

            let first_task = tokio::spawn(async move {
                mgr_t1
                    .focus_or_open_repo_with_hook(
                        WindowFocusRequest {
                            path: repo_a_str,
                            preferred_window_label: Some("win-concurrent-a".to_string()),
                            request_id: "req-conc-1".to_string(),
                        },
                        Some(move || async move {
                            entered_clone.notify_one();
                            release_clone.notified().await;
                        }),
                    )
                    .await
            });

            reserved_entered.notified().await;

            let concurrent_resp = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: sub_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-concurrent-other".to_string()),
                    request_id: "req-conc-2".to_string(),
                })
                .await
                .expect("concurrent request on reserved repo must succeed with ReservedConcurrent");
            assert_eq!(
                concurrent_resp.outcome,
                WindowFocusOutcome::ReservedConcurrent
            );
            assert_eq!(concurrent_resp.window_label, "win-concurrent-a");
            assert!(concurrent_resp.snapshot.is_none());

            // 另一不同仓库请求同一预留窗口标签也不得抢占进行中的保留标签
            release_open.notify_one();
            let first_resp = first_task
                .await
                .expect("join first task")
                .expect("first open must succeed");
            assert_eq!(first_resp.outcome, WindowFocusOutcome::OpenedNew);
            assert_eq!(first_resp.window_label, "win-concurrent-a");
            assert_eq!(first_resp.repo_id, concurrent_resp.repo_id);
            assert!(first_resp.snapshot.is_some());

            // 打开完成后再次请求收敛为 FocusedExisting
            let focused_resp = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: sub_a.to_string_lossy().into_owned(),
                    preferred_window_label: None,
                    request_id: "req-conc-3".to_string(),
                })
                .await
                .expect("post-open focus must succeed");
            assert_eq!(focused_resp.outcome, WindowFocusOutcome::FocusedExisting);
            assert_eq!(focused_resp.window_label, "win-concurrent-a");
            assert!(focused_resp.snapshot.is_some());

            // 2. 在持保留位期间中止任务（Future Drop），RAII 守卫必须回收保留位与预留窗口标签
            let abort_entered = Arc::new(Notify::new());
            let abort_entered_clone = Arc::clone(&abort_entered);
            let mgr_abort = Arc::clone(&manager);
            let repo_b_str = repo_b.to_string_lossy().into_owned();
            let aborted_task = tokio::spawn(async move {
                mgr_abort
                    .focus_or_open_repo_with_hook(
                        WindowFocusRequest {
                            path: repo_b_str,
                            preferred_window_label: Some("win-reclaim-b".to_string()),
                            request_id: "req-abort-b".to_string(),
                        },
                        Some(move || async move {
                            abort_entered_clone.notify_one();
                            std::future::pending::<()>().await;
                        }),
                    )
                    .await
            });

            abort_entered.notified().await;
            aborted_task.abort();
            let join_err = aborted_task.await.expect_err("aborted task must fail join");
            assert!(join_err.is_cancelled());

            // 保留位与标签已彻底回收：重试同一仓与同一 preferred_window_label 应正常返回 OpenedNew
            let retried_b = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_b.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-reclaim-b".to_string()),
                    request_id: "req-retry-b".to_string(),
                })
                .await
                .expect("retry after aborted reservation must succeed");
            assert_eq!(retried_b.outcome, WindowFocusOutcome::OpenedNew);
            assert_eq!(retried_b.window_label, "win-reclaim-b");
            assert!(retried_b.snapshot.is_some());

            // 3. 非法目录打开失败不登记窗口与最近记录
            let bad_err = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: non_git.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-invalid".to_string()),
                    request_id: "req-bad-path".to_string(),
                })
                .await
                .expect_err("non-git path must fail");
            assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
            assert_eq!(manager.list_open_repo_ids().len(), 2);
        });
    }

    /// 11A.1 b01：关闭窗口按引用计数释放 watcher 订阅、图片预览与仓库句柄，且绝不影响其他已打开兄弟仓
    #[test]
    fn b01_release_window_and_close_releases_watcher_without_affecting_sibling_repos() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("b01-release-sibling");
            let data_dir = tmp.path().join("app-data");
            let repo_a = tmp.path().join("repo-a");
            let repo_b = tmp.path().join("repo-b");
            init_test_repo(&repo_a);
            init_test_repo(&repo_b);

            let manager = RepoManager::with_data_dir(&data_dir);
            let resp_a = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-sib-a".to_string()),
                    request_id: "req-sib-a".to_string(),
                })
                .await
                .expect("open repo A");
            let resp_b = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_b.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-sib-b".to_string()),
                    request_id: "req-sib-b".to_string(),
                })
                .await
                .expect("open repo B");

            let handle_a = manager.get_handle(&resp_a.repo_id).expect("handle A");
            let handle_b = manager.get_handle(&resp_b.repo_id).expect("handle B");

            // 在共享 watcher 注册表为两仓分别启动定向监听
            let watch_cfg = crate::watcher::WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(50),
                max_debounce_wait: Duration::from_millis(200),
                storm_coalesce_threshold: 8,
            };
            let watcher_registry = crate::watcher::RepoWatcherRegistry::shared();
            let watcher_a = watcher_registry
                .watch_repo(Arc::clone(&handle_a), watch_cfg.clone())
                .expect("watch repo A");
            let watcher_b = watcher_registry
                .watch_repo(Arc::clone(&handle_b), watch_cfg)
                .expect("watch repo B");
            assert!(watcher_a.is_running());
            assert!(watcher_b.is_running());

            // 同一仓库绑定第二个窗口：释放第一个窗口时因仍被引用，绝不关闭仓库或停 watcher
            manager.bind_window_repo("win-sib-a-2", &resp_a.repo_id);
            assert_eq!(
                manager.release_window_and_close_if_unreferenced("win-sib-a"),
                None
            );
            assert!(manager.get_handle(&resp_a.repo_id).is_ok());
            assert_eq!(
                manager.window_label_for_repo(&resp_a.repo_id).as_deref(),
                Some("win-sib-a-2")
            );
            assert!(watcher_a.is_running());

            // 释放最后一个引用仓 A 的窗口：关闭仓 A、停 watcher A，并返回 Some(repo_a_id)
            assert_eq!(
                manager.release_window_and_close_if_unreferenced("win-sib-a-2"),
                Some(resp_a.repo_id.clone())
            );
            assert!(manager.get_handle(&resp_a.repo_id).is_err());
            assert_eq!(manager.window_label_for_repo(&resp_a.repo_id), None);
            assert!(watcher_registry.get_watcher(&resp_a.repo_id).is_none());
            assert!(!watcher_a.is_running());

            // 兄弟仓 B 与其窗口绑定、watcher 订阅必须完全不受影响
            assert!(manager.get_handle(&resp_b.repo_id).is_ok());
            assert_eq!(
                manager.window_label_for_repo(&resp_b.repo_id).as_deref(),
                Some("win-sib-b")
            );
            assert!(watcher_registry.get_watcher(&resp_b.repo_id).is_some());
            assert!(watcher_b.is_running());

            // 测试 unbind_window 仅解绑不关仓
            assert_eq!(
                manager.unbind_window("win-sib-b").as_deref(),
                Some(resp_b.repo_id.as_str())
            );
            assert_eq!(manager.unbind_window("win-sib-b"), None);
            assert!(manager.get_handle(&resp_b.repo_id).is_ok());

            // 重新绑定并最终释放仓 B 清理共享 watcher
            manager.bind_window_repo("win-sib-b", &resp_b.repo_id);
            assert_eq!(
                manager.release_window_and_close_if_unreferenced("win-sib-b"),
                Some(resp_b.repo_id.clone())
            );
            assert!(!watcher_b.is_running());
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    /// 11A.1 b01：书签/分组/最近列表完整变更、规范路径去重、防循环、摘要填充（含分叉/脏状态/FETCH_HEAD）、Q11 隔离与重启重载
    #[test]
    fn b01_bookmarks_folders_recents_persistence_reload_and_summaries() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("b01-bookmarks-persistence");
            let data_dir = tmp.path().join("app-data-dir");
            let bare_remote = tmp.path().join("remote.git");
            let repo_a = tmp.path().join("repo-a");
            let repo_peer = tmp.path().join("repo-peer");
            let repo_b = tmp.path().join("repo-b");
            let non_git = tmp.path().join("plain-folder");
            fs::create_dir_all(&bare_remote).expect("create bare remote dir");
            fs::create_dir_all(&non_git).expect("create plain dir");

            // 构造带远端、1 ahead / 1 behind 分叉、FETCH_HEAD 与脏工作区的真实仓库 A
            run_git(&bare_remote, &["init", "--bare", "-b", "main"]);
            init_test_repo(&repo_a);
            init_test_repo(&repo_b);

            let bare_str = bare_remote.to_string_lossy().into_owned();
            run_git(&repo_a, &["remote", "add", "origin", &bare_str]);
            run_git(&repo_a, &["push", "-u", "origin", "main"]);

            let peer_str = repo_peer.to_string_lossy().into_owned();
            run_git(tmp.path(), &["clone", &bare_str, &peer_str]);
            run_git(&repo_peer, &["config", "user.name", "Peer Dev"]);
            run_git(&repo_peer, &["config", "user.email", "peer@turret.local"]);
            fs::write(repo_peer.join("peer.txt"), "from peer\n").expect("write peer file");
            run_git(&repo_peer, &["add", "peer.txt"]);
            run_git(&repo_peer, &["commit", "-m", "peer commit"]);
            run_git(&repo_peer, &["push", "origin", "main"]);

            fs::write(repo_a.join("local.txt"), "local ahead\n").expect("write local ahead file");
            run_git(&repo_a, &["add", "local.txt"]);
            run_git(&repo_a, &["commit", "-m", "local ahead commit"]);
            run_git(&repo_a, &["fetch", "origin"]);
            fs::write(repo_a.join("README.md"), "dirty edit\n").expect("dirty README.md");

            let symlink_a = tmp.path().join("link-repo-a");
            let symlink_created = create_dir_symlink(&repo_a, &symlink_a).is_ok();
            let linked_wt = tmp.path().join("repo-a-wt");
            let linked_wt_str = linked_wt.to_string_lossy().into_owned();
            run_git(
                &repo_a,
                &["worktree", "add", "-b", "feat/bm-wt", &linked_wt_str],
            );

            let manager1 = RepoManager::with_data_dir(&data_dir);

            // 1. 初始列表为空且不提前落盘
            let initial = manager1.list_bookmarks().expect("list empty bookmarks");
            assert_eq!(initial.schema_version, 1);
            assert!(initial.folders.is_empty());
            assert!(initial.bookmarks.is_empty());
            assert!(initial.recents.is_empty());
            assert!(!data_dir.join("bookmarks.json").exists());

            // 2. 创建父子文件夹并校验不存在父目录报错
            let after_f1 = manager1
                .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                    name: "Work".to_string(),
                    parent_id: None,
                })
                .expect("create Work folder");
            assert_eq!(after_f1.folders.len(), 1);
            let folder_work_id = after_f1.folders[0].id.clone();

            let after_f2 = manager1
                .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                    name: "Open Source".to_string(),
                    parent_id: Some(folder_work_id.clone()),
                })
                .expect("create child folder");
            assert_eq!(after_f2.folders.len(), 2);
            let folder_oss_id = after_f2.folders[1].id.clone();
            assert_eq!(
                after_f2.folders[1].parent_id.as_deref(),
                Some(folder_work_id.as_str())
            );

            let bad_parent_err = manager1
                .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                    name: "Broken".to_string(),
                    parent_id: Some("folder-missing".to_string()),
                })
                .expect_err("missing parent folder must fail");
            assert_eq!(bad_parent_err.code, AppErrorCode::InvalidInput);

            // 3. 添加书签、规范路径去重（含符号链接/子目录）、linked worktree 独立保留、非法目录不留假书签
            let after_bm_a = manager1
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Repo A".to_string(),
                    worktree_path: repo_a.to_string_lossy().into_owned(),
                    folder_id: Some(folder_work_id.clone()),
                })
                .expect("add bookmark A");
            assert_eq!(after_bm_a.bookmarks.len(), 1);
            let bm_a_id = after_bm_a.bookmarks[0].id.clone();

            let dedup_alias_path = if symlink_created {
                symlink_a.clone()
            } else {
                repo_a.join(".")
            };
            let after_dedup = manager1
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Repo A Updated".to_string(),
                    worktree_path: dedup_alias_path.to_string_lossy().into_owned(),
                    folder_id: Some(folder_oss_id.clone()),
                })
                .expect("duplicate canonical bookmark must upsert");
            assert_eq!(
                after_dedup.bookmarks.len(),
                1,
                "canonical alias must deduplicate onto existing bookmark"
            );
            assert_eq!(after_dedup.bookmarks[0].id, bm_a_id);
            assert_eq!(after_dedup.bookmarks[0].name, "Repo A Updated");
            assert_eq!(
                after_dedup.bookmarks[0].folder_id.as_deref(),
                Some(folder_oss_id.as_str())
            );

            let after_bm_wt = manager1
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Repo A Linked WT".to_string(),
                    worktree_path: linked_wt.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .expect("add linked worktree bookmark");
            assert_eq!(after_bm_wt.bookmarks.len(), 2);
            let bm_wt_id = after_bm_wt.bookmarks[1].id.clone();

            let fake_err = manager1
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Not Git".to_string(),
                    worktree_path: non_git.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .expect_err("adding non-git directory must fail without fake bookmark");
            assert_eq!(fake_err.code, AppErrorCode::InvalidInput);

            let after_bm_b = manager1
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Repo B".to_string(),
                    worktree_path: repo_b.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .expect("add bookmark B");
            assert_eq!(after_bm_b.bookmarks.len(), 3);
            let bm_b_id = after_bm_b.bookmarks[2].id.clone();

            // 4. 重命名文件夹、更新书签、批量重排
            let after_rename = manager1
                .mutate_bookmarks(BookmarkMutationRequest::RenameFolder {
                    folder_id: folder_work_id.clone(),
                    name: "Workspaces".to_string(),
                })
                .expect("rename folder");
            assert_eq!(after_rename.folders[0].name, "Workspaces");

            let after_update = manager1
                .mutate_bookmarks(BookmarkMutationRequest::UpdateBookmark {
                    bookmark_id: bm_b_id.clone(),
                    name: "Repo B Main".to_string(),
                    folder_id: Some(folder_oss_id.clone()),
                })
                .expect("update bookmark B");
            let updated_b = after_update
                .bookmarks
                .iter()
                .find(|b| b.id == bm_b_id)
                .expect("find bookmark B");
            assert_eq!(updated_b.name, "Repo B Main");
            assert_eq!(updated_b.folder_id.as_deref(), Some(folder_oss_id.as_str()));

            let after_reorder = manager1
                .mutate_bookmarks(BookmarkMutationRequest::Reorder {
                    folder_ids: vec![folder_oss_id.clone(), folder_work_id.clone()],
                    bookmark_ids: vec![bm_b_id.clone(), bm_a_id.clone()],
                })
                .expect("reorder folders and bookmarks");
            assert_eq!(after_reorder.folders[0].id, folder_oss_id);
            assert_eq!(after_reorder.folders[0].sort_order, 0);
            assert_eq!(after_reorder.folders[1].id, folder_work_id);
            assert_eq!(after_reorder.folders[1].sort_order, 1);
            assert_eq!(after_reorder.bookmarks[0].id, bm_b_id);
            assert_eq!(after_reorder.bookmarks[1].id, bm_a_id);
            assert_eq!(after_reorder.bookmarks[2].id, bm_wt_id);

            // 5. 打开仓 A 与仓 B 记录最近列表并核对实时摘要（headRef / ahead / behind / diverged / dirty / lastFetchTimestampMs）
            let open_a = manager1
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-bm-a".to_string()),
                    request_id: "req-bm-open-a".to_string(),
                })
                .await
                .expect("open repo A");
            let open_b = manager1
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_b.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-bm-b".to_string()),
                    request_id: "req-bm-open-b".to_string(),
                })
                .await
                .expect("open repo B");

            let live_store = manager1.list_bookmarks().expect("list enriched bookmarks");
            assert_eq!(live_store.recents.len(), 2);
            assert_eq!(
                live_store.recents[0].canonical_git_dir_path,
                open_b.canonical_git_dir_path
            );
            assert_eq!(
                live_store.recents[1].canonical_git_dir_path,
                open_a.canonical_git_dir_path
            );
            assert!(
                live_store.recents[0].last_opened_at_ms > live_store.recents[1].last_opened_at_ms
            );

            let bm_a_summary = live_store
                .bookmarks
                .iter()
                .find(|b| b.id == bm_a_id)
                .and_then(|b| b.summary.as_ref())
                .expect("repo A bookmark must carry BookmarkRepoSummary");
            assert_eq!(
                bm_a_summary.repo_id.as_deref(),
                Some(open_a.repo_id.as_str())
            );
            assert_eq!(bm_a_summary.head_ref.as_deref(), Some("refs/heads/main"));
            assert_eq!(bm_a_summary.ahead, 1);
            assert_eq!(bm_a_summary.behind, 1);
            assert!(bm_a_summary.diverged);
            assert!(bm_a_summary.dirty);
            assert!(bm_a_summary.last_fetch_timestamp_ms.is_some());

            // Q11：书签文件仅存在于应用数据目录，绝不写入任何用户仓库工作区
            assert!(data_dir.join("bookmarks.json").is_file());
            assert!(!repo_a.join("bookmarks.json").exists());
            assert!(!repo_b.join("bookmarks.json").exists());
            let inside_repo_mgr = RepoManager::with_data_dir(&repo_a);
            assert_eq!(
                inside_repo_mgr
                    .list_bookmarks()
                    .expect_err("data_dir inside git repo must be rejected")
                    .code,
                AppErrorCode::InvalidInput
            );

            // 6. 模拟重启：全新 RepoManager 实例从同一 data_dir 完整重载文件夹、书签、顺序、最近列表与离线摘要
            drop(manager1);
            let manager2 = RepoManager::with_data_dir(&data_dir);
            let reloaded = manager2
                .list_bookmarks()
                .expect("reloaded bookmarks must match persisted state");
            assert_eq!(reloaded.folders.len(), 2);
            assert_eq!(reloaded.folders[0].id, folder_oss_id);
            assert_eq!(reloaded.folders[1].id, folder_work_id);
            assert_eq!(reloaded.folders[1].name, "Workspaces");
            assert_eq!(reloaded.bookmarks.len(), 3);
            assert_eq!(reloaded.bookmarks[0].id, bm_b_id);
            assert_eq!(reloaded.bookmarks[1].id, bm_a_id);
            assert_eq!(reloaded.bookmarks[2].id, bm_wt_id);
            assert_eq!(reloaded.recents.len(), 2);
            let reloaded_a_summary = reloaded.bookmarks[1]
                .summary
                .as_ref()
                .expect("closed reachable repo A must still compute summary");
            assert_eq!(
                reloaded_a_summary.head_ref.as_deref(),
                Some("refs/heads/main")
            );
            assert_eq!(reloaded_a_summary.ahead, 1);
            assert_eq!(reloaded_a_summary.behind, 1);
            assert!(reloaded_a_summary.diverged);
            assert!(reloaded_a_summary.dirty);

            // 7. 删除子文件夹时将其下书签提升到父文件夹；删除书签幂等
            let after_rm_folder = manager2
                .mutate_bookmarks(BookmarkMutationRequest::RemoveFolder {
                    folder_id: folder_oss_id.clone(),
                })
                .expect("remove OSS folder");
            assert_eq!(after_rm_folder.folders.len(), 1);
            assert!(after_rm_folder
                .bookmarks
                .iter()
                .filter(|b| b.id == bm_a_id || b.id == bm_b_id)
                .all(|b| b.folder_id.as_deref() == Some(folder_work_id.as_str())));

            let after_rm_bm = manager2
                .mutate_bookmarks(BookmarkMutationRequest::RemoveBookmark {
                    bookmark_id: bm_wt_id.clone(),
                })
                .expect("remove linked wt bookmark");
            assert_eq!(after_rm_bm.bookmarks.len(), 2);
            let after_rm_bm_again = manager2
                .mutate_bookmarks(BookmarkMutationRequest::RemoveBookmark {
                    bookmark_id: bm_wt_id,
                })
                .expect("idempotent remove bookmark");
            assert_eq!(after_rm_bm_again.bookmarks.len(), 2);

            // 8. 验证防循环父文件夹判定与磁盘损坏环路自愈清洗
            let cyclic_folders = vec![
                BookmarkFolder {
                    id: "f-a".to_string(),
                    name: "A".to_string(),
                    parent_id: Some("f-b".to_string()),
                    sort_order: 0,
                },
                BookmarkFolder {
                    id: "f-b".to_string(),
                    name: "B".to_string(),
                    parent_id: Some("f-a".to_string()),
                    sort_order: 1,
                },
            ];
            assert!(would_create_folder_cycle(
                &cyclic_folders,
                "f-a",
                Some("f-a")
            ));
            assert!(would_create_folder_cycle(
                &cyclic_folders,
                "f-a",
                Some("f-b")
            ));

            let mut cyclic_store = BookmarkStoreSnapshot {
                schema_version: 1,
                folders: cyclic_folders,
                bookmarks: Vec::new(),
                recents: Vec::new(),
            };
            sanitize_bookmark_store(&mut cyclic_store);
            assert!(
                !would_create_folder_cycle(
                    &cyclic_store.folders,
                    &cyclic_store.folders[0].id,
                    cyclic_store.folders[0].parent_id.as_deref()
                ) && !would_create_folder_cycle(
                    &cyclic_store.folders,
                    &cyclic_store.folders[1].id,
                    cyclic_store.folders[1].parent_id.as_deref()
                ),
                "sanitize_bookmark_store must break folder parent cycles"
            );
        });
    }

    /// P0-05：书签文件损坏或未知 schema_version 时必须报错并完整保留磁盘原文件，绝不被后续最近记录或清洗逻辑覆写
    #[test]
    fn p0_05_corrupt_or_unknown_schema_bookmarks_are_preserved_and_never_overwritten() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p0-05-bookmark-corruption");
            let data_dir = tmp.path().join("app-data");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::with_data_dir(&data_dir);
            let (handle, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            // 1. 仅文件不存在（NotFound）时安全返回空存储，且不提前落盘
            let initial = manager.list_bookmarks().expect("NotFound returns empty");
            assert_eq!(initial.schema_version, BOOKMARK_STORE_SCHEMA_VERSION);
            assert!(initial.bookmarks.is_empty());
            assert!(!data_dir.join(BOOKMARK_STORE_FILE_NAME).exists());

            // 2. 损坏/截断 JSON：同步/异步读取、变更与 record_recent_repo 均不得覆写原文件，并记录明确错误
            fs::create_dir_all(&data_dir).expect("create app-data dir");
            let store_path = data_dir.join(BOOKMARK_STORE_FILE_NAME);
            let corrupt_payload = br#"{"schemaVersion":1,"bookmarks":[{"id":"bm-keep""#.to_vec();
            fs::write(&store_path, &corrupt_payload).expect("write corrupt bookmarks.json");

            let list_err = manager
                .list_bookmarks()
                .expect_err("corrupt JSON must return error");
            assert_eq!(list_err.code, AppErrorCode::SerializationError);
            assert_eq!(
                manager
                    .list_bookmarks_async()
                    .await
                    .expect_err("async list on corrupt JSON must fail")
                    .code,
                AppErrorCode::SerializationError
            );
            assert_eq!(
                manager
                    .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                        name: "ShouldNotOverwrite".to_string(),
                        parent_id: None,
                    })
                    .expect_err("mutate on corrupt JSON must fail")
                    .code,
                AppErrorCode::SerializationError
            );

            let recent_err = manager
                .try_record_recent_repo(&handle)
                .expect_err("try_record_recent_repo must refuse overwriting corrupt file");
            assert_eq!(recent_err.code, AppErrorCode::SerializationError);
            manager.record_recent_repo(&handle);
            assert!(manager.last_bookmark_store_error().is_some());
            assert_eq!(
                fs::read(&store_path).expect("read preserved corrupt file"),
                corrupt_payload,
                "corrupt bookmarks.json must remain byte-for-byte intact"
            );

            // 3. 未知 schemaVersion（例如未来版本 99）：返回明确错误且完整保留原文件
            let unknown_schema_payload = serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 99,
                "folders": [],
                "bookmarks": [],
                "recents": []
            }))
            .expect("serialize future schema JSON");
            fs::write(&store_path, &unknown_schema_payload)
                .expect("write future schema bookmarks.json");

            let schema_err = manager
                .list_bookmarks_async()
                .await
                .expect_err("unknown schemaVersion must be rejected");
            assert_eq!(schema_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                schema_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("bookmark_store_unsupported_schema_version")
            );
            assert!(manager.record_recent_repo_async(&handle).await.is_err());
            assert_eq!(
                fs::read(&store_path).expect("read preserved future schema file"),
                unknown_schema_payload,
                "unknown schema_version bookmarks.json must remain byte-for-byte intact"
            );

            // 4. sanitize_bookmark_store 绝不得擅自改写已有 schema_version
            let mut foreign_store = BookmarkStoreSnapshot {
                schema_version: 7,
                folders: Vec::new(),
                bookmarks: Vec::new(),
                recents: Vec::new(),
            };
            sanitize_bookmark_store(&mut foreign_store);
            assert_eq!(
                foreign_store.schema_version, 7,
                "sanitize_bookmark_store must never silently rewrite schema_version"
            );
        });
    }

    /// P0-06：独立 `RepoManager` 构造入口（`with_env_and_data_dir` / `with_env_data_dir_and_watcher_shared`）严格隔离，绝不回落或污染 `shared()` 与宿主目录
    #[test]
    fn p0_06_isolated_repo_manager_instances_do_not_leak_to_shared_or_host_data_dir() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p0-06-isolation");
            let data_dir_a = tmp.path().join("data-a");
            let data_dir_b = tmp.path().join("data-b");
            let repo_a = tmp.path().join("repo-a");
            let repo_b = tmp.path().join("repo-b");
            init_test_repo(&repo_a);
            init_test_repo(&repo_b);

            let watcher_a = crate::watcher::WatcherManager::new_shared();
            let watcher_b = crate::watcher::WatcherManager::new_shared();
            let mgr_a = RepoManager::with_env_data_dir_and_watcher_shared(
                EnvFixState::new(),
                &data_dir_a,
                Arc::clone(&watcher_a),
            );
            let mgr_b = RepoManager::with_env_data_dir_and_watcher_shared(
                EnvFixState::new(),
                &data_dir_b,
                Arc::clone(&watcher_b),
            );

            assert!(mgr_a.has_configured_data_dir());
            assert!(mgr_b.has_configured_data_dir());

            let open_a = mgr_a
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("iso-win-a".to_string()),
                    request_id: "req-iso-a".to_string(),
                })
                .await
                .expect("open repo A in isolated manager A");
            let open_b = mgr_b
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_b.to_string_lossy().into_owned(),
                    preferred_window_label: Some("iso-win-b".to_string()),
                    request_id: "req-iso-b".to_string(),
                })
                .await
                .expect("open repo B in isolated manager B");

            // 两隔离实例互相独立，且全局 RepoManager::shared() 与共享 watcher 注册表中均未注册这两座测试仓
            assert!(mgr_a.get_handle(&open_b.repo_id).is_err());
            assert!(mgr_b.get_handle(&open_a.repo_id).is_err());
            assert!(RepoManager::shared().get_handle(&open_a.repo_id).is_err());
            assert!(RepoManager::shared().get_handle(&open_b.repo_id).is_err());
            assert!(watcher_a.watched_repo_ids().is_empty());
            assert!(watcher_b.watched_repo_ids().is_empty());
            assert!(crate::watcher::RepoWatcherRegistry::shared()
                .get_watcher(&open_a.repo_id)
                .is_none());
            assert!(crate::watcher::RepoWatcherRegistry::shared()
                .get_watcher(&open_b.repo_id)
                .is_none());

            assert!(data_dir_a.join(BOOKMARK_STORE_FILE_NAME).is_file());
            assert!(data_dir_b.join(BOOKMARK_STORE_FILE_NAME).is_file());

            // 未显式配置 data_dir 的 RepoManager::new 绝不向宿主目录自动写入最近记录
            let unconfigured = RepoManager::new(EnvFixState::new());
            assert!(!unconfigured.has_configured_data_dir());
            assert!(unconfigured.configured_data_dir().is_none());
            let (unconf_handle, _) = unconfigured
                .open_repo_handle(&repo_a, None)
                .await
                .expect("open in unconfigured manager");
            unconfigured
                .try_record_recent_repo(&unconf_handle)
                .expect("unconfigured manager safely skips host persistence");
            assert!(!unconfigured.has_configured_data_dir());
        });
    }

    /// P1-01：两阶段开窗保留位全程覆盖 watcher 启动与建窗；建窗前并发请求返回 `ReservedConcurrent`，建窗失败彻底回滚且无脏最近记录
    #[test]
    fn p1_01_two_phase_open_reservation_covers_window_build_and_rolls_back_on_failure() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-01-two-phase");
            let data_dir = tmp.path().join("app-data");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);
            let sub_dir = repo_dir.join("nested");
            fs::create_dir_all(&sub_dir).expect("create nested dir");

            let watch_mgr = crate::watcher::WatcherManager::new_shared();
            let manager = RepoManager::with_env_data_dir_and_watcher_shared(
                EnvFixState::new(),
                &data_dir,
                Arc::clone(&watch_mgr),
            );

            // 1. 第一阶段：取得保留位并打开句柄，模拟正在启动 watcher 与构建真实 Webview 窗口
            let prep1 = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_dir.to_string_lossy().into_owned(),
                    preferred_window_label: Some("repo-window-build-1".to_string()),
                    request_id: "req-p1-01-a".to_string(),
                })
                .await
                .expect("begin_focus_or_open_repo must succeed");

            let pending = match prep1 {
                WindowFocusPreparation::ReservedNew(pending) => pending,
                other => panic!("expected ReservedNew, got {other:?}"),
            };
            let repo_id = pending.repo_id().to_string();
            let label = pending.window_label().to_string();
            assert_eq!(label, "repo-window-build-1");

            // 启动 watcher，但尚未 commit（模拟 WebviewWindowBuilder::build() 尚未完成）
            let watch_cfg = crate::watcher::WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher1 = watch_mgr
                .watch_repo(Arc::clone(pending.handle()), watch_cfg)
                .expect("start watcher during reserved open");
            assert!(watcher1.is_running());

            // 建窗提交前：尚未提交窗口绑定、尚未写入最近记录，且并发第二次请求必须拿到 ReservedConcurrent 而非 FocusedExisting
            assert_eq!(manager.repo_id_for_window(&label), None);
            assert!(manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks before commit")
                .recents
                .is_empty());

            let concurrent_prep = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: sub_dir.to_string_lossy().into_owned(),
                    preferred_window_label: Some("ignored-second".to_string()),
                    request_id: "req-p1-01-concurrent".to_string(),
                })
                .await
                .expect("concurrent request during open must return ReservedConcurrent");
            match concurrent_prep {
                WindowFocusPreparation::ReservedConcurrent { response } => {
                    assert_eq!(response.outcome, WindowFocusOutcome::ReservedConcurrent);
                    assert_eq!(response.window_label, label);
                    assert_eq!(response.repo_id, repo_id);
                    assert!(response.snapshot.is_none());
                }
                other => panic!("expected ReservedConcurrent while window building, got {other:?}"),
            }

            // 2. 模拟真实 Webview 建窗失败：执行回滚，保留位、未引用句柄与已启 watcher 全部回收且绝不残留最近记录
            let rolled_back = pending
                .rollback_and_wait()
                .await
                .expect("rollback must close freshly opened unreferenced handle");
            assert_eq!(rolled_back.repo_id, repo_id);
            assert!(!watcher1.is_running());
            assert!(watch_mgr.get_watcher(&repo_id).is_none());
            assert!(manager.get_handle(&repo_id).is_err());
            assert_eq!(manager.repo_id_for_window(&label), None);
            assert!(manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks after rollback")
                .recents
                .is_empty());

            // 3. 重新发起开窗并完整提交：验证 wait_repo_id_for_window 在 commit 后被唤醒并拿到精确绑定，之后请求收敛为 FocusedExisting
            let prep2 = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_dir.to_string_lossy().into_owned(),
                    preferred_window_label: Some(label.clone()),
                    request_id: "req-p1-01-retry".to_string(),
                })
                .await
                .expect("retry after rollback must succeed");
            let pending2 = match prep2 {
                WindowFocusPreparation::ReservedNew(p) => p,
                other => panic!("expected ReservedNew on retry, got {other:?}"),
            };

            let mgr_waiter = Arc::clone(&manager);
            let label_for_waiter = label.clone();
            let waiter_task =
                tokio::spawn(
                    async move { mgr_waiter.wait_repo_id_for_window(&label_for_waiter).await },
                );
            tokio::time::sleep(Duration::from_millis(15)).await;

            let committed = pending2
                .commit()
                .await
                .expect("commit after window build must succeed");
            assert_eq!(committed.outcome, WindowFocusOutcome::OpenedNew);
            assert_eq!(committed.window_label, label);
            assert_eq!(committed.repo_id, repo_id);
            assert!(committed.snapshot.is_some());

            let waited_repo = tokio::time::timeout(Duration::from_secs(3), waiter_task)
                .await
                .expect("wait_repo_id_for_window must wake on commit")
                .expect("join waiter task");
            assert_eq!(waited_repo.as_deref(), Some(repo_id.as_str()));
            assert_eq!(
                manager.repo_id_for_window(&label).as_deref(),
                Some(repo_id.as_str())
            );
            assert_eq!(
                manager
                    .list_bookmarks_async()
                    .await
                    .expect("list bookmarks after commit")
                    .recents
                    .len(),
                1
            );

            let prep3 = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: sub_dir.to_string_lossy().into_owned(),
                    preferred_window_label: None,
                    request_id: "req-p1-01-focus".to_string(),
                })
                .await
                .expect("subsequent open must focus existing");
            match prep3 {
                WindowFocusPreparation::FocusedExisting { response, .. } => {
                    assert_eq!(response.outcome, WindowFocusOutcome::FocusedExisting);
                    assert_eq!(response.window_label, label);
                    assert_eq!(response.repo_id, repo_id);
                }
                other => panic!("expected FocusedExisting after commit, got {other:?}"),
            }
        });
    }

    /// P1-02：首次解析冻结仓库身份传入打开与提交复核；期间 `.git` 指针漂移指向另一仓库时必须拒绝并回滚，绝不混配快照与绑定键
    #[test]
    fn p1_02_focus_or_open_rejects_identity_drift_between_resolve_and_open_or_commit() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-02-open-drift");
            let data_dir = tmp.path().join("app-data");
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

            let watch_mgr = crate::watcher::WatcherManager::new_shared();
            let manager = RepoManager::with_env_data_dir_and_watcher_shared(
                EnvFixState::new(),
                &data_dir,
                Arc::clone(&watch_mgr),
            );

            // 场景 1：在保留位获取后、open_repo_handle 前 `.git` 指针漂移到仓 B -> 拒绝 StaleState，不留窗口绑定与最近记录
            let dot_git_a = repo_a.join(".git");
            let ptr_b_1 = pointer_b.clone();
            let drift_err_1 = manager
                .focus_or_open_repo_with_hook(
                    WindowFocusRequest {
                        path: repo_a.to_string_lossy().into_owned(),
                        preferred_window_label: Some("win-drift-1".to_string()),
                        request_id: "req-drift-1".to_string(),
                    },
                    Some(move || async move {
                        fs::write(&dot_git_a, &ptr_b_1)
                            .expect("swap .git pointer to repo B after reserve");
                    }),
                )
                .await
                .expect_err("identity drift between resolve and open must fail with StaleState");
            assert_eq!(drift_err_1.code, AppErrorCode::StaleState);
            assert!(manager.list_open_repo_ids().is_empty());
            assert_eq!(manager.repo_id_for_window("win-drift-1"), None);
            assert!(manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks after drift 1")
                .recents
                .is_empty());

            // 场景 2：恢复仓 A，两阶段打开取得 ReservedNew 后、commit() 前发生漂移 -> commit() 拒绝 StaleState 并自动回滚
            fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
            let prep = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-drift-2".to_string()),
                    request_id: "req-drift-2".to_string(),
                })
                .await
                .expect("begin open repo A");
            let pending = match prep {
                WindowFocusPreparation::ReservedNew(p) => p,
                other => panic!("expected ReservedNew, got {other:?}"),
            };
            fs::write(repo_a.join(".git"), &pointer_b)
                .expect("swap .git pointer to repo B before commit");
            let drift_err_2 = pending
                .commit()
                .await
                .expect_err("commit must reject identity drift with StaleState");
            assert_eq!(drift_err_2.code, AppErrorCode::StaleState);
            assert!(manager.list_open_repo_ids().is_empty());
            assert!(watch_mgr.watched_repo_ids().is_empty());
            assert_eq!(manager.repo_id_for_window("win-drift-2"), None);
            assert!(manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks after drift 2")
                .recents
                .is_empty());
        });
    }

    /// P1-03 & P1-05：同窗从仓 A 切换到仓 B 时原子释放无引用旧仓 A 的句柄、会话与 watcher，且有其他窗口引用时不误关
    #[test]
    fn p1_03_window_switch_and_atomic_release_free_unreferenced_repo_and_watcher() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-03-window-switch");
            let data_dir = tmp.path().join("app-data");
            let repo_a = tmp.path().join("repo-a");
            let repo_b = tmp.path().join("repo-b");
            init_test_repo(&repo_a);
            init_test_repo(&repo_b);

            let watch_mgr = crate::watcher::WatcherManager::new_shared();
            let manager = RepoManager::with_env_data_dir_and_watcher_shared(
                EnvFixState::new(),
                &data_dir,
                Arc::clone(&watch_mgr),
            );

            let (handle_a, _) = manager
                .open_repo_handle(&repo_a, None)
                .await
                .expect("open repo A");
            let (handle_b, _) = manager
                .open_repo_handle(&repo_b, None)
                .await
                .expect("open repo B");
            let id_a = handle_a.repo_id().to_string();
            let id_b = handle_b.repo_id().to_string();

            let cfg = crate::watcher::WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher_a = watch_mgr
                .watch_repo(Arc::clone(&handle_a), cfg.clone())
                .expect("watch A");
            let watcher_b = watch_mgr
                .watch_repo(Arc::clone(&handle_b), cfg)
                .expect("watch B");

            // 绑定 win-main -> 仓 A
            assert!(manager
                .bind_window_repo_and_release_previous("win-main", &id_a)
                .is_none());
            assert_eq!(
                manager.repo_id_for_window("win-main").as_deref(),
                Some(id_a.as_str())
            );

            // 同窗切到仓 B：仓 A 失去最后引用，同一临界区原子摘除仓 A 会话、句柄与 watcher_a
            let closed_a = manager
                .bind_window_repo_and_release_previous("win-main", &id_b)
                .expect("switching window away from unreferenced repo A must close repo A");
            assert_eq!(closed_a.repo_id, id_a);
            assert!(handle_a.is_closed());
            assert!(manager.get_handle(&id_a).is_err());
            assert!(watch_mgr.get_watcher(&id_a).is_none());
            closed_a.wait_for_watcher_stop().await;
            assert!(!watcher_a.is_running());

            // 仓 B 与 watcher_b 保持存活并绑定在 win-main
            assert!(handle_b.is_session_active());
            assert_eq!(
                manager.repo_id_for_window("win-main").as_deref(),
                Some(id_b.as_str())
            );
            assert!(watcher_b.is_running());

            // 仓 B 再增加第二个窗口引用 win-extra：释放 win-main 时因仍被引用不关闭仓 B，释放 win-extra 后原子关闭
            assert!(manager
                .bind_window_repo_and_release_previous("win-extra", &id_b)
                .is_none());
            assert!(manager
                .release_window_and_close_session("win-main")
                .is_none());
            assert!(watcher_b.is_running());

            let closed_b = manager
                .release_window_and_close_session("win-extra")
                .expect("releasing last window for repo B must close repo B");
            assert_eq!(closed_b.repo_id, id_b);
            assert!(handle_b.is_closed());
            closed_b.wait_for_watcher_stop().await;
            assert!(!watcher_b.is_running());
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    /// P1-07：打开会话引入全局单调代次与原子关闭标记；关仓先使会话失效，重开分配严格递增新代次且旧令牌永久失效
    #[test]
    fn p1_07_closed_session_token_invalidates_generation_and_isolates_reopen() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-07-session-token");
            let data_dir = tmp.path().join("app-data");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::with_data_dir(&data_dir);
            let (h1, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo session 1");
            let repo_id = h1.repo_id().to_string();
            let gen1 = h1.session_generation();
            let tok1 = h1.session_token();
            let closed_flag1 = tok1.closed_flag();

            assert!(gen1 >= 1);
            assert_eq!(tok1.repo_id(), repo_id);
            assert_eq!(tok1.session_generation(), gen1);
            assert!(tok1.is_active());
            assert!(!tok1.is_closed());
            assert!(!closed_flag1.load(Ordering::Acquire));
            assert!(h1.is_session_active());
            assert!(h1.is_session_token_current(&tok1));
            assert!(manager.is_session_active(&repo_id, gen1));

            // 模拟在途只读 Commit Diff 仍持有旧 Arc<RepoHandle> 克隆时关闭仓库
            let inflight_handle = Arc::clone(&h1);
            let closed = manager
                .close_repo_session(&repo_id)
                .expect("close session 1");
            assert_eq!(closed.session_generation, gen1);
            assert!(tok1.is_closed());
            assert!(!tok1.is_active());
            assert!(closed_flag1.load(Ordering::Acquire));
            assert!(h1.is_closed());
            assert!(inflight_handle.is_closed());
            assert!(!inflight_handle.is_session_token_current(&tok1));
            assert!(!manager.is_session_active(&repo_id, gen1));

            // 立即重开同一仓库（此时无在途写任务，仅有旧只读句柄存活）：必须签发全新句柄与严格递增新代次，旧令牌永久保持关闭
            let (h2, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("reopen repo session 2");
            let gen2 = h2.session_generation();
            let tok2 = h2.session_token();
            assert!(!Arc::ptr_eq(&inflight_handle, &h2));
            assert!(gen2 > gen1);
            assert!(tok1.is_closed());
            assert!(inflight_handle.is_closed());
            assert!(!h2.is_session_token_current(&tok1));
            assert!(!manager.is_session_active(&repo_id, gen1));
            assert!(tok2.is_active());
            assert!(h2.is_session_active());
            assert!(h2.is_session_token_current(&tok2));
            assert!(manager.is_session_active(&repo_id, gen2));
        });
    }

    /// P1-08：应用数据目录先规范化并完成 Git 仓库边界校验，再允许创建目录或写探针；指向仓库时零目录创建与零文件写入
    #[test]
    fn p1_08_data_dir_validation_precedes_directory_creation_and_probe_writes() {
        let tmp = TestTempDir::new("p1-08-validate-before-write");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let inside_new_nested = repo_dir.join("never-created-sub").join("app-data");

        assert!(
            !is_app_data_dir_writable(&repo_dir),
            "git repo root must be rejected before creating any probe file"
        );
        assert!(
            !is_app_data_dir_writable(&inside_new_nested),
            "nested nonexistent dir inside git repo must be rejected before create_dir_all"
        );
        assert!(
            !repo_dir.join("never-created-sub").exists(),
            "create_dir_all must not run before repo boundary validation"
        );

        let probe_leftover = fs::read_dir(&repo_dir)
            .expect("list repo dir")
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".turret-dir-probe-")
            });
        assert!(
            !probe_leftover,
            "no probe file may ever be written inside a git repository"
        );

        let mgr = RepoManager::with_data_dir(&inside_new_nested);
        let err = mgr
            .list_bookmarks()
            .expect_err("bookmark listing with data_dir inside repo must fail");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert!(!repo_dir.join("never-created-sub").exists());
    }

    /// P1-09：添加书签必须经真实 Git 身份校验拒绝伪仓库；书签摘要严格匹配保存的规范 gitdir，探测失败返回 `None` 绝不向上发现父仓或伪造 `dirty=false`
    #[test]
    fn p1_09_bookmarks_require_real_git_repo_and_summary_blocks_parent_escalation_or_fake_clean() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-09-real-git-bookmarks");
            let data_dir = tmp.path().join("app-data");
            let manager = RepoManager::with_data_dir(&data_dir);

            // 1. 仅含空 `.git` 目录的伪仓库必须被拒绝（同步与异步均拒绝）
            let empty_dot_git_repo = tmp.path().join("fake-empty-git");
            fs::create_dir_all(empty_dot_git_repo.join(".git")).expect("create empty .git dir");
            assert_eq!(
                manager
                    .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                        name: "Fake Empty".to_string(),
                        worktree_path: empty_dot_git_repo.to_string_lossy().into_owned(),
                        folder_id: None,
                    })
                    .expect_err("empty .git dir must be rejected")
                    .code,
                AppErrorCode::InvalidInput
            );
            assert_eq!(
                manager
                    .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                        name: "Fake Empty Async".to_string(),
                        worktree_path: empty_dot_git_repo.to_string_lossy().into_owned(),
                        folder_id: None,
                    })
                    .await
                    .expect_err("async add on empty .git dir must be rejected")
                    .code,
                AppErrorCode::InvalidInput
            );

            // 即使伪造了完整目录结构（HEAD/objects/refs）但 HEAD 内容非法，也必须被真实 Git rev-parse 校验拒绝
            let partial_fake = tmp.path().join("fake-partial-git");
            fs::create_dir_all(partial_fake.join(".git").join("objects"))
                .expect("create partial .git/objects");
            fs::create_dir_all(partial_fake.join(".git").join("refs"))
                .expect("create partial .git/refs");
            fs::write(partial_fake.join(".git").join("HEAD"), "not-a-valid-head\n")
                .expect("write fake HEAD");
            assert_eq!(
                manager
                    .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                        name: "Fake Partial".to_string(),
                        worktree_path: partial_fake.to_string_lossy().into_owned(),
                        folder_id: None,
                    })
                    .await
                    .expect_err("corrupt fake .git dir must be rejected")
                    .code,
                AppErrorCode::InvalidInput
            );

            // 2. 父仓内嵌套子仓：加入子仓书签后删除子仓 `.git`，摘要必须返回 None，绝不向上发现父仓
            let parent_repo = tmp.path().join("parent-repo");
            init_test_repo(&parent_repo);
            let child_repo = parent_repo.join("child-repo");
            init_test_repo(&child_repo);

            let added = manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: "Child Repo".to_string(),
                    worktree_path: child_repo.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect("valid nested child repo bookmark must succeed");
            assert_eq!(added.bookmarks.len(), 1);
            assert!(
                added.bookmarks[0].summary.is_some(),
                "valid child repo must initially produce summary"
            );

            fs::remove_dir_all(child_repo.join(".git")).expect("remove child .git");
            let after_remove_child_git = manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks after child .git removed");
            assert_eq!(
                after_remove_child_git.bookmarks[0].summary, None,
                "bookmark summary must return None instead of escalating to parent repo"
            );

            // 3. 书签仓库元数据损坏导致 Git 状态探测失败时，summary 必须为 None，绝不伪造 dirty=false
            let broken_repo = tmp.path().join("broken-repo");
            init_test_repo(&broken_repo);
            let after_add_broken = manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: "Broken Repo".to_string(),
                    worktree_path: broken_repo.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect("add broken_repo initially");
            let broken_id = after_add_broken
                .bookmarks
                .iter()
                .find(|b| b.name == "Broken Repo")
                .map(|b| b.id.clone())
                .expect("find broken bookmark");

            // 破坏 HEAD 使真实 Git 校验与 status 探测失败
            fs::write(broken_repo.join(".git").join("HEAD"), "corrupted-head\n")
                .expect("corrupt HEAD");
            let after_corrupt = manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks with corrupted repo");
            let broken_entry = after_corrupt
                .bookmarks
                .iter()
                .find(|b| b.id == broken_id)
                .expect("broken bookmark remains in store");
            assert_eq!(
                broken_entry.summary, None,
                "failed git probe must return None instead of fabricating dirty=false"
            );
        });
    }

    /// P1-10：非空校验使用 `trim()`，真正的路径解析、开窗、书签收藏与去重必须完整保留原始路径前后空格
    #[test]
    fn p1_10_original_paths_with_trailing_spaces_are_preserved_and_deduplicated_distinctly() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-10-preserve-spaces");
            let data_dir = tmp.path().join("app-data");
            let manager = RepoManager::with_data_dir(&data_dir);

            // 纯空白路径在所有平台均应返回 InvalidInput
            assert_eq!(
                manager
                    .focus_or_open_repo_async(WindowFocusRequest {
                        path: "   \t ".to_string(),
                        preferred_window_label: None,
                        request_id: "req-blank".to_string(),
                    })
                    .await
                    .expect_err("whitespace-only path must fail")
                    .code,
                AppErrorCode::InvalidInput
            );
            assert_eq!(
                manager
                    .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                        name: "Blank".to_string(),
                        worktree_path: "   ".to_string(),
                        folder_id: None,
                    })
                    .expect_err("whitespace-only bookmark path must fail")
                    .code,
                AppErrorCode::InvalidInput
            );

            if platform::current_platform() == PlatformTarget::Windows {
                return;
            }

            // POSIX 上 `repo` 与 `repo `（尾随空格）是两个截然不同的真实仓库目录
            let repo_plain = tmp.path().join("repo");
            let repo_spaced = tmp.path().join("repo ");
            init_test_repo(&repo_plain);
            init_test_repo(&repo_spaced);

            assert_ne!(
                canonical_dedup_key(&repo_plain.to_string_lossy()),
                canonical_dedup_key(&repo_spaced.to_string_lossy()),
                "canonical_dedup_key must not trim significant trailing spaces"
            );

            let open_plain = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_plain.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-plain".to_string()),
                    request_id: "req-plain".to_string(),
                })
                .await
                .expect("open plain repo");
            let open_spaced = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: repo_spaced.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-spaced".to_string()),
                    request_id: "req-spaced".to_string(),
                })
                .await
                .expect("open trailing-space repo");

            assert_ne!(open_plain.repo_id, open_spaced.repo_id);
            assert_ne!(open_plain.window_label, open_spaced.window_label);
            assert!(open_spaced.canonical_worktree_path.ends_with("repo "));

            let _ = manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: "Plain".to_string(),
                    worktree_path: repo_plain.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect("add plain bookmark");
            let store = manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: "Spaced".to_string(),
                    worktree_path: repo_spaced.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect("add trailing-space bookmark");

            assert_eq!(
                store.bookmarks.len(),
                2,
                "plain and trailing-space repos must not collide in bookmark deduplication"
            );
            assert_eq!(
                store.recents.len(),
                2,
                "plain and trailing-space repos must both be recorded in recents"
            );
            assert!(store
                .bookmarks
                .iter()
                .any(|bm| bm.worktree_path.ends_with("repo ") && bm.summary.is_some()));
        });
    }

    /// P2-07：异步书签读写与并发受监管摘要探测不阻塞 Tokio 工作线程，且受超时保护绝不伪造干净摘要
    #[test]
    fn p2_07_async_bookmarks_and_summary_are_nonblocking_with_bounded_timeout() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p2-07-async-bookmarks");
            let data_dir = tmp.path().join("app-data");
            let manager = RepoManager::with_data_dir(&data_dir);

            // 创建 5 个仓库（超过最大并发上限 4，验证 Semaphore 有界并发调度）
            let mut repo_paths = Vec::new();
            for idx in 0..5usize {
                let dir = tmp.path().join(format!("repo-{idx}"));
                init_test_repo(&dir);
                if idx % 2 == 1 {
                    fs::write(dir.join("dirty.txt"), "uncommitted\n").expect("write dirty file");
                }
                repo_paths.push(dir);
            }

            for (idx, path) in repo_paths.iter().enumerate() {
                let _ = manager
                    .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                        name: format!("Repo {idx}"),
                        worktree_path: path.to_string_lossy().into_owned(),
                        folder_id: None,
                    })
                    .await
                    .expect("async add bookmark");
            }

            let listed = manager
                .list_bookmarks_async()
                .await
                .expect("async list bookmarks");
            assert_eq!(listed.bookmarks.len(), 5);
            for (idx, bm) in listed.bookmarks.iter().enumerate() {
                let summary = bm
                    .summary
                    .as_ref()
                    .expect("each reachable repo must compute summary");
                assert_eq!(summary.head_ref.as_deref(), Some("refs/heads/main"));
                assert_eq!(summary.dirty, idx % 2 == 1);
            }

            // 极短超时边界：即使探测超时导致无法获取状态，脏仓库也绝不能被伪造为 Some(dirty=false)
            manager.set_bookmark_summary_timeout(Duration::from_nanos(1));
            let timed = manager
                .list_bookmarks_async()
                .await
                .expect("list_bookmarks_async must not hang or panic on tight timeout");
            assert_eq!(timed.bookmarks.len(), 5);
            for (idx, bm) in timed.bookmarks.iter().enumerate() {
                if idx % 2 == 1 {
                    if let Some(ref summary) = bm.summary {
                        assert!(
                            summary.dirty,
                            "dirty repo must never be fabricated as clean when timeout is tight"
                        );
                    }
                }
            }
        });
    }

    /// P2-09：linked worktree 的 `<worktree>/.git` 普通指针文件别名可正确解析、复核身份并与 worktree 根目录去重
    #[test]
    fn p2_09_linked_worktree_dot_git_file_alias_resolves_and_deduplicates() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p2-09-linked-wt-dot-git");
            let data_dir = tmp.path().join("app-data");
            let main_repo = tmp.path().join("main-repo");
            init_test_repo(&main_repo);

            let linked_wt = tmp.path().join("linked-wt");
            let linked_wt_str = linked_wt.to_string_lossy().into_owned();
            run_git(
                &main_repo,
                &["worktree", "add", "-b", "feat/p2-09", &linked_wt_str],
            );

            let dot_git_file = linked_wt.join(".git");
            assert!(
                dot_git_file.is_file(),
                "linked worktree .git entry must be a regular pointer file"
            );

            let from_root =
                resolve_canonical_repo_paths(&linked_wt).expect("resolve linked worktree root");
            let from_dot_git_file = resolve_canonical_repo_paths(&dot_git_file)
                .expect("resolve linked worktree .git pointer file alias");
            assert_eq!(from_root, from_dot_git_file);
            assert!(from_dot_git_file.is_linked_worktree);

            let manager = RepoManager::with_data_dir(&data_dir);
            let open_main = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: main_repo.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-p2-09-main".to_string()),
                    request_id: "req-p2-09-main".to_string(),
                })
                .await
                .expect("open main repo");
            let open_wt = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: linked_wt.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-p2-09-wt".to_string()),
                    request_id: "req-p2-09-wt".to_string(),
                })
                .await
                .expect("open linked worktree root");
            assert_ne!(open_wt.repo_id, open_main.repo_id);

            // 使用 linked worktree 的 `.git` 指针文件别名再次打开 -> 聚焦同一窗口并复用同一 repo_id
            let focus_via_dot_git = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: dot_git_file.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-p2-09-should-not-open".to_string()),
                    request_id: "req-p2-09-dot-git".to_string(),
                })
                .await
                .expect("focus via linked worktree .git file alias must succeed");
            assert_eq!(
                focus_via_dot_git.outcome,
                WindowFocusOutcome::FocusedExisting
            );
            assert_eq!(focus_via_dot_git.window_label, open_wt.window_label);
            assert_eq!(focus_via_dot_git.repo_id, open_wt.repo_id);
            assert_eq!(
                focus_via_dot_git.canonical_worktree_path,
                open_wt.canonical_worktree_path
            );
            assert_eq!(
                focus_via_dot_git.canonical_git_dir_path,
                open_wt.canonical_git_dir_path
            );

            // 非法内容的 `.git` 文件与普通非 `.git` 文件均必须返回 InvalidInput
            let bad_dir = tmp.path().join("bad-dot-git");
            fs::create_dir_all(&bad_dir).expect("create bad dir");
            let bad_dot_git = bad_dir.join(".git");
            fs::write(&bad_dot_git, "not a gitdir pointer\n").expect("write invalid .git file");
            assert_eq!(
                resolve_canonical_repo_paths(&bad_dot_git)
                    .expect_err("invalid .git file must fail")
                    .code,
                AppErrorCode::InvalidInput
            );
            assert_eq!(
                resolve_canonical_repo_paths(&linked_wt.join("README.md"))
                    .expect_err("regular non-.git file must fail")
                    .code,
                AppErrorCode::InvalidInput
            );
        });
    }

    /// R1-P1-08：排队等待写锁期间收到取消信号时必须立即中断排队并返回 `Cancelled`，
    /// 绝不死等前序写操作完成，也绝不在前序写操作推进版本后误报 `StaleState`
    #[test]
    fn r1_p1_08_queued_write_cancels_immediately_without_waiting_or_stale_state() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("r1-p1-08-queued-cancel");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert_eq!(init_snap.state_version, 1);

            let w1_entered = Arc::new(Notify::new());
            let w1_release = Arc::new(Notify::new());
            let w1_entered_cb = Arc::clone(&w1_entered);
            let w1_release_cb = Arc::clone(&w1_release);
            let h1 = Arc::clone(&handle);

            let w1_task = tokio::spawn(async move {
                h1.execute_write(
                    WriteOpRequest::new("op-w1-hold-lock").with_expected_versions(Some(1), None),
                    None,
                    move |ctx| async move {
                        w1_entered_cb.notify_one();
                        w1_release_cb.notified().await;
                        fs::write(ctx.worktree_root.join("w1-held.txt"), "held\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        Ok("w1-done")
                    },
                )
                .await
            });

            tokio::time::timeout(Duration::from_secs(3), w1_entered.notified())
                .await
                .expect("w1 must acquire write lock");

            let cancel_w2 = CancellationToken::new();
            let cancel_w2_task = cancel_w2.clone();
            let w2_ran = Arc::new(AtomicBool::new(false));
            let w2_ran_cb = Arc::clone(&w2_ran);
            let h2 = Arc::clone(&handle);

            let w2_task = tokio::spawn(async move {
                h2.execute_write(
                    WriteOpRequest::new("op-w2-queued").with_expected_versions(Some(1), None),
                    Some(&cancel_w2_task),
                    move |_ctx| async move {
                        w2_ran_cb.store(true, Ordering::SeqCst);
                        Ok("w2-should-not-run")
                    },
                )
                .await
            });

            // 确认 w2 已进入写队列等待（active_write_count == 2）
            let queue_deadline = Instant::now() + Duration::from_secs(2);
            while handle.coordinator.active_write_count.load(Ordering::SeqCst) < 2 {
                assert!(
                    Instant::now() < queue_deadline,
                    "w2 must enter write queue behind w1"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            // 在 w1 尚未释放写锁时取消 w2：w2 必须立刻退出排队返回 Cancelled，绝不等待 w1 或误报 StaleState
            cancel_w2.cancel();
            let w2_err = tokio::time::timeout(Duration::from_secs(2), w2_task)
                .await
                .expect("queued write must abort immediately on cancel without waiting for w1")
                .expect("join w2 task")
                .expect_err("cancelled queued write must return Err(Cancelled)");
            assert_eq!(w2_err.code, AppErrorCode::Cancelled);
            assert_eq!(w2_err.operation_id.as_deref(), Some("op-w2-queued"));
            assert!(!w2_ran.load(Ordering::SeqCst));

            // 放行 w1，验证 w1 正常完成推进版本
            w1_release.notify_one();
            let w1_out = tokio::time::timeout(Duration::from_secs(3), w1_task)
                .await
                .expect("w1 must finish")
                .expect("join w1")
                .expect("w1 must succeed");
            assert_eq!(w1_out.value, "w1-done");
            assert_eq!(w1_out.snapshot.state_version, 2);
        });
    }

    /// R1-P1-10：验证 `execute_write_for_session_with_post_publish` 在 `post_publish` 期间持续持有写锁（阻挡并发写插队），
    /// 且写入已成功但写后重扫失败时将重扫错误透传给 `post_publish`（同时置 `needs_recovery = true`）
    #[test]
    fn r1_p1_10_execute_write_for_session_with_post_publish_holds_lock_and_surfaces_rescan_error() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("r1-p1-10-post-publish-lock");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            let tok = handle.session_token();
            let _ = handle.env_state();

            // 1. 正常重扫路径：post_publish 期间写锁不释放，并发写 W2 被严格挡在锁外
            let in_post_publish = Arc::new(Notify::new());
            let release_post_publish = Arc::new(Notify::new());
            let in_pp_cb = Arc::clone(&in_post_publish);
            let rel_pp_cb = Arc::clone(&release_post_publish);
            let h1 = Arc::clone(&handle);
            let tok1 = Arc::clone(&tok);

            let w1_task = tokio::spawn(async move {
                h1.execute_write_for_session_with_post_publish(
                    WriteOpRequest::new("op-p1-10-w1")
                        .with_expected_versions(Some(init_snap.state_version), None),
                    &tok1,
                    None,
                    |ctx| async move {
                        fs::write(ctx.worktree_root.join("p1_10.txt"), "synced\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        Ok("sync-ok")
                    },
                    move |val, published_snap, rescan_err| async move {
                        assert!(rescan_err.is_none());
                        in_pp_cb.notify_one();
                        rel_pp_cb.notified().await;
                        // 在释锁前复核最新快照版本与传入 published_snap 完全一致，绝未被其他写操作插队推进
                        Ok(((val, published_snap.state_version), published_snap))
                    },
                )
                .await
            });

            tokio::time::timeout(Duration::from_secs(3), in_post_publish.notified())
                .await
                .expect("w1 must enter post_publish");

            let w2_entered = Arc::new(AtomicBool::new(false));
            let w2_entered_cb = Arc::clone(&w2_entered);
            let h2 = Arc::clone(&handle);
            let w2_task = tokio::spawn(async move {
                h2.execute_write(
                    WriteOpRequest::new("op-p1-10-w2"),
                    None,
                    move |_ctx| async move {
                        w2_entered_cb.store(true, Ordering::SeqCst);
                        Ok("w2-after-pp")
                    },
                )
                .await
            });

            tokio::time::sleep(Duration::from_millis(35)).await;
            assert!(
                !w2_entered.load(Ordering::SeqCst),
                "second write must remain blocked until post_publish completes and releases write lock"
            );

            release_post_publish.notify_one();
            let w1_out = w1_task
                .await
                .expect("join w1")
                .expect("w1 with post_publish must succeed");
            assert_eq!(w1_out.value.0, "sync-ok");
            assert_eq!(w1_out.value.1, w1_out.snapshot.state_version);
            assert_eq!(w1_out.snapshot.state_version, 2);

            let w2_out = w2_task
                .await
                .expect("join w2")
                .expect("w2 must run after w1 releases lock");
            assert!(w2_entered.load(Ordering::SeqCst));
            assert_eq!(w2_out.snapshot.state_version, 3);

            // 2. 写成功但写后重扫失败路径：post_publish 收到 Some(rescan_err) 并可返回刷新失败标记的成功结果，同时置 needs_recovery
            let head_path = handle.git_dir().join("HEAD");
            let head_bak = handle.git_dir().join("HEAD.bak");
            let head_path_restore = head_path.clone();
            let head_bak_restore = head_bak.clone();
            let refresh_failed_outcome = handle
                .execute_write_for_session_with_post_publish(
                    WriteOpRequest::new("op-p1-10-rescan-fail")
                        .with_expected_versions(Some(w2_out.snapshot.state_version), None),
                    &tok,
                    None,
                    |ctx| async move {
                        fs::rename(ctx.git_dir.join("HEAD"), ctx.git_dir.join("HEAD.bak"))
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        Ok("remote-push-already-succeeded")
                    },
                    move |val, fallback_snap, rescan_err| async move {
                        let had_rescan_err = rescan_err.is_some();
                        fs::rename(&head_bak_restore, &head_path_restore)
                            .expect("restore HEAD after observing rescan failure");
                        Ok(((val, had_rescan_err), fallback_snap))
                    },
                )
                .await
                .expect("post_publish must allow successful write to surface refresh failure");
            assert_eq!(refresh_failed_outcome.value.0, "remote-push-already-succeeded");
            assert!(
                refresh_failed_outcome.value.1,
                "post_publish must receive Some(rescan_err) when post-write rescan fails"
            );
            assert!(
                handle.needs_recovery(),
                "needs_recovery must still be set when post-write rescan fails"
            );

            let _ = handle
                .recover_snapshot(None)
                .await
                .expect("recover_snapshot after restoring HEAD");
            assert!(!handle.needs_recovery());
        });
    }

    /// R1-P1-11：旧会话写操作排队期间若所属会话关闭并重开新会话，旧会话排队操作立即唤醒中止且绝不执行，新会话操作正常成功
    #[test]
    fn r1_p1_11_session_token_close_aborts_queued_old_session_write_without_affecting_reopened() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("r1-p1-11-session-queue");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            let (h1, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open session 1");
            let repo_id = h1.repo_id().to_string();
            let tok1 = h1.session_token();

            let w1_entered = Arc::new(Notify::new());
            let w1_release = Arc::new(Notify::new());
            let w1_entered_cb = Arc::clone(&w1_entered);
            let w1_release_cb = Arc::clone(&w1_release);
            let h1_active = Arc::clone(&h1);
            let w1_task = tokio::spawn(async move {
                h1_active
                    .execute_write(
                        WriteOpRequest::new("op-s1-active"),
                        None,
                        move |_ctx| async move {
                            w1_entered_cb.notify_one();
                            w1_release_cb.notified().await;
                            Ok("s1-active-done")
                        },
                    )
                    .await
            });

            tokio::time::timeout(Duration::from_secs(3), w1_entered.notified())
                .await
                .expect("w1 must hold write lock");

            // 在旧会话 tok1 上入队一个等待写锁的写操作
            let old_queued_ran = Arc::new(AtomicBool::new(false));
            let old_queued_ran_cb = Arc::clone(&old_queued_ran);
            let h1_queued = Arc::clone(&h1);
            let tok1_queued = Arc::clone(&tok1);
            let old_queued_task = tokio::spawn(async move {
                h1_queued
                    .execute_write_for_session_with_post_publish(
                        WriteOpRequest::new("op-s1-queued"),
                        &tok1_queued,
                        None,
                        move |_ctx| async move {
                            old_queued_ran_cb.store(true, Ordering::SeqCst);
                            Ok(())
                        },
                        |val, snap, _| async move { Ok((val, snap)) },
                    )
                    .await
            });

            let queue_deadline = Instant::now() + Duration::from_secs(2);
            while h1.coordinator.active_write_count.load(Ordering::SeqCst) < 2 {
                assert!(
                    Instant::now() < queue_deadline,
                    "old queued write must enqueue"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            // 关闭旧会话并立即重开同仓库，获得新会话 tok2
            let closed = manager
                .close_repo_session(&repo_id)
                .expect("close session 1");
            assert_eq!(closed.session_generation, tok1.session_generation());
            assert!(tok1.is_closed());

            // 旧会话排队写操作必须在 w1 尚未释放锁时就立刻唤醒退出，绝不执行闭包
            let old_err = tokio::time::timeout(Duration::from_secs(2), old_queued_task)
                .await
                .expect("queued old-session write must abort immediately when session closes")
                .expect("join old queued task")
                .expect_err("old-session queued write must fail");
            assert_eq!(old_err.code, AppErrorCode::StaleState);
            assert!(!old_queued_ran.load(Ordering::SeqCst));

            // 重开新会话并提交新会话写操作，放行 w1 后新会话操作正常成功
            let (h2, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("reopen session 2");
            let tok2 = h2.session_token();
            assert!(tok2.session_generation() > tok1.session_generation());

            w1_release.notify_one();
            let _ = w1_task
                .await
                .expect("join w1")
                .expect("w1 active write finishes cleanly");

            let new_out = h2
                .execute_write_for_session_with_post_publish(
                    WriteOpRequest::new("op-s2-new"),
                    &tok2,
                    None,
                    |_ctx| async move { Ok("s2-ok") },
                    |val, snap, rescan_err| async move {
                        assert!(rescan_err.is_none());
                        Ok((val, snap))
                    },
                )
                .await
                .expect("new session write must succeed");
            assert_eq!(new_out.value, "s2-ok");
        });
    }

    /// C-R1-P1-04 & P1-10：验证 `mark_post_write_refresh_failure` 置位 `needs_recovery` 并阻断恢复前后续写入，
    /// `build_rescan_failure_error` 保留主错误的 `writeSucceeded: true`，以及 `git_env_overrides` 在管理器与句柄间共享透传
    #[test]
    fn c_r1_p1_04_and_p1_10_post_write_refresh_failure_blocks_subsequent_writes_and_preserves_flags(
    ) {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("c-r1-p1-04-refresh-failure");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new_shared(EnvFixState::new());
            manager.set_git_env_overrides(vec![(
                OsString::from("GIT_CONFIG_NOSYSTEM"),
                OsString::from("1"),
            )]);
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert_eq!(
                handle.git_env_overrides(),
                vec![(OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"))]
            );
            assert!(!handle.needs_recovery());

            // 1. 标记写后刷新失败后，必须置位 needs_recovery 并阻止后续写操作重复执行
            let refresh_err = AppError::io_error("simulated list_refs failure after branch write");
            let (fb_state, fb_index) =
                handle.mark_post_write_refresh_failure("op-branch-refs-fail", &refresh_err);
            assert_eq!(fb_state, init_snap.state_version);
            assert_eq!(fb_index, init_snap.index_version);
            assert!(handle.needs_recovery());
            let rec = handle.recovery_state();
            assert!(rec.needs_recovery);
            assert_eq!(
                rec.last_failed_op_id.as_deref(),
                Some("op-branch-refs-fail")
            );
            assert!(rec
                .rescan_error
                .as_deref()
                .is_some_and(|m| m.contains("simulated list_refs failure")));

            let blocked_ran = Arc::new(AtomicBool::new(false));
            let blocked_ran_cb = Arc::clone(&blocked_ran);
            let blocked_err = handle
                .execute_write(
                    WriteOpRequest::new("op-subsequent-write-must-block")
                        .with_expected_versions(Some(fb_state), None),
                    None,
                    move |_ctx| async move {
                        blocked_ran_cb.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .await
                .expect_err("subsequent write must be blocked until recovery succeeds");
            assert_eq!(blocked_err.code, AppErrorCode::StaleState);
            assert!(!blocked_ran.load(Ordering::SeqCst));
            assert_eq!(
                blocked_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("needsRecovery"))
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );

            // 2. recover_snapshot 成功后清除 needs_recovery 并允许新写入
            let recovered = handle
                .recover_snapshot(None)
                .await
                .expect("recover_snapshot must clear needs_recovery");
            assert!(!handle.needs_recovery());
            assert!(recovered.state_version > fb_state);

            let resumed = handle
                .execute_write(
                    WriteOpRequest::new("op-after-recovery")
                        .with_expected_versions(Some(recovered.state_version), None),
                    None,
                    |_ctx| async move { Ok("resumed-ok") },
                )
                .await
                .expect("write after recovery must succeed");
            assert_eq!(resumed.value, "resumed-ok");

            // 3. build_rescan_failure_error 在主错误（如 post-checkout Hook 失败）已标明 writeSucceeded: true 时绝不覆写为 false
            let post_checkout_err = AppError::hook_failed(
                "checkout switched HEAD but post-checkout hook failed",
                Some(1),
                Some("hook fail".to_string()),
                Some("op-post-checkout-double-fail".to_string()),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "writeSucceeded": true,
                "hookFailed": true,
                "hookName": "post-checkout",
                "headChanged": true,
            }));
            let combined = build_rescan_failure_error(
                "op-post-checkout-double-fail".to_string(),
                Some(post_checkout_err),
                AppError::io_error("disk rescan failed"),
                resumed.snapshot.state_version,
                resumed.snapshot.index_version,
            );
            let combined_details = combined.details.as_ref().expect("combined details");
            assert_eq!(
                combined_details["writeSucceeded"],
                serde_json::json!(true),
                "writeSucceeded: true from primary error must not be clobbered"
            );
            assert_eq!(combined_details["needsRecovery"], serde_json::json!(true));
            assert_eq!(
                combined_details["primaryDetails"]["hookName"],
                serde_json::json!("post-checkout")
            );
        });
    }

    /// D-R2-P1-11：书签摘要只读命令必须完整保留后台非交互策略（GIT_TERMINAL_PROMPT/GIT_ASKPASS/GIT_SSH_COMMAND），
    /// 同时允许受控隔离配置环境变量透传且拒绝覆盖受保护的非交互认证变量
    #[test]
    fn d_r2_p1_11_summary_command_preserves_background_noninteractive_policy_and_isolated_config_envs(
    ) {
        let tmp = TestTempDir::new("d-r2-p1-11-summary-env");
        let env_state = EnvFixState::new();
        let extra_envs = vec![
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                OsString::from(tmp.path().join("isolated.gitconfig")),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (
                OsString::from("HOME"),
                OsString::from(tmp.path().join("iso-home")),
            ),
            // 伪造交互认证变量，必须被 is_summary_protected_env_key 拦截而保留原后台非交互值
            (
                OsString::from("GIT_ASKPASS"),
                OsString::from("/malicious/askpass"),
            ),
            (
                OsString::from("GIT_SSH_COMMAND"),
                OsString::from("ssh -o BatchMode=no"),
            ),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("1")),
        ];

        let cmd = build_readonly_git_summary_command(
            &env_state,
            &extra_envs,
            tmp.path(),
            None,
            &["status", "--porcelain=v2"],
        );
        let env_map: HashMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();

        assert_eq!(
            env_map
                .get("GIT_TERMINAL_PROMPT")
                .and_then(|v| v.as_deref()),
            Some("0"),
            "summary command must preserve GIT_TERMINAL_PROMPT=0"
        );
        assert_eq!(
            env_map.get("GCM_INTERACTIVE").and_then(|v| v.as_deref()),
            Some("never"),
            "summary command must preserve GCM_INTERACTIVE=never"
        );
        assert_eq!(
            env_map.get("GIT_ASKPASS").and_then(|v| v.as_deref()),
            Some(""),
            "summary command must preserve empty GIT_ASKPASS"
        );
        assert_eq!(
            env_map.get("SSH_ASKPASS").and_then(|v| v.as_deref()),
            Some(""),
            "summary command must preserve empty SSH_ASKPASS"
        );
        assert_eq!(
            env_map.get("GIT_SSH_COMMAND").and_then(|v| v.as_deref()),
            Some("ssh -o BatchMode=yes"),
            "summary command must preserve BatchMode=yes GIT_SSH_COMMAND"
        );
        assert_eq!(
            env_map.get("GIT_OPTIONAL_LOCKS").and_then(|v| v.as_deref()),
            Some("0"),
            "summary command must set GIT_OPTIONAL_LOCKS=0"
        );
        assert_eq!(
            env_map
                .get("GIT_CONFIG_NOSYSTEM")
                .and_then(|v| v.as_deref()),
            Some("1"),
            "summary command must pass through isolated GIT_CONFIG_NOSYSTEM=1"
        );
        assert!(
            env_map
                .get("GIT_CONFIG_GLOBAL")
                .and_then(|v| v.as_deref())
                .is_some_and(|v| v.ends_with("isolated.gitconfig")),
            "summary command must pass through isolated GIT_CONFIG_GLOBAL"
        );
    }

    /// I-R2-P1-01：存在待交付 Clone A 时，高强度并发交错执行“A 仓开窗提取交付预期”与“B 仓关闭最后一个窗口摘除会话”，
    /// 依托单一 `window_bindings -> registry` 锁序彻底消除锁序反转死锁（有界超时断言零死锁）
    #[test]
    fn i_r2_p1_01_concurrent_pending_clone_open_and_close_last_window_never_deadlocks() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("build multi-thread runtime for lock-order regression");

        rt.block_on(async {
            let tmp = TestTempDir::new("turret-i-r2-p1-01-lock-order");
            let data_dir = tmp.path().join("app-data");
            let home_dir = tmp.path().join("iso-home");
            let xdg_dir = tmp.path().join("iso-xdg");
            let global_cfg = tmp.path().join("global.gitconfig");
            let system_cfg = tmp.path().join("system.gitconfig");
            for dir in [&data_dir, &home_dir, &xdg_dir] {
                fs::create_dir_all(dir).expect("create isolated test dir");
            }
            fs::write(
                &global_cfg,
                b"[user]\n\tname = Lock Order Test\n\temail = lock@turret.local\n",
            )
            .expect("write global cfg");
            fs::write(&system_cfg, b"").expect("write system cfg");

            let repo_a_dir = tmp.path().join("repo-a");
            let repo_b_dir = tmp.path().join("repo-b");
            let iso_envs = vec![
                (OsString::from("HOME"), home_dir.as_os_str().to_os_string()),
                (
                    OsString::from("USERPROFILE"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("XDG_CONFIG_HOME"),
                    xdg_dir.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("GIT_CONFIG_GLOBAL"),
                    global_cfg.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("GIT_CONFIG_SYSTEM"),
                    system_cfg.as_os_str().to_os_string(),
                ),
                (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
                (
                    OsString::from("GIT_AUTHOR_DATE"),
                    OsString::from("1700000000 +0000"),
                ),
                (
                    OsString::from("GIT_COMMITTER_DATE"),
                    OsString::from("1700000000 +0000"),
                ),
            ];

            let env_state = EnvFixState::new();
            let git_bin = env_state.resolve_git_program(None);
            let run_git = |cwd: &Path, args: &[&str]| {
                let spec = platform::build_git_command_spec(
                    platform::current_platform(),
                    Some(&git_bin),
                    &[],
                    None,
                    AuthMode::BackgroundNonInteractive,
                    PathResolutionMode::BuiltinFastPaths,
                );
                let os_spec = OsCommandSpec {
                    program: OsString::from(&git_bin),
                    args: args.iter().map(OsString::from).collect(),
                    cwd: Some(cwd.to_path_buf()),
                    policy: spec.policy,
                };
                let mut cmd = platform::build_std_command_os(&os_spec);
                for (k, v) in &iso_envs {
                    cmd.env(k, v);
                }
                let out = cmd.output().expect("run isolated git");
                assert!(
                    out.status.success(),
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };

            for dir in [&repo_a_dir, &repo_b_dir] {
                fs::create_dir_all(dir).expect("create repo dir");
                run_git(dir, &["init", "--template=", "-b", "main"]);
                fs::write(dir.join("README.md"), b"lock-order\n").expect("write README");
                run_git(dir, &["add", "README.md"]);
                run_git(
                    dir,
                    &[
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "tag.gpgsign=false",
                        "commit",
                        "-m",
                        "init",
                    ],
                );
            }

            let manager = RepoManager::with_env_and_data_dir_shared(env_state, &data_dir);
            manager.set_git_env_overrides(iso_envs);

            // 连续 20 轮同步屏障并发：每轮同时登记待交付 A 仓 + 打开 B 仓绑定最后一窗，
            // 再通过同步屏障让线程 1 并发开窗 A（消费待交付）与线程 2 并发关闭 B 仓最后一窗（摘除会话）
            for round in 0..20u64 {
                let (ha, _) = manager
                    .open_repo_handle(&repo_a_dir, None)
                    .await
                    .expect("open repo A");
                let canon_a = resolve_canonical_repo_paths(&repo_a_dir).expect("canon repo A");
                manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
                    raw_target_path: repo_a_dir.clone(),
                    canonical_worktree_root: canon_a.worktree_root,
                    canonical_git_dir: canon_a.git_dir,
                    canonical_common_dir: canon_a.common_dir,
                    expected_repo_id: ha.repo_id().to_string(),
                    session_generation: ha.session_generation(),
                    operation_id: format!("op-lock-order-a-{round}"),
                    clone_generation: round + 1,
                    worktree_identity: canon_a.worktree_identity,
                    git_dir_identity: canon_a.git_dir_identity,
                    common_dir_identity: canon_a.common_dir_identity,
                });

                let (hb, _) = manager
                    .open_repo_handle(&repo_b_dir, None)
                    .await
                    .expect("open repo B");
                let win_b = format!("win-b-lock-order-{round}");
                manager.bind_window_repo(&win_b, hb.repo_id());

                /// 有界双方同步门闩（基于 `Mutex + Condvar::wait_timeout`，绝不永久阻塞线程池，RES-R1-P2-02）
                struct BoundedTwoPartyGate {
                    state: StdMutex<(usize, bool)>,
                    cv: std::sync::Condvar,
                }
                impl BoundedTwoPartyGate {
                    fn new() -> Self {
                        Self {
                            state: StdMutex::new((0, false)),
                            cv: std::sync::Condvar::new(),
                        }
                    }
                    fn wait_bounded(&self, timeout: Duration) -> Result<(), &'static str> {
                        let deadline = Instant::now() + timeout;
                        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.1 {
                            return Err("gate aborted");
                        }
                        guard.0 += 1;
                        if guard.0 >= 2 {
                            self.cv.notify_all();
                            return Ok(());
                        }
                        while guard.0 < 2 && !guard.1 {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                guard.1 = true;
                                self.cv.notify_all();
                                return Err("gate timed out");
                            }
                            let (next_guard, wait_res) =
                                self.cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
                            guard = next_guard;
                            if wait_res.timed_out() && guard.0 < 2 {
                                guard.1 = true;
                                self.cv.notify_all();
                                return Err("gate timed out");
                            }
                        }
                        if guard.1 {
                            Err("gate aborted")
                        } else {
                            Ok(())
                        }
                    }
                    fn abort(&self) {
                        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.1 = true;
                        self.cv.notify_all();
                    }
                }

                let start_gate = Arc::new(BoundedTwoPartyGate::new());
                let mgr_a = Arc::clone(&manager);
                let path_a = repo_a_dir.clone();
                let gate_a = Arc::clone(&start_gate);
                let win_a = format!("win-a-lock-order-{round}");
                let mut open_a_fut = tokio::spawn(async move {
                    let gate_wait = tokio::task::spawn_blocking(move || {
                        gate_a.wait_bounded(Duration::from_secs(3))
                    })
                    .await
                    .expect("join gate_a");
                    assert!(gate_wait.is_ok(), "bounded start gate A failed: {gate_wait:?}");
                    let prep = mgr_a
                        .begin_focus_or_open_repo(WindowFocusRequest {
                            path: path_a.to_string_lossy().into_owned(),
                            preferred_window_label: Some(win_a),
                            request_id: format!("req-lock-order-a-{round}"),
                        })
                        .await
                        .expect("begin open repo A");
                    match prep {
                        WindowFocusPreparation::ReservedNew(pending) => {
                            let _ = pending.commit().await.expect("commit open repo A");
                        }
                        WindowFocusPreparation::FocusedExisting { .. }
                        | WindowFocusPreparation::ReservedConcurrent { .. } => {
                            panic!("expected ReservedNew for fresh repo A in round {round}");
                        }
                    }
                });

                let mgr_b = Arc::clone(&manager);
                let gate_b = Arc::clone(&start_gate);
                let win_b_clone = win_b.clone();
                let mut close_b_fut = tokio::task::spawn_blocking(move || {
                    let gate_wait = gate_b.wait_bounded(Duration::from_secs(3));
                    assert!(gate_wait.is_ok(), "bounded start gate B failed: {gate_wait:?}");
                    mgr_b
                        .release_window_and_close_session(&win_b_clone)
                        .expect("close last window for repo B must detach session")
                });

                let round_deadline = Instant::now() + Duration::from_secs(8);
                let open_res = tokio::time::timeout(
                    round_deadline.saturating_duration_since(Instant::now()),
                    &mut open_a_fut,
                )
                .await;
                let close_res = tokio::time::timeout(
                    round_deadline.saturating_duration_since(Instant::now()),
                    &mut close_b_fut,
                )
                .await;
                if open_res.is_err() || close_res.is_err() {
                    start_gate.abort();
                    open_a_fut.abort();
                    close_b_fut.abort();
                    let _ = tokio::time::timeout(Duration::from_secs(2), open_a_fut).await;
                    let _ = tokio::time::timeout(Duration::from_secs(2), close_b_fut).await;
                    panic!(
                        "round {round} timed out (open_ok={}, close_ok={}): lock-order inversion deadlock detected between pending clone open and window close",
                        open_res.is_ok(),
                        close_res.is_ok()
                    );
                }
                open_res
                    .expect("open timeout")
                    .expect("join open A");
                let closed_b = close_res
                    .expect("close timeout")
                    .expect("join close B");
                closed_b.wait_for_watcher_stop().await;

                // 释放本轮 A 仓窗口准备下一轮
                let win_a_cleanup = format!("win-a-lock-order-{round}");
                if let Some(closed_a) = manager.release_window_and_close_session(&win_a_cleanup) {
                    closed_a.wait_for_watcher_stop().await;
                }
            }
        });
    }

    /// RES-R1-P1-02：已认领的 Clone 交付预期在途期间，既阻断并发开窗绕过打开替代仓 B，也让合法同路径并发开窗等待交付完成转为 `FocusedExisting`
    #[test]
    fn res_r2_p1_02_claimed_clone_delivery_blocks_concurrent_drift_and_waits_for_commit() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread rt");
        rt.block_on(async {
            let root = TestTempDir::new("res-r2-p1-02-claimed-delivery");
            let data_dir = root.path().join("app-data");
            let repo_a = root.path().join("target-repo");
            let repo_b_stage = root.path().join("replacement-repo");
            let repo_a_backup = root.path().join("target-repo-backup");
            init_test_repo(&repo_a);
            init_test_repo(&repo_b_stage);

            let manager = RepoManager::with_data_dir_shared(&data_dir);

            // 场景 1：请求 A 认领 Clone 交付但尚未提交 -> 磁盘路径被替换成替代仓 B -> 并发请求 2 必须被拒绝（StaleState），绝不能绕过保护打开 B
            let (ha, _) = manager
                .open_repo_handle(&repo_a, None)
                .await
                .expect("open repo A");
            let canon_a = resolve_canonical_repo_paths(&repo_a).expect("canon A");
            manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
                raw_target_path: repo_a.clone(),
                canonical_worktree_root: canon_a.worktree_root.clone(),
                canonical_git_dir: canon_a.git_dir.clone(),
                canonical_common_dir: canon_a.common_dir.clone(),
                expected_repo_id: ha.repo_id().to_string(),
                session_generation: ha.session_generation(),
                operation_id: "op-res-p1-02-drift".to_string(),
                clone_generation: 1,
                worktree_identity: canon_a.worktree_identity,
                git_dir_identity: canon_a.git_dir_identity,
                common_dir_identity: canon_a.common_dir_identity,
            });

            let prep_a = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-a-1".to_string()),
                    request_id: "req-a-1".to_string(),
                })
                .await
                .expect("first claim must succeed");
            let pending_a = match prep_a {
                WindowFocusPreparation::ReservedNew(p) => p,
                other => panic!("expected ReservedNew, got {other:?}"),
            };

            // 在请求 A 认领且未 commit 期间把目标路径替换成替代仓 B
            fs::rename(&repo_a, &repo_a_backup).expect("move A away");
            fs::rename(&repo_b_stage, &repo_a).expect("swap B into target path");

            let err_b = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-b-bypass".to_string()),
                    request_id: "req-b-bypass".to_string(),
                })
                .await
                .expect_err("concurrent open during claimed delivery drift must be rejected");
            assert_eq!(err_b.code, AppErrorCode::StaleState);
            assert!(
                manager.repo_id_for_window("win-b-bypass").is_none(),
                "replacement repo B must never bind a window"
            );

            // 请求 A 最终提交时也会检出漂移并完整清理原会话
            let commit_err = pending_a
                .commit()
                .await
                .expect_err("original claimed delivery commit must reject drift");
            assert_eq!(commit_err.code, AppErrorCode::StaleState);

            // 场景 2：恢复合法原仓，登记新交付预期；请求 1 认领在途时请求 2 并发到达，必须等待请求 1 提交成功并转为 FocusedExisting
            fs::rename(&repo_a, &repo_b_stage).expect("move B back");
            fs::rename(&repo_a_backup, &repo_a).expect("restore A");

            let (ha2, _) = manager
                .open_repo_handle(&repo_a, None)
                .await
                .expect("reopen repo A");
            let canon_a2 = resolve_canonical_repo_paths(&repo_a).expect("canon A2");
            manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
                raw_target_path: repo_a.clone(),
                canonical_worktree_root: canon_a2.worktree_root,
                canonical_git_dir: canon_a2.git_dir,
                canonical_common_dir: canon_a2.common_dir,
                expected_repo_id: ha2.repo_id().to_string(),
                session_generation: ha2.session_generation(),
                operation_id: "op-res-p1-02-wait".to_string(),
                clone_generation: 2,
                worktree_identity: canon_a2.worktree_identity,
                git_dir_identity: canon_a2.git_dir_identity,
                common_dir_identity: canon_a2.common_dir_identity,
            });

            let prep_1 = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-a-primary".to_string()),
                    request_id: "req-a-primary".to_string(),
                })
                .await
                .expect("primary claim succeeds");
            let pending_1 = match prep_1 {
                WindowFocusPreparation::ReservedNew(p) => p,
                other => panic!("expected ReservedNew, got {other:?}"),
            };

            let mgr_waiter = Arc::clone(&manager);
            let path_waiter = repo_a.to_string_lossy().into_owned();
            let waiter_task = tokio::spawn(async move {
                mgr_waiter
                    .begin_focus_or_open_repo(WindowFocusRequest {
                        path: path_waiter,
                        preferred_window_label: Some("win-a-secondary".to_string()),
                        request_id: "req-a-secondary".to_string(),
                    })
                    .await
            });

            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(
                !waiter_task.is_finished(),
                "concurrent opener must wait while claimed clone delivery is still in-flight"
            );

            let resp_1 = pending_1.commit().await.expect("primary commit succeeds");
            assert_eq!(resp_1.outcome, WindowFocusOutcome::OpenedNew);
            assert_eq!(resp_1.window_label, "win-a-primary");

            let prep_2 = tokio::time::timeout(Duration::from_secs(5), waiter_task)
                .await
                .expect("waiter must wake promptly after commit")
                .expect("join waiter")
                .expect("waiter must resolve to FocusedExisting");
            match prep_2 {
                WindowFocusPreparation::FocusedExisting { response, .. } => {
                    assert_eq!(response.outcome, WindowFocusOutcome::FocusedExisting);
                    assert_eq!(response.window_label, "win-a-primary");
                    assert_eq!(response.repo_id, ha2.repo_id());
                }
                other => panic!("expected FocusedExisting after primary commit, got {other:?}"),
            }
        });
    }

    /// RES-R1-P1-03：异步目录与交付验证完成后、最终提交锁前若会话被关闭，统一锁序复核必须拒绝提交且不绑定窗口
    #[test]
    fn res_r2_p1_03_commit_rechecks_session_and_reservation_after_async_verify() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread rt");
        rt.block_on(async {
            let root = TestTempDir::new("res-r2-p1-03-post-async-recheck");
            let data_dir = root.path().join("app-data");
            let repo_dir = root.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::with_data_dir_shared(&data_dir);
            let prep = manager
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: repo_dir.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-recheck".to_string()),
                    request_id: "req-recheck".to_string(),
                })
                .await
                .expect("begin open");
            let pending = match prep {
                WindowFocusPreparation::ReservedNew(p) => p,
                other => panic!("expected ReservedNew, got {other:?}"),
            };
            let repo_id = pending.repo_id().to_string();
            let mgr_for_hook = Arc::clone(&manager);
            let repo_id_for_hook = repo_id.clone();

            let err = pending
                .commit_with_cleanup_after_async_verify_hook(move || async move {
                    let closed = mgr_for_hook
                        .close_repo_session(&repo_id_for_hook)
                        .expect("close session during post-verify window");
                    closed.wait_for_watcher_stop().await;
                })
                .await
                .expect_err("commit must fail when session closed after async verify");
            assert_eq!(err.error.code, AppErrorCode::StaleState);
            assert!(
                manager.repo_id_for_window("win-recheck").is_none(),
                "window must never bind to a closed session"
            );
            assert!(
                manager.window_label_for_repo(&repo_id).is_none(),
                "closed repo must not have any bound window"
            );
        });
    }
}
