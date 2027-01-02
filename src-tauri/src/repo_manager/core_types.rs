use super::*;
/// Tauri 仓库快照版本变更广播事件名（严格符合 Tauri v2 事件命名规范，不含 `.`）
pub const REPO_SNAPSHOT_UPDATED_EVENT: &str = "turret:repo-snapshot-updated";

/// 动态新建仓库窗口标签前缀（与 Tauri capabilities `repo-*` / `repo-window-*` 模式严格对齐）
pub const REPO_WINDOW_LABEL_PREFIX: &str = "repo-window-";

/// 符号引用最大解析深度（与 `git/state.rs` 保持一致）
pub(super) const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 书签、分组与最近打开仓库持久化文件名与结构版本号
pub(super) const BOOKMARK_STORE_FILE_NAME: &str = "bookmarks.json";
pub(super) const BOOKMARK_STORE_SCHEMA_VERSION: u32 = 1;

/// 最近打开仓库列表最大保留条数
pub(super) const MAX_RECENT_REPOS: usize = 32;

/// 书签摘要受监管只读 Git 探测默认单命令超时（防止慢盘或卡死进程阻塞工作线程）
pub(super) const BOOKMARK_SUMMARY_GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// 异步书签摘要探测最大并发度（通过 Tokio Semaphore 限流，避免大量书签并发引发子进程风暴）
pub(super) const BOOKMARK_SUMMARY_MAX_CONCURRENCY: usize = 4;

/// 书签存储原子替换临时文件单调序号
pub(super) static NEXT_BOOKMARK_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 仓库管理器/句柄构造期单次冻结的显式隔离废纸篓策略（P0-07）：
/// - 仅由显式隔离构造（`with_data_dir` / `with_env_and_data_dir`）置为 `IsolatedDir` 或 `FreezeFailed`；
/// - 冻结失败错误持久保存并传递到所有 `RepoHandle` 与独立废纸篓入口，杜绝运行期重解析覆盖冻结错误或回退真实系统废纸篓。
#[derive(Debug, Clone)]
pub(crate) enum IsolatedTrashPolicy {
    /// 正式桌面或未显式隔离的管理器（仍遵循进程级 `TURRET_ISOLATED_DATA_DIR` 隔离运行态）
    NotExplicitlyIsolated,
    /// 显式隔离构造期冻结成功的 `<data_dir>/trash` 目录
    IsolatedDir(PathBuf),
    /// 显式隔离构造期冻结失败的持久错误（fail-closed，拒绝所有废纸篓操作且禁止回落系统废纸篓）
    FreezeFailed(AppError),
}

/// 仓库打开会话全局单调递增代次发生器（从 1 开始，确保跨关闭重开与跨独立管理器实例永不碰撞）
pub(super) static NEXT_SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);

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
    pub(super) fn new(repo_id: String) -> Arc<Self> {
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

    pub(super) fn mark_closed(&self) {
        let already_closed = {
            let mut guard = lock_mutex(&self.launch_gate);
            *guard = true;
            self.closed.swap(true, Ordering::SeqCst)
        };
        if !already_closed {
            self.closed_notify.notify_waiters();
        }
    }

    #[cfg(test)]
    pub(crate) fn mark_closed_for_test(&self) {
        self.mark_closed();
    }
}

/// 获取短期内存互斥锁（遇毒化时平滑恢复内部状态，绝不跨 `.await` 持有）
pub(super) fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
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
    pub(super) fn to_frozen_identity(&self) -> FrozenRepoIdentity {
        FrozenRepoIdentity {
            worktree_root: self.worktree_root.clone(),
            git_dir: self.git_dir.clone(),
            common_dir: self.common_dir.clone(),
            is_linked_worktree: self.is_linked_worktree,
        }
    }
}

/// 测试钩子类型：允许在只读扫描完成与发布前实时身份复核之间注入确定性仓库漂移
pub(super) type PostScanHook = Box<dyn FnOnce() + Send + 'static>;

/// 单次仓库写操作请求参数（携带操作追踪 ID 与乐观并发版本预期）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOpRequest {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 期望的当前状态版本号，落后或不匹配时拒绝写入并返回 `StaleState`
    pub expected_state_version: Option<u64>,
    /// 期望的当前 Index 版本号，落后或不匹配时拒绝写入并返回 `StaleState`
    pub expected_index_version: Option<u64>,
    /// 仅供本次写前盘面同步与写后公共重扫附加的受控只读 Git 环境变量覆盖（例如本地撤销禁用外部过滤器，不污染写锁内真实配置探测，R3-11）
    pub extra_git_env_overrides: Vec<(OsString, OsString)>,
}

impl WriteOpRequest {
    /// 构造不附带版本预期的写操作请求
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self {
            operation_id: operation_id.into(),
            expected_state_version: None,
            expected_index_version: None,
            extra_git_env_overrides: Vec::new(),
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

    /// 为本次写前盘面同步与写后公共重扫附加受控只读 Git 环境变量覆盖（如本地撤销过滤器隔离，R3-11）
    pub fn with_extra_git_env_overrides(
        mut self,
        overrides: Vec<(OsString, OsString)>,
    ) -> Self {
        self.extra_git_env_overrides = overrides;
        self
    }
}

/// 跨平台仓库物理目录节点身份三元组（工作区根、git_dir、common_dir），用于同路径换仓隔离（P1-01）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RepoPhysicalIdentity {
    pub worktree_identity: crate::platform::FileIdentity,
    pub git_dir_identity: crate::platform::FileIdentity,
    pub common_dir_identity: crate::platform::FileIdentity,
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
