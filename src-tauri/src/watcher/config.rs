use super::*;
pub const WATCHED_GIT_DIR_FILES: &[&str] = &[
    "HEAD",
    "index",
    "MERGE_HEAD",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// `git_dir` 下精确追踪的定向流程目录清单
pub const WATCHED_GIT_DIR_DIRS: &[&str] = &["rebase-merge", "rebase-apply", "sequencer"];

/// `common_dir`（及普通仓库 `git_dir`）下精确追踪的引用文件清单
pub const WATCHED_COMMON_DIR_FILES: &[&str] = &["packed-refs"];

/// `common_dir`（及普通仓库 `git_dir`）下精确追踪的引用目录清单
pub const WATCHED_COMMON_DIR_DIRS: &[&str] = &["refs"];

/// 工作区目录遍历与路径分类中跳过的未追踪巨型噪声目录名清单
pub const IGNORED_NOISE_DIR_NAMES: &[&str] = &[
    "node_modules",
    "target",
    ".git",
    "dist",
    "build",
    ".next",
    ".cache",
];

/// 最小有效轮询间隔（防止传入 0 时后台轮询空转）
pub(super) const MIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 定向 Git 元数据目录（`refs/`、`rebase-merge/`、`rebase-apply/`、`sequencer/`）遍历安全上限
pub(super) const MAX_METADATA_DIR_DEPTH: usize = 16;
pub(super) const MAX_METADATA_DIR_ENTRIES: usize = 8_192;
pub(super) const MAX_METADATA_FULL_HASH_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const METADATA_SAMPLE_BYTES: usize = 64 * 1024;
pub(super) const MAX_METADATA_TOTAL_IO_BYTES: u64 = 16 * 1024 * 1024;

/// 工作区非噪声目录遍历与轻量化内容指纹上限
pub(super) const MAX_WORKTREE_WALK_DEPTH: usize = 16;
pub(super) const MAX_WORKTREE_WALK_ENTRIES: usize = 8_192;
pub(super) const MAX_WORKTREE_CONTENT_HASH_FILES: usize = 512;
pub(super) const MAX_WORKTREE_CONTENT_HASH_BYTES: u64 = 64 * 1024;

/// 已追踪文件（含命中 `.gitignore` 或噪声目录内的已追踪文件）内容哈希保护上限
pub(super) const MAX_TRACKED_CONTENT_HASH_FILES: usize = 1_024;
pub(super) const MAX_TRACKED_FULL_HASH_BYTES: u64 = 256 * 1024;
pub(super) const TRACKED_SAMPLE_BYTES: usize = 16 * 1024;

/// 单轮工作区/已追踪文件探测总 I/O 字节预算（8 MiB，防止大仓周期扫描产生百 MiB 级磁盘读风暴）
pub(super) const MAX_PROBE_TOTAL_IO_BYTES: u64 = 8 * 1024 * 1024;

/// 刷新失败后的有界指数退避区间
pub(super) const MIN_RETRY_BACKOFF: Duration = Duration::from_millis(20);
pub(super) const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// 探测触发条目/深度/预算截断（`incomplete = true`）时的有界权威重扫倍率与上限
pub(super) const INCOMPLETE_RESCAN_MULTIPLIER: u32 = 12;
pub(super) const MAX_INCOMPLETE_RESCAN_INTERVAL: Duration = Duration::from_secs(5);

/// 单轮只读探测预算参数（生产默认使用全局安全上限，测试可注入更小预算确定性验证截断回退路径）
#[derive(Debug, Clone, Copy)]
pub(super) struct ProbeLimits {
    pub(super) max_metadata_dir_depth: usize,
    pub(super) max_metadata_dir_entries: usize,
    pub(super) max_metadata_full_hash_bytes: u64,
    pub(super) metadata_sample_bytes: usize,
    pub(super) max_metadata_total_io_bytes: u64,
    pub(super) max_worktree_walk_depth: usize,
    pub(super) max_worktree_walk_entries: usize,
    pub(super) max_worktree_content_hash_files: usize,
    pub(super) max_worktree_content_hash_bytes: u64,
    pub(super) max_tracked_content_hash_files: usize,
    pub(super) max_tracked_full_hash_bytes: u64,
    pub(super) tracked_sample_bytes: usize,
    pub(super) max_probe_total_io_bytes: u64,
}

impl Default for ProbeLimits {
    fn default() -> Self {
        Self {
            max_metadata_dir_depth: MAX_METADATA_DIR_DEPTH,
            max_metadata_dir_entries: MAX_METADATA_DIR_ENTRIES,
            max_metadata_full_hash_bytes: MAX_METADATA_FULL_HASH_BYTES,
            metadata_sample_bytes: METADATA_SAMPLE_BYTES,
            max_metadata_total_io_bytes: MAX_METADATA_TOTAL_IO_BYTES,
            max_worktree_walk_depth: MAX_WORKTREE_WALK_DEPTH,
            max_worktree_walk_entries: MAX_WORKTREE_WALK_ENTRIES,
            max_worktree_content_hash_files: MAX_WORKTREE_CONTENT_HASH_FILES,
            max_worktree_content_hash_bytes: MAX_WORKTREE_CONTENT_HASH_BYTES,
            max_tracked_content_hash_files: MAX_TRACKED_CONTENT_HASH_FILES,
            max_tracked_full_hash_bytes: MAX_TRACKED_FULL_HASH_BYTES,
            tracked_sample_bytes: TRACKED_SAMPLE_BYTES,
            max_probe_total_io_bytes: MAX_PROBE_TOTAL_IO_BYTES,
        }
    }
}

pub(super) fn compute_retry_backoff(poll_interval: Duration, consecutive_errors: u32) -> Duration {
    let base = poll_interval.max(MIN_RETRY_BACKOFF);
    let shift = consecutive_errors.saturating_sub(1).min(6);
    let factor = 1u32 << shift;
    base.saturating_mul(factor).min(MAX_RETRY_BACKOFF)
}

pub(super) fn effective_incomplete_rescan_interval(poll_interval: Duration) -> Duration {
    poll_interval
        .saturating_mul(INCOMPLETE_RESCAN_MULTIPLIER)
        .min(MAX_INCOMPLETE_RESCAN_INTERVAL)
}

/// 获取短期内存互斥锁（遇毒化时平滑恢复内部状态，绝不跨 `.await` 持有）
pub(super) fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 仓库定向防抖监听器配置参数
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchConfig {
    /// 后台定向轮询周期
    pub poll_interval: Duration,
    /// 事件到达后的防抖静默合并窗口
    pub debounce_window: Duration,
    /// 持续事件流下的最大防抖等待上限（防止无限延迟饥饿）
    pub max_debounce_wait: Duration,
    /// 触发风暴合并统计与保护模式的待处理事件阈值
    pub storm_coalesce_threshold: usize,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(250),
            debounce_window: Duration::from_millis(80),
            max_debounce_wait: Duration::from_millis(400),
            storm_coalesce_threshold: 16,
        }
    }
}

impl WatchConfig {
    pub(super) fn effective_poll_interval(&self) -> Duration {
        self.poll_interval.max(MIN_POLL_INTERVAL)
    }

    pub(super) fn effective_debounce_window(&self) -> Duration {
        self.debounce_window
    }

    pub(super) fn effective_max_debounce_wait(&self) -> Duration {
        self.max_debounce_wait.max(self.debounce_window)
    }

    pub(super) fn effective_storm_threshold(&self) -> usize {
        self.storm_coalesce_threshold.max(1)
    }
}

/// 仓库监听触发事件类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatchEventKind {
    /// 定向 Git 元数据变更（`HEAD`、`index`、`packed-refs`、`refs/`、进行中操作标记等）
    GitMetadata,
    /// 工作区文件变更（含已追踪但被 `.gitignore` 或噪声目录覆盖的文件）
    Worktree,
    /// 窗口切回焦点时触发的兜底校验刷新
    FocusValidation,
    /// 用户或上层显式触发的手动刷新
    ManualRefresh,
}

impl WatchEventKind {
    fn to_u8(self) -> u8 {
        match self {
            Self::GitMetadata => 1,
            Self::Worktree => 2,
            Self::FocusValidation => 3,
            Self::ManualRefresh => 4,
        }
    }

    fn from_u8(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::GitMetadata),
            2 => Some(Self::Worktree),
            3 => Some(Self::FocusValidation),
            4 => Some(Self::ManualRefresh),
            _ => None,
        }
    }

    /// 合并同一批次中的多个事件类型（`GitMetadata` 优先于 `Worktree`）
    pub(super) fn merge_batch_kind(existing: Option<Self>, incoming: Self) -> Self {
        match (existing, incoming) {
            (Some(Self::GitMetadata), _) | (_, Self::GitMetadata) => Self::GitMetadata,
            (Some(prev), Self::Worktree) => prev,
            (_, other) => other,
        }
    }
}

/// 原始监听路径的分类结果
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WatchedPathClass {
    /// 命中定向追踪清单的 Git 元数据路径
    GitMetadata,
    /// 工作区有效路径（未命中排除目录与 Git 内部排除项）
    Worktree,
    /// 严格排除的 `objects/` 目录路径（绝不扫描也不执行 stat）
    IgnoredObjects,
    /// 命中巨型噪声目录的路径（`node_modules`、`target`、`.git`、`dist`、`build`、`.next`、`.cache`）
    IgnoredNoiseDir,
    /// 非追踪清单内的其他 Git 内部文件（如 `logs/`、`hooks/`、`index.lock` 等）
    IgnoredGitInternal,
    /// 位于当前仓库（工作区、`git_dir`、`common_dir`）范围之外的路径
    OutsideRepo,
}

impl WatchedPathClass {
    /// 判断该路径分类是否应触发防抖重扫
    pub fn should_trigger_refresh(self) -> bool {
        matches!(self, Self::GitMetadata | Self::Worktree)
    }

    /// 将触发类路径分类映射为对应的 `WatchEventKind`
    pub fn to_event_kind(self) -> Option<WatchEventKind> {
        match self {
            Self::GitMetadata => Some(WatchEventKind::GitMetadata),
            Self::Worktree => Some(WatchEventKind::Worktree),
            Self::IgnoredObjects
            | Self::IgnoredNoiseDir
            | Self::IgnoredGitInternal
            | Self::OutsideRepo => None,
        }
    }
}

/// 仓库定向防抖监听器运行期指标快照
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchMetrics {
    /// 收到的原始信号总数（含外部事件注入、轮询触发、焦点校验与手动刷新）
    pub raw_events_received: u64,
    /// 通过过滤并进入刷新流程的有效信号总数
    pub accepted_events: u64,
    /// 因位于 `objects/` 目录而被严格忽略的信号数
    pub ignored_objects_events: u64,
    /// 因命中未追踪巨型噪声目录而被忽略的信号数
    pub ignored_noise_dir_events: u64,
    /// 因属于非追踪清单内 Git 内部路径或仓外路径而被忽略的信号数
    pub ignored_other_events: u64,
    /// 经防抖或风暴合并吸收的冗余信号数
    pub coalesced_events: u64,
    /// 达到风暴阈值并执行风暴合并的批次次数
    pub storm_coalesces: u64,
    /// 实际触发 `RepoHandle::refresh_snapshot` 的扫描总次数
    pub scans_triggered: u64,
    /// 由防抖队列（含外部路径注入与后台轮询检测）触发的扫描次数
    pub debounced_scans: u64,
    /// 由窗口焦点切回触发的校验扫描次数
    pub focus_validations: u64,
    /// 由手动刷新入口触发的扫描次数
    pub manual_refreshes: u64,
    /// 后台定向轮询已完成探测的周期数
    pub poll_cycles: u64,
    /// 扫描期间观测到的错误次数（非致命，不中断后台监听）
    pub scan_errors: u64,
    /// 最近一次触发扫描的事件类型
    pub last_event_kind: Option<WatchEventKind>,
}

#[derive(Debug, Default)]
pub(super) struct WatchMetricsAtomic {
    pub(super) raw_events_received: AtomicU64,
    pub(super) accepted_events: AtomicU64,
    pub(super) ignored_objects_events: AtomicU64,
    pub(super) ignored_noise_dir_events: AtomicU64,
    pub(super) ignored_other_events: AtomicU64,
    pub(super) coalesced_events: AtomicU64,
    pub(super) storm_coalesces: AtomicU64,
    pub(super) scans_triggered: AtomicU64,
    pub(super) debounced_scans: AtomicU64,
    pub(super) focus_validations: AtomicU64,
    pub(super) manual_refreshes: AtomicU64,
    pub(super) poll_cycles: AtomicU64,
    pub(super) scan_errors: AtomicU64,
    last_event_kind: AtomicU8,
}

impl WatchMetricsAtomic {
    pub(super) fn last_event_kind(&self) -> Option<WatchEventKind> {
        WatchEventKind::from_u8(self.last_event_kind.load(Ordering::SeqCst))
    }

    pub(super) fn set_last_event_kind(&self, kind: WatchEventKind) {
        self.last_event_kind.store(kind.to_u8(), Ordering::SeqCst);
    }

    pub(super) fn set_last_event_kind_opt(&self, kind: Option<WatchEventKind>) {
        let code = kind.map_or(0, WatchEventKind::to_u8);
        self.last_event_kind.store(code, Ordering::SeqCst);
    }

    pub(super) fn snapshot(&self) -> WatchMetrics {
        WatchMetrics {
            raw_events_received: self.raw_events_received.load(Ordering::SeqCst),
            accepted_events: self.accepted_events.load(Ordering::SeqCst),
            ignored_objects_events: self.ignored_objects_events.load(Ordering::SeqCst),
            ignored_noise_dir_events: self.ignored_noise_dir_events.load(Ordering::SeqCst),
            ignored_other_events: self.ignored_other_events.load(Ordering::SeqCst),
            coalesced_events: self.coalesced_events.load(Ordering::SeqCst),
            storm_coalesces: self.storm_coalesces.load(Ordering::SeqCst),
            scans_triggered: self.scans_triggered.load(Ordering::SeqCst),
            debounced_scans: self.debounced_scans.load(Ordering::SeqCst),
            focus_validations: self.focus_validations.load(Ordering::SeqCst),
            manual_refreshes: self.manual_refreshes.load(Ordering::SeqCst),
            poll_cycles: self.poll_cycles.load(Ordering::SeqCst),
            scan_errors: self.scan_errors.load(Ordering::SeqCst),
            last_event_kind: WatchEventKind::from_u8(self.last_event_kind.load(Ordering::SeqCst)),
        }
    }
}
