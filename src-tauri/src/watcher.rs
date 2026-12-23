//! 仓库定向防抖监听器：精确监听 Git 元数据与工作区有效变更、严格排除 `objects/`、风暴合并、已追踪被忽略文件探测与焦点校验
//!
//! 注：原生文件系统事件订阅（`notify` crate）因本波次 `src-tauri/Cargo.toml` 冻结暂不新增依赖，
//! 留待冻结变更审批后再平滑接入；当前由纯标准库/Tokio 定向探测 + 焦点校验 + 有界权威重扫提供跨平台兜底，
//! 原生事件接入后可直接复用 `notify_raw_paths` 与防抖合并管线。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant as TokioInstant;

use crate::env_fix::CancellationToken;
use crate::git::reader::{
    decode_repo_path_bytes, scan_repo_snapshot_with_expected_identity_and_envs, FrozenRepoIdentity,
};
use crate::ipc::{sanitize_diagnostic, AppError, AppErrorCode, RepoSnapshot};
use crate::platform;
use crate::repo_manager::{
    derive_repo_id, resolve_canonical_repo_paths, RepoHandle, RepoSessionToken,
};

/// `git_dir` 下精确追踪的定向元数据文件清单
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
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 定向 Git 元数据目录（`refs/`、`rebase-merge/`、`rebase-apply/`、`sequencer/`）遍历安全上限
const MAX_METADATA_DIR_DEPTH: usize = 16;
const MAX_METADATA_DIR_ENTRIES: usize = 8_192;
const MAX_METADATA_FULL_HASH_BYTES: u64 = 4 * 1024 * 1024;
const METADATA_SAMPLE_BYTES: usize = 64 * 1024;
const MAX_METADATA_TOTAL_IO_BYTES: u64 = 16 * 1024 * 1024;

/// 工作区非噪声目录遍历与轻量化内容指纹上限
const MAX_WORKTREE_WALK_DEPTH: usize = 16;
const MAX_WORKTREE_WALK_ENTRIES: usize = 8_192;
const MAX_WORKTREE_CONTENT_HASH_FILES: usize = 512;
const MAX_WORKTREE_CONTENT_HASH_BYTES: u64 = 64 * 1024;

/// 已追踪文件（含命中 `.gitignore` 或噪声目录内的已追踪文件）内容哈希保护上限
const MAX_TRACKED_CONTENT_HASH_FILES: usize = 1_024;
const MAX_TRACKED_FULL_HASH_BYTES: u64 = 256 * 1024;
const TRACKED_SAMPLE_BYTES: usize = 16 * 1024;

/// 单轮工作区/已追踪文件探测总 I/O 字节预算（8 MiB，防止大仓周期扫描产生百 MiB 级磁盘读风暴）
const MAX_PROBE_TOTAL_IO_BYTES: u64 = 8 * 1024 * 1024;

/// 刷新失败后的有界指数退避区间
const MIN_RETRY_BACKOFF: Duration = Duration::from_millis(20);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// 探测触发条目/深度/预算截断（`incomplete = true`）时的有界权威重扫倍率与上限
const INCOMPLETE_RESCAN_MULTIPLIER: u32 = 12;
const MAX_INCOMPLETE_RESCAN_INTERVAL: Duration = Duration::from_secs(5);

/// 单轮只读探测预算参数（生产默认使用全局安全上限，测试可注入更小预算确定性验证截断回退路径）
#[derive(Debug, Clone, Copy)]
struct ProbeLimits {
    max_metadata_dir_depth: usize,
    max_metadata_dir_entries: usize,
    max_metadata_full_hash_bytes: u64,
    metadata_sample_bytes: usize,
    max_metadata_total_io_bytes: u64,
    max_worktree_walk_depth: usize,
    max_worktree_walk_entries: usize,
    max_worktree_content_hash_files: usize,
    max_worktree_content_hash_bytes: u64,
    max_tracked_content_hash_files: usize,
    max_tracked_full_hash_bytes: u64,
    tracked_sample_bytes: usize,
    max_probe_total_io_bytes: u64,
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

fn compute_retry_backoff(poll_interval: Duration, consecutive_errors: u32) -> Duration {
    let base = poll_interval.max(MIN_RETRY_BACKOFF);
    let shift = consecutive_errors.saturating_sub(1).min(6);
    let factor = 1u32 << shift;
    base.saturating_mul(factor).min(MAX_RETRY_BACKOFF)
}

fn effective_incomplete_rescan_interval(poll_interval: Duration) -> Duration {
    poll_interval
        .saturating_mul(INCOMPLETE_RESCAN_MULTIPLIER)
        .min(MAX_INCOMPLETE_RESCAN_INTERVAL)
}

/// 获取短期内存互斥锁（遇毒化时平滑恢复内部状态，绝不跨 `.await` 持有）
fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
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
    fn effective_poll_interval(&self) -> Duration {
        self.poll_interval.max(MIN_POLL_INTERVAL)
    }

    fn effective_debounce_window(&self) -> Duration {
        self.debounce_window
    }

    fn effective_max_debounce_wait(&self) -> Duration {
        self.max_debounce_wait.max(self.debounce_window)
    }

    fn effective_storm_threshold(&self) -> usize {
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
    fn merge_batch_kind(existing: Option<Self>, incoming: Self) -> Self {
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
struct WatchMetricsAtomic {
    raw_events_received: AtomicU64,
    accepted_events: AtomicU64,
    ignored_objects_events: AtomicU64,
    ignored_noise_dir_events: AtomicU64,
    ignored_other_events: AtomicU64,
    coalesced_events: AtomicU64,
    storm_coalesces: AtomicU64,
    scans_triggered: AtomicU64,
    debounced_scans: AtomicU64,
    focus_validations: AtomicU64,
    manual_refreshes: AtomicU64,
    poll_cycles: AtomicU64,
    scan_errors: AtomicU64,
    last_event_kind: AtomicU8,
}

impl WatchMetricsAtomic {
    fn last_event_kind(&self) -> Option<WatchEventKind> {
        WatchEventKind::from_u8(self.last_event_kind.load(Ordering::SeqCst))
    }

    fn set_last_event_kind(&self, kind: WatchEventKind) {
        self.last_event_kind.store(kind.to_u8(), Ordering::SeqCst);
    }

    fn set_last_event_kind_opt(&self, kind: Option<WatchEventKind>) {
        let code = kind.map_or(0, WatchEventKind::to_u8);
        self.last_event_kind.store(code, Ordering::SeqCst);
    }

    fn snapshot(&self) -> WatchMetrics {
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

/// 对给定原始路径执行定向监听分类：
/// 1. 优先识别 `git_dir` 与 `common_dir` 内部路径，**严格排除 `objects/`**（零 `stat`）；
/// 2. 精确放行 `git_dir` 下 `HEAD`、`index`、`MERGE_HEAD`、`REBASE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge/`、`rebase-apply/`、`sequencer/` 以及 `common_dir`（含普通仓 `git_dir`）下 `packed-refs`、`refs/`；
/// 3. 过滤工作区中的巨型噪声目录（`node_modules`、`target`、`.git`、`dist`、`build`、`.next`、`.cache`）；
/// 4. 相对路径自动按 `worktree_root` 解析。
pub fn classify_watched_path(
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    candidate: &Path,
) -> WatchedPathClass {
    if candidate.as_os_str().is_empty() {
        return WatchedPathClass::OutsideRepo;
    }

    let clean_worktree = clean_lexical_path(worktree_root);
    let clean_git_dir = clean_lexical_path(git_dir);
    let clean_common_dir = clean_lexical_path(common_dir);

    let resolved_candidate = resolve_candidate_path(
        &clean_worktree,
        &clean_git_dir,
        &clean_common_dir,
        candidate,
    );

    // 1. 优先匹配 `git_dir`（兼容普通仓、linked worktree 及 `--separate-git-dir`）
    if let Some(rel) = strip_prefix_with_safe_alias(&resolved_candidate, &clean_git_dir) {
        return classify_git_dir_relative(&rel, true);
    }

    // 2. 再匹配独立的 `common_dir`（linked worktree 共享 `packed-refs` / `refs/` 并严格排除 `objects/`）
    if clean_common_dir != clean_git_dir {
        if let Some(rel) = strip_prefix_with_safe_alias(&resolved_candidate, &clean_common_dir) {
            return classify_git_dir_relative(&rel, false);
        }
    }

    // 3. 匹配工作区相对路径并过滤噪声目录
    if let Some(rel) = strip_prefix_with_safe_alias(&resolved_candidate, &clean_worktree) {
        return classify_worktree_relative(&rel);
    }

    WatchedPathClass::OutsideRepo
}

fn resolve_candidate_path(
    clean_worktree: &Path,
    clean_git_dir: &Path,
    clean_common_dir: &Path,
    candidate: &Path,
) -> PathBuf {
    let clean_cand = clean_lexical_path(candidate);
    if clean_cand.is_absolute()
        || clean_cand.starts_with(clean_git_dir)
        || clean_cand.starts_with(clean_common_dir)
        || clean_cand.starts_with(clean_worktree)
    {
        clean_cand
    } else {
        clean_lexical_path(&clean_worktree.join(clean_cand))
    }
}

fn classify_git_dir_relative(rel: &Path, is_local_git_dir: bool) -> WatchedPathClass {
    let comps: Vec<&OsStr> = rel
        .components()
        .filter_map(|comp| match comp {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();

    let Some(&first) = comps.first() else {
        return WatchedPathClass::IgnoredGitInternal;
    };

    // 严格排除 `objects/` 下任意路径（绝不放行、绝不 stat）
    if first == OsStr::new("objects") {
        return WatchedPathClass::IgnoredObjects;
    }

    // `common_dir` 与 `git_dir` 均放行 `packed-refs` 与 `refs/`
    if comps.len() == 1 && is_in_name_list(first, WATCHED_COMMON_DIR_FILES) {
        return WatchedPathClass::GitMetadata;
    }
    if is_in_name_list(first, WATCHED_COMMON_DIR_DIRS) {
        return WatchedPathClass::GitMetadata;
    }

    // 仅当前工作区专属的 `git_dir` 放行 `HEAD`、`index` 与进行中操作标记
    if is_local_git_dir {
        if comps.len() == 1 && is_in_name_list(first, WATCHED_GIT_DIR_FILES) {
            return WatchedPathClass::GitMetadata;
        }
        if is_in_name_list(first, WATCHED_GIT_DIR_DIRS) {
            return WatchedPathClass::GitMetadata;
        }
    }

    WatchedPathClass::IgnoredGitInternal
}

fn classify_worktree_relative(rel: &Path) -> WatchedPathClass {
    let comps: Vec<&OsStr> = rel
        .components()
        .filter_map(|comp| match comp {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();

    if comps.is_empty() {
        return WatchedPathClass::Worktree;
    }

    // 若针对 linked worktree 传入相对 `.git/objects/...` 路径，仍严格归类为 `IgnoredObjects`
    if comps[0] == OsStr::new(".git") && comps.get(1) == Some(&OsStr::new("objects")) {
        return WatchedPathClass::IgnoredObjects;
    }

    if comps.iter().any(|&seg| is_noise_dir_name(seg)) {
        return WatchedPathClass::IgnoredNoiseDir;
    }

    WatchedPathClass::Worktree
}

fn is_in_name_list(segment: &OsStr, list: &[&str]) -> bool {
    list.iter().any(|&name| segment == OsStr::new(name))
}

fn is_noise_dir_name(segment: &OsStr) -> bool {
    is_in_name_list(segment, IGNORED_NOISE_DIR_NAMES)
}

fn is_never_stat_segment(segment: &OsStr) -> bool {
    segment == OsStr::new("objects") || is_noise_dir_name(segment)
}

/// 词法规范化路径（消除 `.` 与可消解的 `..`，零磁盘 IO）
fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.iter().collect()
    }
}

/// 安全剥离目录前缀：优先纯词法匹配（零 syscall），仅在绝对路径别名失配时规范化安全祖先（绝不 stat `objects/` 或噪声目录）
fn strip_prefix_with_safe_alias(clean_candidate: &Path, clean_base: &Path) -> Option<PathBuf> {
    if let Ok(rel) = clean_candidate.strip_prefix(clean_base) {
        return Some(rel.to_path_buf());
    }

    if !clean_candidate.is_absolute() || !clean_base.is_absolute() {
        return None;
    }

    let canon_base = fs::canonicalize(clean_base).unwrap_or_else(|_| clean_base.to_path_buf());
    if let Ok(rel) = clean_candidate.strip_prefix(&canon_base) {
        return Some(rel.to_path_buf());
    }

    let canon_cand = canonicalize_existing_prefix_without_entering_excluded(clean_candidate);
    canon_cand
        .strip_prefix(&canon_base)
        .ok()
        .map(Path::to_path_buf)
}

/// 仅对位于 `objects` 与噪声目录之前的安全祖先路径尝试规范化，彻底杜绝对 `objects/` 执行任何 `stat`
fn canonicalize_existing_prefix_without_entering_excluded(path: &Path) -> PathBuf {
    let mut safe_prefix = PathBuf::new();
    let mut tail = PathBuf::new();
    let mut hit_excluded = false;

    for comp in path.components() {
        if !hit_excluded {
            if let Component::Normal(seg) = comp {
                if is_never_stat_segment(seg) {
                    hit_excluded = true;
                    tail.push(comp.as_os_str());
                    continue;
                }
            }
            safe_prefix.push(comp.as_os_str());
        } else {
            tail.push(comp.as_os_str());
        }
    }

    let mut existing = safe_prefix;
    let mut missing_rev: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(&existing) {
            let mut rebuilt = canon;
            for seg in missing_rev.into_iter().rev() {
                rebuilt.push(seg);
            }
            if !tail.as_os_str().is_empty() {
                rebuilt.push(tail);
            }
            return rebuilt;
        }
        let Some(name) = existing.file_name().map(OsStr::to_os_string) else {
            break;
        };
        missing_rev.push(name);
        if !existing.pop() {
            break;
        }
    }

    path.to_path_buf()
}

/// 64 位 FNV-1a 轻量非加密增量哈希器（用于定向元数据与工作区文件只读指纹比对）
struct Fnv1a64 {
    state: u64,
}

impl Fnv1a64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    fn new() -> Self {
        Self {
            state: Self::OFFSET_BASIS,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state ^= u64::from(byte);
            self.state = self.state.wrapping_mul(Self::PRIME);
        }
    }

    fn update_u64(&mut self, value: u64) {
        self.update(&value.to_le_bytes());
    }

    fn update_u128(&mut self, value: u128) {
        self.update(&value.to_le_bytes());
    }

    fn finish(&self) -> u64 {
        self.state
    }
}

/// 单次纯只读定向探测产物（分别记录 Git 元数据摘要、逐已追踪文件摘要、工作区非噪声文件摘要及是否因上限截断而不完整）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ProbeState {
    git_metadata_hash: u64,
    tracked_files: BTreeMap<String, u64>,
    worktree_walk_hash: u64,
    metadata_incomplete: bool,
    worktree_incomplete: bool,
    incomplete: bool,
}

impl ProbeState {
    fn incomplete_kind(&self) -> Option<WatchEventKind> {
        if self.metadata_incomplete {
            Some(WatchEventKind::GitMetadata)
        } else if self.worktree_incomplete || self.incomplete {
            Some(WatchEventKind::Worktree)
        } else {
            None
        }
    }

    /// 比较已发布基线与新探测状态，返回变更触发类型；
    /// 任何元数据、工作区或已追踪路径集合/摘要变化均会触发刷新（绝不静默吸收新增或移除的已追踪路径）。
    fn detect_change(&self, next: &Self) -> Option<WatchEventKind> {
        if self.git_metadata_hash != next.git_metadata_hash {
            return Some(WatchEventKind::GitMetadata);
        }
        if self.worktree_walk_hash != next.worktree_walk_hash {
            return Some(WatchEventKind::Worktree);
        }
        if self.tracked_files != next.tracked_files {
            return Some(WatchEventKind::Worktree);
        }
        None
    }
}

/// 监听器绑定的规范仓库身份（每轮探测前后复核，防止工作树根目录被移动、替换或指向符号链接后越界读取）
#[derive(Debug, Clone)]
struct WatcherIdentity {
    repo_id: String,
    worktree_root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    is_linked_worktree: bool,
    worktree_created: Option<SystemTime>,
    git_dir_created: Option<SystemTime>,
}

impl WatcherIdentity {
    fn capture(handle: &RepoHandle) -> Self {
        let worktree_root = handle.worktree_root().to_path_buf();
        let git_dir = handle.git_dir().to_path_buf();
        let common_dir = handle.common_dir().to_path_buf();
        let worktree_created = fs::symlink_metadata(&worktree_root)
            .ok()
            .and_then(|meta| meta.created().ok());
        let git_dir_created = fs::symlink_metadata(&git_dir)
            .ok()
            .and_then(|meta| meta.created().ok());
        Self {
            repo_id: handle.repo_id().to_string(),
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree: handle.is_linked_worktree(),
            worktree_created,
            git_dir_created,
        }
    }

    /// 同步复核工作树根目录、`git_dir`、`common_dir` 与仓库解析结果是否与监听启动时完全一致
    fn verify_sync(&self) -> Result<(), String> {
        verify_canonical_dir_identity("worktree root", &self.worktree_root, self.worktree_created)?;
        verify_canonical_dir_identity("git_dir", &self.git_dir, self.git_dir_created)?;
        if self.common_dir != self.git_dir {
            verify_canonical_dir_identity("common_dir", &self.common_dir, None)?;
        }

        let resolved = resolve_canonical_repo_paths(&self.worktree_root).map_err(|err| {
            format!(
                "Repository identity unavailable at '{}': {}",
                self.worktree_root.display(),
                err.message
            )
        })?;

        let matches = resolved.worktree_root == self.worktree_root
            && resolved.git_dir == self.git_dir
            && resolved.common_dir == self.common_dir
            && resolved.is_linked_worktree == self.is_linked_worktree
            && derive_repo_id(&resolved.git_dir) == self.repo_id;

        if !matches {
            return Err(format!(
                "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                self.repo_id,
                self.worktree_root.display(),
                self.git_dir.display(),
                self.common_dir.display(),
                self.is_linked_worktree,
                resolved.worktree_root.display(),
                resolved.git_dir.display(),
                resolved.common_dir.display(),
                resolved.is_linked_worktree,
            ));
        }

        Ok(())
    }
}

fn verify_canonical_dir_identity(
    label: &str,
    expected_canonical: &Path,
    expected_created: Option<SystemTime>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(expected_canonical).map_err(|err| {
        format!(
            "Watched {label} '{}' is no longer accessible: {err}",
            expected_canonical.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "Watched {label} '{}' was replaced by a symlink or non-directory",
            expected_canonical.display()
        ));
    }
    if let (Some(expected_ts), Ok(actual_ts)) = (expected_created, meta.created()) {
        if actual_ts != expected_ts {
            return Err(format!(
                "Watched {label} '{}' directory identity changed (replaced in place)",
                expected_canonical.display()
            ));
        }
    }
    let actual_canon = fs::canonicalize(expected_canonical).map_err(|err| {
        format!(
            "Failed to canonicalize watched {label} '{}': {err}",
            expected_canonical.display()
        )
    })?;
    if actual_canon != expected_canonical {
        return Err(format!(
            "Watched {label} '{}' canonical path drifted to '{}'",
            expected_canonical.display(),
            actual_canon.display()
        ));
    }
    Ok(())
}

/// 工作区遍历期间必须整棵跳过的实际 `git_dir` / `common_dir` 子树集合（支持工作树内任意名称 separate git dir，如 `.meta`）
struct ExcludedSubtrees {
    canonical_paths: Vec<PathBuf>,
    rel_from_worktree: Vec<PathBuf>,
}

impl ExcludedSubtrees {
    fn from_identity(identity: &WatcherIdentity) -> Self {
        let mut canonical_paths = Vec::new();
        let mut rel_from_worktree = Vec::new();

        let clean_wt = clean_lexical_path(&identity.worktree_root);
        let candidates = [&identity.git_dir, &identity.common_dir];
        for dir in candidates {
            let clean = clean_lexical_path(dir);
            if !canonical_paths.contains(&clean) {
                canonical_paths.push(clean.clone());
            }
            if let Ok(canon) = fs::canonicalize(dir) {
                if !canonical_paths.contains(&canon) {
                    canonical_paths.push(canon.clone());
                }
                if let Ok(rel) = canon.strip_prefix(&identity.worktree_root) {
                    let clean_rel = clean_lexical_path(rel);
                    if !clean_rel.as_os_str().is_empty()
                        && clean_rel.as_path() != Path::new(".")
                        && !rel_from_worktree.contains(&clean_rel)
                    {
                        rel_from_worktree.push(clean_rel);
                    }
                }
            }
            if let Ok(rel) = clean.strip_prefix(&clean_wt) {
                let clean_rel = clean_lexical_path(rel);
                if !clean_rel.as_os_str().is_empty()
                    && clean_rel.as_path() != Path::new(".")
                    && !rel_from_worktree.contains(&clean_rel)
                {
                    rel_from_worktree.push(clean_rel);
                }
            }
        }

        Self {
            canonical_paths,
            rel_from_worktree,
        }
    }

    fn is_excluded(&self, abs_path: &Path, rel_path: &Path) -> bool {
        if self
            .rel_from_worktree
            .iter()
            .any(|ex| rel_path == ex || rel_path.starts_with(ex))
        {
            return true;
        }
        let clean_abs = clean_lexical_path(abs_path);
        self.canonical_paths
            .iter()
            .any(|ex| clean_abs == *ex || clean_abs.starts_with(ex))
    }
}

#[derive(Debug)]
enum ProbeError {
    IdentityDrifted(String),
    Cancelled,
    Failed(AppError),
}

enum SafeOpenError {
    NotRegularOrSymlink,
    IdentityDrifted(String),
    Io,
}

enum ProbeIoError {
    Cancelled,
    IdentityDrifted(String),
    NotRegularOrSymlink,
    Io,
}

#[derive(Debug, Clone, Copy)]
struct FileHashBudget {
    full_hash_limit: u64,
    sample_bytes: usize,
}

struct ProbeRunCtx<'a> {
    limits: ProbeLimits,
    remaining_io_bytes: &'a mut u64,
    cancel_flag: &'a AtomicBool,
    incomplete: bool,
}

impl ProbeRunCtx<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire)
    }
}

/// 将无碰撞编码的 `repo_path` 解码并拆分为安全的仓内相对路径与路径段（拒绝 `..`、绝对路径与 NUL）
fn decode_safe_repo_rel_segments(encoded_repo_path: &str) -> Option<(PathBuf, Vec<OsString>)> {
    if encoded_repo_path.is_empty() {
        return None;
    }
    let raw_bytes = decode_repo_path_bytes(encoded_repo_path).ok()?;
    if raw_bytes.is_empty() || raw_bytes.contains(&0) {
        return None;
    }
    if raw_bytes[0] == b'/' || raw_bytes.starts_with(b"\\\\") {
        return None;
    }
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return None;
    }

    let mut rel_path = PathBuf::new();
    let mut segments = Vec::new();
    for seg_bytes in raw_bytes.split(|&b| b == b'/') {
        if seg_bytes.is_empty() || seg_bytes == b"." || seg_bytes == b".." {
            return None;
        }
        if seg_bytes.contains(&b'\\') && seg_bytes.split(|&b| b == b'\\').any(|p| p == b"..") {
            return None;
        }
        let seg_path = platform::path_buf_from_raw_bytes(seg_bytes).ok()?;
        let mut comp_iter = seg_path.components();
        let Component::Normal(normal_seg) = comp_iter.next()? else {
            return None;
        };
        if comp_iter.next().is_some() {
            return None;
        }
        rel_path.push(normal_seg);
        segments.push(normal_seg.to_os_string());
    }

    if segments.is_empty() {
        None
    } else {
        Some((rel_path, segments))
    }
}

fn verify_no_symlink_components_under(root: &Path, target: &Path) -> Result<bool, SafeOpenError> {
    let Ok(rel) = target.strip_prefix(root) else {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Target path '{}' escaped canonical root '{}'",
            target.display(),
            root.display()
        )));
    };
    let mut cursor = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cursor.push(seg);
                let meta = fs::symlink_metadata(&cursor).map_err(|_| SafeOpenError::Io)?;
                if meta.file_type().is_symlink() {
                    return Ok(false);
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(SafeOpenError::IdentityDrifted(format!(
                    "Unsafe path component while probing '{}'",
                    target.display()
                )));
            }
        }
    }
    Ok(true)
}

/// 跨平台安全打开允许根目录子树内的常规文件：
/// 开前逐段拒绝符号链接并验证规范路径归属，开后基于已打开句柄与路径做二次身份核验，防止根目录替换或符号链接越界读取。
fn open_safe_regular_file_within_root(
    allowed_root: &Path,
    target: &Path,
) -> Result<fs::File, SafeOpenError> {
    let root_meta = fs::symlink_metadata(allowed_root).map_err(|err| {
        SafeOpenError::IdentityDrifted(format!(
            "Watched canonical root '{}' became unavailable: {err}",
            allowed_root.display()
        ))
    })?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Watched canonical root '{}' was replaced by symlink or non-directory",
            allowed_root.display()
        )));
    }
    let canon_root = fs::canonicalize(allowed_root).map_err(|err| {
        SafeOpenError::IdentityDrifted(format!(
            "Failed to canonicalize watched root '{}': {err}",
            allowed_root.display()
        ))
    })?;
    if canon_root != allowed_root {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Watched root '{}' drifted to '{}'",
            allowed_root.display(),
            canon_root.display()
        )));
    }

    if !verify_no_symlink_components_under(allowed_root, target)? {
        return Err(SafeOpenError::NotRegularOrSymlink);
    }

    let canon_target = fs::canonicalize(target).map_err(|_| SafeOpenError::Io)?;
    if !canon_target.starts_with(&canon_root) {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Probed file '{}' resolved outside watched root '{}'",
            target.display(),
            canon_root.display()
        )));
    }

    let file = fs::File::open(&canon_target).map_err(|_| SafeOpenError::Io)?;
    let opened_meta = file.metadata().map_err(|_| SafeOpenError::Io)?;
    if !opened_meta.is_file() {
        return Err(SafeOpenError::NotRegularOrSymlink);
    }

    // 开后二次核验：若根目录或目标文件在打开瞬间被替换/改为符号链接，立即丢弃句柄并拒读
    let post_root_canon = fs::canonicalize(allowed_root).map_err(|err| {
        SafeOpenError::IdentityDrifted(format!(
            "Watched root '{}' became unavailable after open: {err}",
            allowed_root.display()
        ))
    })?;
    if post_root_canon != allowed_root {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Watched root '{}' drifted during file open",
            allowed_root.display()
        )));
    }
    let post_target_meta = fs::symlink_metadata(target).map_err(|_| SafeOpenError::Io)?;
    if post_target_meta.file_type().is_symlink() || !post_target_meta.is_file() {
        return Err(SafeOpenError::NotRegularOrSymlink);
    }
    let post_target_canon = fs::canonicalize(target).map_err(|_| SafeOpenError::Io)?;
    if post_target_canon != canon_target || !post_target_canon.starts_with(&post_root_canon) {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Probed file '{}' drifted during file open",
            target.display()
        )));
    }

    Ok(file)
}

/// 将纯可移植文件元数据纳入指纹：文件类型位、`permissions().readonly()` 及经 `crate::platform` 抽象的可执行位
fn hash_portable_file_meta(
    hasher: &mut Fnv1a64,
    path: &Path,
    meta: &fs::Metadata,
    include_exec_probe: bool,
) {
    let ft = meta.file_type();
    let type_bits =
        u8::from(ft.is_file()) | (u8::from(ft.is_dir()) << 1) | (u8::from(ft.is_symlink()) << 2);
    let readonly_bit = u8::from(meta.permissions().readonly());
    hasher.update(&[type_bits, readonly_bit]);
    if include_exec_probe && ft.is_file() && !ft.is_symlink() {
        hasher.update(&[u8::from(platform::is_executable_file(path))]);
    }
}

fn read_up_to(
    file: &mut fs::File,
    dst: &mut [u8],
    cancel_flag: &AtomicBool,
) -> Result<usize, ProbeIoError> {
    let mut filled = 0usize;
    while filled < dst.len() {
        if cancel_flag.load(Ordering::Acquire) {
            return Err(ProbeIoError::Cancelled);
        }
        match file.read(&mut dst[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(ProbeIoError::Io),
        }
    }
    Ok(filled)
}

/// 在单轮 I/O 预算与防符号链接越界保护下哈希常规文件内容；返回 `Ok(true)` 表示完整覆盖，`Ok(false)` 表示因采样或预算上限未完整覆盖
fn hash_regular_file_content(
    hasher: &mut Fnv1a64,
    allowed_root: &Path,
    path: &Path,
    file_len: u64,
    budget: FileHashBudget,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<bool, ProbeIoError> {
    if ctx.is_cancelled() {
        return Err(ProbeIoError::Cancelled);
    }

    if file_len <= budget.full_hash_limit {
        if *ctx.remaining_io_bytes < file_len {
            hasher.update(b"BUDGET:");
            hasher.update_u64(file_len);
            return Ok(false);
        }
    } else {
        let min_sample_budget = (budget.sample_bytes as u64).saturating_mul(2);
        if *ctx.remaining_io_bytes < min_sample_budget {
            hasher.update(b"BUDGET:");
            hasher.update_u64(file_len);
            return Ok(false);
        }
    }

    let mut file =
        open_safe_regular_file_within_root(allowed_root, path).map_err(|err| match err {
            SafeOpenError::IdentityDrifted(msg) => ProbeIoError::IdentityDrifted(msg),
            SafeOpenError::NotRegularOrSymlink => ProbeIoError::NotRegularOrSymlink,
            SafeOpenError::Io => ProbeIoError::Io,
        })?;
    let mut buf = [0u8; 8 * 1024];

    if file_len <= budget.full_hash_limit {
        let mut remaining = budget.full_hash_limit.min(*ctx.remaining_io_bytes);
        let mut fully_read = false;
        while remaining > 0 {
            if ctx.is_cancelled() {
                return Err(ProbeIoError::Cancelled);
            }
            let chunk_limit = usize::try_from(remaining)
                .unwrap_or(buf.len())
                .min(buf.len());
            match file.read(&mut buf[..chunk_limit]) {
                Ok(0) => {
                    fully_read = true;
                    break;
                }
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    let read_u64 = n as u64;
                    remaining = remaining.saturating_sub(read_u64);
                    *ctx.remaining_io_bytes = ctx.remaining_io_bytes.saturating_sub(read_u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(ProbeIoError::Io),
            }
        }
        // 恰好读满剩余配额时确认是否已到 EOF（防止文件并发增长超过上限被静默截断）
        if !fully_read {
            let mut probe_one = [0u8; 1];
            match file.read(&mut probe_one) {
                Ok(0) => fully_read = true,
                Ok(_) => {
                    hasher.update(b"OVERFLOW:");
                    fully_read = false;
                }
                Err(_) => return Err(ProbeIoError::Io),
            }
        }
        Ok(fully_read)
    } else {
        hasher.update(b"SAMPLED:");
        hasher.update_u64(file_len);
        let mut head = vec![0u8; budget.sample_bytes];
        let head_n = read_up_to(&mut file, &mut head, ctx.cancel_flag)?;
        hasher.update(&head[..head_n]);
        *ctx.remaining_io_bytes = ctx.remaining_io_bytes.saturating_sub(head_n as u64);

        let tail_offset = -i64::try_from(budget.sample_bytes).unwrap_or(16 * 1024);
        if file.seek(SeekFrom::End(tail_offset)).is_ok() {
            let mut tail = vec![0u8; budget.sample_bytes];
            let tail_n = read_up_to(&mut file, &mut tail, ctx.cancel_flag)?;
            hasher.update(&tail[..tail_n]);
            *ctx.remaining_io_bytes = ctx.remaining_io_bytes.saturating_sub(tail_n as u64);
        }
        Ok(false)
    }
}

fn metadata_mtime_nanos(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map_or(0u128, |dur| dur.as_nanos())
}

fn probe_metadata_file_into(
    hasher: &mut Fnv1a64,
    allowed_root: &Path,
    path: &Path,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<(), ProbeError> {
    if ctx.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            hash_portable_file_meta(hasher, path, &meta, false);
            if meta.file_type().is_symlink() {
                hasher.update(b"L");
                if let Ok(target) = fs::read_link(path) {
                    let bytes = target.as_os_str().as_encoded_bytes();
                    hasher.update_u64(bytes.len() as u64);
                    hasher.update(bytes);
                }
            } else if meta.is_file() {
                let len = meta.len();
                hasher.update(b"F");
                hasher.update_u64(len);
                hasher.update_u128(metadata_mtime_nanos(&meta));
                let budget = FileHashBudget {
                    full_hash_limit: ctx.limits.max_metadata_full_hash_bytes,
                    sample_bytes: ctx.limits.metadata_sample_bytes,
                };
                match hash_regular_file_content(hasher, allowed_root, path, len, budget, ctx) {
                    Ok(true) => {}
                    Ok(false) => {
                        ctx.incomplete = true;
                    }
                    Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                    Err(ProbeIoError::IdentityDrifted(msg)) => {
                        return Err(ProbeError::IdentityDrifted(msg));
                    }
                    Err(ProbeIoError::NotRegularOrSymlink) => {
                        hasher.update(b"S");
                        ctx.incomplete = true;
                    }
                    Err(ProbeIoError::Io) => {
                        hasher.update(b"R");
                        ctx.incomplete = true;
                    }
                }
            } else if meta.is_dir() {
                hasher.update(b"D");
            } else {
                hasher.update(b"O");
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            hasher.update(b"M");
        }
        Err(_) => {
            hasher.update(b"E");
            ctx.incomplete = true;
        }
    }
    hasher.update(b"\0");
    Ok(())
}

fn probe_metadata_dir_into(
    hasher: &mut Fnv1a64,
    allowed_root: &Path,
    dir_path: &Path,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<(), ProbeError> {
    if ctx.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    let Ok(root_meta) = fs::symlink_metadata(dir_path) else {
        hasher.update(b"ABSENT\0");
        return Ok(());
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        hasher.update(b"NONDIR\0");
        return Ok(());
    }

    hasher.update(b"DIR\0");
    let mut queue: VecDeque<(PathBuf, PathBuf, usize)> = VecDeque::new();
    queue.push_back((dir_path.to_path_buf(), PathBuf::new(), 0));
    let mut visited = 0usize;

    while let Some((abs_dir, rel_dir, depth)) = queue.pop_front() {
        if ctx.is_cancelled() {
            return Err(ProbeError::Cancelled);
        }
        let Ok(read_dir) = fs::read_dir(&abs_dir) else {
            hasher.update(b"ERRDIR\0");
            ctx.incomplete = true;
            continue;
        };

        let remaining_entries = ctx.limits.max_metadata_dir_entries.saturating_sub(visited);
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        let mut dir_truncated = false;
        for entry_res in read_dir {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            let Ok(entry) = entry_res else {
                ctx.incomplete = true;
                continue;
            };
            if children.len() >= remaining_entries {
                dir_truncated = true;
                ctx.incomplete = true;
                break;
            }
            children.push((entry.file_name(), entry.path()));
        }
        children.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));

        for (file_name, entry_path) in children {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            visited += 1;

            let child_rel = rel_dir.join(&file_name);
            let rel_bytes = child_rel.as_os_str().as_encoded_bytes();
            hasher.update_u64(rel_bytes.len() as u64);
            hasher.update(rel_bytes);

            match fs::symlink_metadata(&entry_path) {
                Ok(meta) => {
                    hash_portable_file_meta(hasher, &entry_path, &meta, false);
                    if meta.file_type().is_symlink() {
                        hasher.update(b"L");
                        if let Ok(target) = fs::read_link(&entry_path) {
                            let bytes = target.as_os_str().as_encoded_bytes();
                            hasher.update_u64(bytes.len() as u64);
                            hasher.update(bytes);
                        }
                    } else if meta.is_dir() {
                        hasher.update(b"D");
                        if depth < ctx.limits.max_metadata_dir_depth {
                            queue.push_back((entry_path, child_rel, depth + 1));
                        } else {
                            hasher.update(b"MDEPTH\0");
                            ctx.incomplete = true;
                        }
                    } else if meta.is_file() {
                        let len = meta.len();
                        hasher.update(b"F");
                        hasher.update_u64(len);
                        hasher.update_u128(metadata_mtime_nanos(&meta));
                        let budget = FileHashBudget {
                            full_hash_limit: ctx.limits.max_metadata_full_hash_bytes,
                            sample_bytes: ctx.limits.metadata_sample_bytes,
                        };
                        match hash_regular_file_content(
                            hasher,
                            allowed_root,
                            &entry_path,
                            len,
                            budget,
                            ctx,
                        ) {
                            Ok(true) => {}
                            Ok(false) => {
                                ctx.incomplete = true;
                            }
                            Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                            Err(ProbeIoError::IdentityDrifted(msg)) => {
                                return Err(ProbeError::IdentityDrifted(msg));
                            }
                            Err(ProbeIoError::NotRegularOrSymlink) => {
                                hasher.update(b"S");
                                ctx.incomplete = true;
                            }
                            Err(ProbeIoError::Io) => {
                                hasher.update(b"R");
                                ctx.incomplete = true;
                            }
                        }
                    } else {
                        hasher.update(b"O");
                    }
                }
                Err(_) => {
                    hasher.update(b"E");
                    ctx.incomplete = true;
                }
            }
            hasher.update(b"\0");
        }

        if dir_truncated {
            hasher.update(b"TRUNC\0");
            return Ok(());
        }
    }

    Ok(())
}

/// 纯只读探测精准白名单内的 Git 元数据路径（绝不扫描、遍历或 stat `objects/`）
fn probe_git_metadata_digest(
    identity: &WatcherIdentity,
    limits: ProbeLimits,
    cancel_flag: &AtomicBool,
) -> Result<(u64, bool), ProbeError> {
    let mut hasher = Fnv1a64::new();
    let mut remaining_io = limits.max_metadata_total_io_bytes;
    let mut ctx = ProbeRunCtx {
        limits,
        remaining_io_bytes: &mut remaining_io,
        cancel_flag,
        incomplete: false,
    };

    for &file_name in WATCHED_GIT_DIR_FILES {
        hasher.update(b"GF:");
        hasher.update(file_name.as_bytes());
        hasher.update(b":");
        probe_metadata_file_into(
            &mut hasher,
            &identity.git_dir,
            &identity.git_dir.join(file_name),
            &mut ctx,
        )?;
    }

    for &dir_name in WATCHED_GIT_DIR_DIRS {
        hasher.update(b"GD:");
        hasher.update(dir_name.as_bytes());
        hasher.update(b":");
        probe_metadata_dir_into(
            &mut hasher,
            &identity.git_dir,
            &identity.git_dir.join(dir_name),
            &mut ctx,
        )?;
    }

    for &file_name in WATCHED_COMMON_DIR_FILES {
        hasher.update(b"CF:");
        hasher.update(file_name.as_bytes());
        hasher.update(b":");
        probe_metadata_file_into(
            &mut hasher,
            &identity.common_dir,
            &identity.common_dir.join(file_name),
            &mut ctx,
        )?;
    }

    for &dir_name in WATCHED_COMMON_DIR_DIRS {
        hasher.update(b"CD:");
        hasher.update(dir_name.as_bytes());
        hasher.update(b":");
        probe_metadata_dir_into(
            &mut hasher,
            &identity.common_dir,
            &identity.common_dir.join(dir_name),
            &mut ctx,
        )?;
    }

    if identity.git_dir != identity.common_dir {
        for &file_name in WATCHED_COMMON_DIR_FILES {
            hasher.update(b"LF:");
            hasher.update(file_name.as_bytes());
            hasher.update(b":");
            probe_metadata_file_into(
                &mut hasher,
                &identity.git_dir,
                &identity.git_dir.join(file_name),
                &mut ctx,
            )?;
        }
        for &dir_name in WATCHED_COMMON_DIR_DIRS {
            hasher.update(b"LD:");
            hasher.update(dir_name.as_bytes());
            hasher.update(b":");
            probe_metadata_dir_into(
                &mut hasher,
                &identity.git_dir,
                &identity.git_dir.join(dir_name),
                &mut ctx,
            )?;
        }
    }

    Ok((hasher.finish(), ctx.incomplete))
}

fn has_symlink_parent(worktree_root: &Path, segments: &[OsString]) -> bool {
    if segments.len() <= 1 {
        return false;
    }
    let mut cursor = worktree_root.to_path_buf();
    for seg in &segments[..segments.len() - 1] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

fn probe_single_tracked_file(
    identity: &WatcherIdentity,
    excluded: &ExcludedSubtrees,
    encoded_repo_path: &str,
    should_hash_content: bool,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<Option<u64>, ProbeError> {
    if ctx.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    let Some((rel_path, segments)) = decode_safe_repo_rel_segments(encoded_repo_path) else {
        return Ok(None);
    };
    let full_path = identity.worktree_root.join(&rel_path);
    if excluded.is_excluded(&full_path, &rel_path) {
        return Ok(None);
    }

    let mut hasher = Fnv1a64::new();
    hasher.update(encoded_repo_path.as_bytes());
    hasher.update(b"\0");

    if has_symlink_parent(&identity.worktree_root, &segments) {
        hasher.update(b"P");
        return Ok(Some(hasher.finish()));
    }

    match fs::symlink_metadata(&full_path) {
        Ok(meta) => {
            hash_portable_file_meta(&mut hasher, &full_path, &meta, true);
            if meta.file_type().is_symlink() {
                hasher.update(b"L");
                if let Ok(target) = fs::read_link(&full_path) {
                    let bytes = target.as_os_str().as_encoded_bytes();
                    hasher.update_u64(bytes.len() as u64);
                    hasher.update(bytes);
                }
            } else if meta.is_file() {
                let len = meta.len();
                hasher.update(b"F");
                hasher.update_u64(len);
                hasher.update_u128(metadata_mtime_nanos(&meta));
                if should_hash_content {
                    let budget = FileHashBudget {
                        full_hash_limit: ctx.limits.max_tracked_full_hash_bytes,
                        sample_bytes: ctx.limits.tracked_sample_bytes,
                    };
                    match hash_regular_file_content(
                        &mut hasher,
                        &identity.worktree_root,
                        &full_path,
                        len,
                        budget,
                        ctx,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                        Err(ProbeIoError::IdentityDrifted(msg)) => {
                            return Err(ProbeError::IdentityDrifted(msg));
                        }
                        Err(ProbeIoError::NotRegularOrSymlink) => {
                            hasher.update(b"S");
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Io) => {
                            hasher.update(b"R");
                            ctx.incomplete = true;
                        }
                    }
                } else {
                    ctx.incomplete = true;
                }
            } else if meta.is_dir() {
                hasher.update(b"D");
            } else {
                hasher.update(b"O");
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => hasher.update(b"M"),
        Err(_) => {
            hasher.update(b"E");
            ctx.incomplete = true;
        }
    }

    Ok(Some(hasher.finish()))
}

/// 单独探测所有已追踪路径（含位于 `.gitignore` 或噪声目录内的已追踪文件），确保修改与权限变更必被感知
fn probe_tracked_files_map(
    identity: &WatcherIdentity,
    excluded: &ExcludedSubtrees,
    tracked_paths: &BTreeSet<String>,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<BTreeMap<String, u64>, ProbeError> {
    let should_hash_content = tracked_paths.len() <= ctx.limits.max_tracked_content_hash_files;
    if !should_hash_content {
        ctx.incomplete = true;
    }
    let mut result = BTreeMap::new();
    for repo_path in tracked_paths {
        if let Some(digest) =
            probe_single_tracked_file(identity, excluded, repo_path, should_hash_content, ctx)?
        {
            result.insert(repo_path.clone(), digest);
        }
    }
    Ok(result)
}

/// 有界只读遍历工作区可见非噪声文件：
/// 1. 递归前严格跳过噪声目录与工作树内任意名称的实际 `git_dir` / `common_dir` 子树（如 `.meta` 及 `objects/`）；
/// 2. 枚举阶段达到条目上限立即截断而不全量收集排序，同时置位 `ctx.incomplete = true` 安排有界权威重扫；
/// 3. 纳入可移植文件类型、`readonly` 与可执行位元信息，且受单轮 I/O 字节预算保护。
fn probe_worktree_walk_digest(
    identity: &WatcherIdentity,
    excluded: &ExcludedSubtrees,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<u64, ProbeError> {
    let mut hasher = Fnv1a64::new();
    let mut queue: VecDeque<(PathBuf, PathBuf, usize)> = VecDeque::new();
    queue.push_back((identity.worktree_root.clone(), PathBuf::new(), 0));

    let mut walked_entries = 0usize;
    let mut hashed_files = 0usize;

    while let Some((abs_dir, rel_dir, depth)) = queue.pop_front() {
        if ctx.is_cancelled() {
            return Err(ProbeError::Cancelled);
        }
        let Ok(read_dir) = fs::read_dir(&abs_dir) else {
            ctx.incomplete = true;
            continue;
        };

        let remaining_entries = ctx
            .limits
            .max_worktree_walk_entries
            .saturating_sub(walked_entries);
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        let mut dir_truncated = false;

        for entry_res in read_dir {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            let Ok(entry) = entry_res else {
                ctx.incomplete = true;
                continue;
            };
            let file_name = entry.file_name();
            let entry_path = entry.path();
            let child_rel = rel_dir.join(&file_name);

            // 直接跳过噪声目录与实际 git_dir/common_dir（零 stat、零递归、零预算消耗）
            if is_noise_dir_name(&file_name) || excluded.is_excluded(&entry_path, &child_rel) {
                continue;
            }
            if children.len() >= remaining_entries {
                dir_truncated = true;
                ctx.incomplete = true;
                break;
            }
            children.push((file_name, entry_path));
        }
        children.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));

        for (file_name, entry_path) in children {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            walked_entries += 1;

            let Ok(meta) = fs::symlink_metadata(&entry_path) else {
                ctx.incomplete = true;
                continue;
            };
            let child_rel = rel_dir.join(&file_name);

            if meta.file_type().is_symlink() {
                let rel_bytes = child_rel.as_os_str().as_encoded_bytes();
                hasher.update(b"WL:");
                hasher.update_u64(rel_bytes.len() as u64);
                hasher.update(rel_bytes);
                hash_portable_file_meta(&mut hasher, &entry_path, &meta, false);
                if let Ok(target) = fs::read_link(&entry_path) {
                    let target_bytes = target.as_os_str().as_encoded_bytes();
                    hasher.update_u64(target_bytes.len() as u64);
                    hasher.update(target_bytes);
                }
                hasher.update(b"\0");
            } else if meta.is_dir() {
                if depth < ctx.limits.max_worktree_walk_depth {
                    queue.push_back((entry_path, child_rel, depth + 1));
                } else {
                    hasher.update(b"WDEPTH\0");
                    ctx.incomplete = true;
                }
            } else if meta.is_file() {
                let rel_bytes = child_rel.as_os_str().as_encoded_bytes();
                let len = meta.len();
                hasher.update(b"WF:");
                hasher.update_u64(rel_bytes.len() as u64);
                hasher.update(rel_bytes);
                hash_portable_file_meta(&mut hasher, &entry_path, &meta, true);
                hasher.update_u64(len);
                hasher.update_u128(metadata_mtime_nanos(&meta));
                if hashed_files < ctx.limits.max_worktree_content_hash_files
                    && len <= ctx.limits.max_worktree_content_hash_bytes
                {
                    hashed_files += 1;
                    let budget = FileHashBudget {
                        full_hash_limit: ctx.limits.max_worktree_content_hash_bytes,
                        sample_bytes: ctx.limits.tracked_sample_bytes,
                    };
                    match hash_regular_file_content(
                        &mut hasher,
                        &identity.worktree_root,
                        &entry_path,
                        len,
                        budget,
                        ctx,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                        Err(ProbeIoError::IdentityDrifted(msg)) => {
                            return Err(ProbeError::IdentityDrifted(msg));
                        }
                        Err(ProbeIoError::NotRegularOrSymlink) => {
                            hasher.update(b"S");
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Io) => {
                            hasher.update(b"R");
                            ctx.incomplete = true;
                        }
                    }
                } else {
                    ctx.incomplete = true;
                }
                hasher.update(b"\0");
            }
        }

        if dir_truncated {
            hasher.update(b"WTRUNC\0");
            return Ok(hasher.finish());
        }
    }

    Ok(hasher.finish())
}

fn collect_tracked_repo_paths(handle: &RepoHandle) -> BTreeSet<String> {
    let fixed = handle.latest_fixed_index_snapshot();
    fixed
        .entries
        .into_iter()
        .map(|entry| entry.repo_path)
        .collect()
}

fn probe_repo_state_sync(
    identity: &WatcherIdentity,
    tracked_paths: &BTreeSet<String>,
    limits: ProbeLimits,
    cancel_flag: &AtomicBool,
) -> Result<ProbeState, ProbeError> {
    if cancel_flag.load(Ordering::Acquire) {
        return Err(ProbeError::Cancelled);
    }
    // 探测前复核工作树根目录与 git_dir 规范化身份，防止漂移后越界读取
    identity
        .verify_sync()
        .map_err(ProbeError::IdentityDrifted)?;

    let excluded = ExcludedSubtrees::from_identity(identity);
    let (git_metadata_hash, metadata_incomplete) =
        probe_git_metadata_digest(identity, limits, cancel_flag)?;

    identity
        .verify_sync()
        .map_err(ProbeError::IdentityDrifted)?;

    let mut remaining_worktree_io = limits.max_probe_total_io_bytes;
    let mut worktree_ctx = ProbeRunCtx {
        limits,
        remaining_io_bytes: &mut remaining_worktree_io,
        cancel_flag,
        incomplete: false,
    };
    let tracked_files =
        probe_tracked_files_map(identity, &excluded, tracked_paths, &mut worktree_ctx)?;
    let worktree_walk_hash = probe_worktree_walk_digest(identity, &excluded, &mut worktree_ctx)?;

    // 探测收尾再次复核根目录身份，拦截探测期间发生的替换竞态
    identity
        .verify_sync()
        .map_err(ProbeError::IdentityDrifted)?;

    let worktree_incomplete = worktree_ctx.incomplete;
    Ok(ProbeState {
        git_metadata_hash,
        tracked_files,
        worktree_walk_hash,
        metadata_incomplete,
        worktree_incomplete,
        incomplete: metadata_incomplete || worktree_incomplete,
    })
}

#[derive(Debug, Default)]
struct PendingBatch {
    event_count: usize,
    first_event_at: Option<TokioInstant>,
    last_event_at: Option<TokioInstant>,
    kind: Option<WatchEventKind>,
    storm_triggered: bool,
}

#[derive(Debug, Clone, Copy)]
struct ReadyBatch {
    event_count: usize,
    kind: WatchEventKind,
    storm_triggered: bool,
}

enum PendingStatus {
    Idle,
    WaitUntil(TokioInstant),
    Ready,
}

fn enqueue_accepted_events(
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

fn inspect_pending_status(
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

fn take_pending_batch_locked(pending: &mut PendingBatch) -> Option<ReadyBatch> {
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
struct BlockingProbeTracker {
    active_count: StdMutex<usize>,
    tx: watch::Sender<usize>,
}

impl BlockingProbeTracker {
    fn new() -> Arc<Self> {
        let (tx, _rx) = watch::channel(0usize);
        Arc::new(Self {
            active_count: StdMutex::new(0),
            tx,
        })
    }

    fn enter(self: &Arc<Self>) -> BlockingProbeGuard {
        let mut count = lock_mutex(&self.active_count);
        *count = count.saturating_add(1);
        let _ = self.tx.send_replace(*count);
        drop(count);
        BlockingProbeGuard {
            tracker: Arc::clone(self),
        }
    }

    fn subscribe(&self) -> watch::Receiver<usize> {
        self.tx.subscribe()
    }
}

struct BlockingProbeGuard {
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
struct LoopExitGuard {
    startup_settled_tx: watch::Sender<bool>,
    loop_exited_tx: watch::Sender<bool>,
}

impl LoopExitGuard {
    fn mark_startup_settled(&self) {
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
struct ProbeSyncState {
    published: Option<ProbeState>,
    observed: Option<ProbeState>,
    dirty_kind: Option<WatchEventKind>,
    consecutive_errors: u32,
    next_retry_at: Option<TokioInstant>,
    startup_reconciled: bool,
    last_probe_incomplete: bool,
    last_authoritative_rescan_at: TokioInstant,
}

impl ProbeSyncState {
    fn new() -> Self {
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

/// 根据快照前后差异（含尚未递增 `index_version` 的 Index 内容指纹变化标志）推断变更事件类型
fn infer_snapshot_change_kind_with_index_hint(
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

fn infer_snapshot_change_kind(before: &RepoSnapshot, after: &RepoSnapshot) -> WatchEventKind {
    infer_snapshot_change_kind_with_index_hint(before, after, false)
}

enum PollDecision {
    NoOp,
    Enqueue(WatchEventKind),
}

#[derive(Clone)]
struct WatcherShared {
    handle: Arc<RepoHandle>,
    /// 启动监听器时绑定的不可变仓库会话令牌（用于会话关闭联动自停与防错代摘除）
    session_token: Arc<RepoSessionToken>,
    config: WatchConfig,
    identity: WatcherIdentity,
    limits: ProbeLimits,
    stopped: Arc<AtomicBool>,
    cancel_token: CancellationToken,
    wakeup: Arc<Notify>,
    pending: Arc<StdMutex<PendingBatch>>,
    metrics: Arc<WatchMetricsAtomic>,
    sync_state: Arc<StdMutex<ProbeSyncState>>,
    probe_epoch: Arc<AtomicU64>,
    scan_mutex: Arc<AsyncMutex<()>>,
    drift_error: Arc<StdMutex<Option<String>>>,
    blocking_probes: Arc<BlockingProbeTracker>,
    #[cfg(test)]
    test_fail_refreshes: Arc<AtomicUsize>,
}

impl WatcherShared {
    /// 查询监听器是否已停止或所属打开会话已被关闭
    fn is_stopped_or_session_closed(&self) -> bool {
        self.stopped.load(Ordering::SeqCst) || self.session_token.is_closed()
    }

    fn drift_error_message(&self) -> Option<String> {
        lock_mutex(&self.drift_error).clone()
    }

    fn ensure_running_for_action(&self) -> Result<(), AppError> {
        if !self.is_stopped_or_session_closed() {
            return Ok(());
        }
        if self.session_token.is_closed() && !self.stopped.swap(true, Ordering::SeqCst) {
            self.cancel_token.cancel();
            self.wakeup.notify_waiters();
        }
        let (state_ver, index_ver) = self.handle.current_versions();
        if let Some(reason) = self.drift_error_message() {
            return Err(AppError::stale_state(
                format!(
                    "Repository watcher '{}' stopped due to identity drift: {reason}",
                    self.handle.repo_id()
                ),
                None,
                Some(state_ver),
                Some(index_ver),
            ));
        }
        Err(AppError::cancelled(
            None,
            format!(
                "Repository watcher '{}' (session {}) is stopped",
                self.handle.repo_id(),
                self.session_token.session_generation()
            ),
            Some(state_ver),
            Some(index_ver),
        ))
    }

    fn record_drift_and_stop(&self, reason: String) {
        let sanitized = sanitize_diagnostic(&reason);
        {
            let mut guard = lock_mutex(&self.drift_error);
            if guard.is_none() {
                *guard = Some(sanitized);
            }
        }
        self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
        self.stopped.store(true, Ordering::SeqCst);
        self.cancel_token.cancel();
        self.wakeup.notify_waiters();
    }

    fn record_transient_failure(&self, kind: WatchEventKind) {
        let now = TokioInstant::now();
        {
            let mut sync = lock_mutex(&self.sync_state);
            sync.dirty_kind = Some(WatchEventKind::merge_batch_kind(sync.dirty_kind, kind));
            sync.consecutive_errors = sync.consecutive_errors.saturating_add(1);
            let backoff = compute_retry_backoff(
                self.config.effective_poll_interval(),
                sync.consecutive_errors,
            );
            sync.next_retry_at = Some(now + backoff);
        }
        self.wakeup.notify_one();
    }

    fn commit_published_probe(&self, probe: ProbeState) {
        let incomplete = probe.incomplete;
        let mut sync = lock_mutex(&self.sync_state);
        sync.last_probe_incomplete = incomplete;
        sync.published = Some(probe.clone());
        sync.observed = Some(probe);
        sync.startup_reconciled = true;
        sync.dirty_kind = None;
        sync.consecutive_errors = 0;
        sync.next_retry_at = None;
        sync.last_authoritative_rescan_at = TokioInstant::now();
        drop(sync);
        self.probe_epoch.fetch_add(1, Ordering::SeqCst);
    }

    async fn verify_identity_async(&self) -> Result<(), String> {
        let identity = self.identity.clone();
        let cancel_flag = Arc::clone(&self.stopped);
        let probe_guard = self.blocking_probes.enter();
        let joined = tokio::task::spawn_blocking(move || {
            let _guard = probe_guard;
            if cancel_flag.load(Ordering::Acquire) {
                return Ok(());
            }
            identity.verify_sync()
        })
        .await;
        match joined {
            Ok(res) => res,
            Err(err) => Err(format!(
                "Failed joining repository identity verification task: {err}"
            )),
        }
    }

    async fn probe_repo_state_async(&self) -> Result<ProbeState, ProbeError> {
        if self.is_stopped_or_session_closed() {
            return Err(ProbeError::Cancelled);
        }
        let identity = self.identity.clone();
        let limits = self.limits;
        let cancel_flag = Arc::clone(&self.stopped);
        let tracked_paths = collect_tracked_repo_paths(&self.handle);
        let probe_guard = self.blocking_probes.enter();

        tokio::task::spawn_blocking(move || {
            let _guard = probe_guard;
            probe_repo_state_sync(&identity, &tracked_paths, limits, &cancel_flag)
        })
        .await
        .map_err(|err| {
            ProbeError::Failed(AppError::internal_error(format!(
                "Failed joining repository watcher probe task: {err}"
            )))
        })?
    }

    fn consume_injected_refresh_failure(&self) -> Result<(), AppError> {
        #[cfg(test)]
        {
            let mut current = self.test_fail_refreshes.load(Ordering::SeqCst);
            while current > 0 {
                match self.test_fail_refreshes.compare_exchange_weak(
                    current,
                    current - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => {
                        return Err(AppError::io_error(
                            "Injected transient refresh_snapshot failure for test",
                        ));
                    }
                    Err(observed) => current = observed,
                }
            }
        }
        Ok(())
    }

    async fn run_refresh_snapshot(&self) -> Result<RepoSnapshot, AppError> {
        self.consume_injected_refresh_failure()?;
        self.handle.refresh_snapshot(Some(&self.cancel_token)).await
    }

    /// 启动期校验专用刷新：先执行纯只读扫描并与当前权威基线对比，在调用
    /// `RepoHandle::try_commit_read_scan` 对外发布/广播新快照之前即完成 `last_event_kind` 更新，
    /// 彻底消除订阅者收到新快照瞬间读取 `metrics().last_event_kind` 仍滞后为 `None` 或旧值的竞态。
    async fn run_refresh_snapshot_aligning_event_kind(
        &self,
        before_snap: &RepoSnapshot,
    ) -> Result<RepoSnapshot, AppError> {
        self.consume_injected_refresh_failure()?;
        if self.cancel_token.is_cancelled() {
            let (cur_state, cur_index) = self.handle.current_versions();
            return Err(AppError::cancelled(
                None,
                "Snapshot refresh cancelled before execution",
                Some(cur_state),
                Some(cur_index),
            ));
        }

        // 复用只读入口完成实时身份复核并取得 EnvFixState，随后按与 `RepoHandle::refresh_snapshot`
        // 相同的票据 + 冻结身份流程执行纯只读扫描（此时尚未对外发布快照）
        let cancel = Some(&self.cancel_token);
        let env_state = self
            .handle
            .run_readonly_task(cancel, |ctx| async move { Ok(ctx.env_state) })
            .await?;

        let ticket = self.handle.begin_read_ticket();
        let expected_identity = FrozenRepoIdentity {
            worktree_root: self.identity.worktree_root.clone(),
            git_dir: self.identity.git_dir.clone(),
            common_dir: self.identity.common_dir.clone(),
            is_linked_worktree: self.identity.is_linked_worktree,
        };
        let extra_envs = self.handle.git_env_overrides();
        let scan = scan_repo_snapshot_with_expected_identity_and_envs(
            self.handle.repo_id(),
            self.handle.worktree_root(),
            Some(&expected_identity),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &env_state,
            &extra_envs,
            cancel,
        )
        .await?;

        // 提交前再次核验实时仓库身份，并在同一只读状态读中捕获最新权威基线用于预推断事件类型
        let (latest_snap, latest_fixed) = self
            .handle
            .run_readonly_task(cancel, |ctx| async move {
                Ok((ctx.snapshot, ctx.fixed_index_snapshot))
            })
            .await?;

        let index_changed = !scan
            .index_fingerprint
            .content_equals(&latest_fixed.index_fingerprint);
        let content_changed = !snapshot_content_equals(&scan.snapshot, &latest_snap);
        let likely_will_commit = !ticket.started_during_write
            && latest_snap.state_version == ticket.captured_state_version
            && latest_snap.index_version == ticket.captured_index_version
            && (index_changed || content_changed);

        let prev_kind = self.metrics.last_event_kind();
        let pre_updated = if likely_will_commit {
            let inferred = infer_snapshot_change_kind_with_index_hint(
                &latest_snap,
                &scan.snapshot,
                index_changed,
            );
            self.metrics.set_last_event_kind(inferred);
            true
        } else {
            false
        };

        let outcome = match self.handle.try_commit_read_scan(ticket, scan) {
            Ok(outcome) => outcome,
            Err(err) => {
                if pre_updated {
                    self.metrics.set_last_event_kind_opt(prev_kind);
                }
                return Err(err);
            }
        };

        if outcome.applied {
            // 若本次仅由 `worktree_fingerprint` 变化触发提交（例如同一脏文件二次编辑），兜底补齐指标
            if !pre_updated {
                let inferred = infer_snapshot_change_kind(before_snap, &outcome.snapshot);
                self.metrics.set_last_event_kind(inferred);
            }
        } else if outcome.snapshot.state_version > before_snap.state_version {
            // 扫描期间并发写入/刷新推进了快照版本：按实际版本跨度对齐事件类型
            let inferred = infer_snapshot_change_kind(before_snap, &outcome.snapshot);
            self.metrics.set_last_event_kind(inferred);
        } else if pre_updated {
            // 未发生任何版本推进（如被并发写代际拒收且版本未前进），还原预写指标避免脏值残留
            self.metrics.set_last_event_kind_opt(prev_kind);
        }

        Ok(outcome.snapshot)
    }

    /// 刷新成功后补齐新纳入 `FixedIndexSnapshot` 的已追踪路径基线并做一次幂等复核：
    /// 确保 `published` 中的新追踪路径摘要严格早于权威快照，避免直接吸收刷新期间到达的新修改。
    async fn reconcile_newly_tracked_paths(
        &self,
        pre_scan_probe: &mut ProbeState,
        after_snap: RepoSnapshot,
        align_event_kind_before_publish: bool,
    ) -> Result<RepoSnapshot, ProbeError> {
        let current_tracked = collect_tracked_repo_paths(&self.handle);
        pre_scan_probe
            .tracked_files
            .retain(|path, _| current_tracked.contains(path));

        let missing_paths: Vec<String> = current_tracked
            .iter()
            .filter(|path| !pre_scan_probe.tracked_files.contains_key(*path))
            .cloned()
            .collect();
        if missing_paths.is_empty() {
            return Ok(after_snap);
        }

        let identity = self.identity.clone();
        let limits = self.limits;
        let cancel_flag = Arc::clone(&self.stopped);
        let total_tracked = current_tracked.len();
        let probe_guard = self.blocking_probes.enter();

        let probed_missing = tokio::task::spawn_blocking(move || {
            let _guard = probe_guard;
            if cancel_flag.load(Ordering::Acquire) {
                return Err(ProbeError::Cancelled);
            }
            identity
                .verify_sync()
                .map_err(ProbeError::IdentityDrifted)?;
            let excluded = ExcludedSubtrees::from_identity(&identity);
            let should_hash_content = total_tracked <= limits.max_tracked_content_hash_files;
            let mut remaining_io = limits.max_probe_total_io_bytes;
            let mut ctx = ProbeRunCtx {
                limits,
                remaining_io_bytes: &mut remaining_io,
                cancel_flag: &cancel_flag,
                incomplete: !should_hash_content,
            };
            let mut entries = Vec::with_capacity(missing_paths.len());
            for repo_path in missing_paths {
                if let Some(digest) = probe_single_tracked_file(
                    &identity,
                    &excluded,
                    &repo_path,
                    should_hash_content,
                    &mut ctx,
                )? {
                    entries.push((repo_path, digest));
                }
            }
            identity
                .verify_sync()
                .map_err(ProbeError::IdentityDrifted)?;
            Ok::<(Vec<(String, u64)>, bool), ProbeError>((entries, ctx.incomplete))
        })
        .await
        .map_err(|err| {
            ProbeError::Failed(AppError::internal_error(format!(
                "Failed joining newly tracked paths probe task: {err}"
            )))
        })??;

        let (entries, missing_incomplete) = probed_missing;
        for (repo_path, digest) in entries {
            pre_scan_probe.tracked_files.insert(repo_path, digest);
        }
        pre_scan_probe.worktree_incomplete |= missing_incomplete;
        pre_scan_probe.incomplete =
            pre_scan_probe.metadata_incomplete || pre_scan_probe.worktree_incomplete;

        // 幂等复核：若新追踪路径在首次刷新到探测基线之间发生了变更，此次刷新会推进版本；若无变化则不虚增版本
        let verified_snap = if align_event_kind_before_publish {
            self.run_refresh_snapshot_aligning_event_kind(&after_snap)
                .await
                .map_err(ProbeError::Failed)?
        } else {
            self.run_refresh_snapshot()
                .await
                .map_err(ProbeError::Failed)?
        };
        let latest_tracked = collect_tracked_repo_paths(&self.handle);
        pre_scan_probe
            .tracked_files
            .retain(|path, _| latest_tracked.contains(path));
        Ok(verified_snap)
    }

    async fn handle_refresh_error(&self, err: AppError, failure_kind: WatchEventKind) -> AppError {
        if self.stopped.load(Ordering::SeqCst) && err.code == AppErrorCode::Cancelled {
            return err;
        }
        if let Err(drift_msg) = self.verify_identity_async().await {
            self.record_drift_and_stop(drift_msg);
            let (state_ver, index_ver) = self.handle.current_versions();
            return AppError::stale_state(
                format!(
                    "Repository watcher '{}' stopped due to identity drift",
                    self.handle.repo_id()
                ),
                None,
                Some(state_ver),
                Some(index_ver),
            );
        }
        self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
        self.record_transient_failure(failure_kind);
        err
    }

    /// 启动期权威校验：核对盘面与 `RepoHandle` 已发布初始快照是否一致，确保启动前变更不被吸收为基线（P1-10）；
    /// 无真实变化时 `refresh_snapshot` 幂等不虚增版本，有变化时在快照对外发布前对齐 `last_event_kind` 且不虚增事件触发统计。
    async fn reconcile_startup_if_needed(&self) {
        let _scan_guard = self.scan_mutex.lock().await;
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let already_reconciled = lock_mutex(&self.sync_state).startup_reconciled;
        if already_reconciled {
            return;
        }

        if let Err(drift_msg) = self.verify_identity_async().await {
            self.record_drift_and_stop(drift_msg);
            return;
        }

        let before_snap = self.handle.latest_snapshot();
        let mut pre_scan_probe = match self.probe_repo_state_async().await {
            Ok(probe) => probe,
            Err(ProbeError::IdentityDrifted(msg)) => {
                self.record_drift_and_stop(msg);
                return;
            }
            Err(ProbeError::Cancelled) => return,
            Err(ProbeError::Failed(_)) => {
                self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
                self.record_transient_failure(WatchEventKind::Worktree);
                return;
            }
        };

        if self.stopped.load(Ordering::SeqCst) {
            return;
        }

        match self
            .run_refresh_snapshot_aligning_event_kind(&before_snap)
            .await
        {
            Ok(after_snap) => match self
                .reconcile_newly_tracked_paths(&mut pre_scan_probe, after_snap, true)
                .await
            {
                Ok(final_snap) => {
                    if final_snap.state_version > before_snap.state_version
                        && self.metrics.last_event_kind().is_none()
                    {
                        let inferred = infer_snapshot_change_kind(&before_snap, &final_snap);
                        self.metrics.set_last_event_kind(inferred);
                    }
                    self.commit_published_probe(pre_scan_probe);
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    self.record_drift_and_stop(msg);
                }
                Err(ProbeError::Cancelled) => {}
                Err(ProbeError::Failed(err)) => {
                    let _ = self
                        .handle_refresh_error(err, WatchEventKind::Worktree)
                        .await;
                }
            },
            Err(err) => {
                let _ = self
                    .handle_refresh_error(err, WatchEventKind::Worktree)
                    .await;
            }
        }
    }

    async fn execute_debounced_batch_locked(
        &self,
        batch: ReadyBatch,
        count_coalesced: bool,
    ) -> Result<RepoSnapshot, AppError> {
        self.ensure_running_for_action()?;
        if let Err(drift_msg) = self.verify_identity_async().await {
            self.record_drift_and_stop(drift_msg);
            return self
                .ensure_running_for_action()
                .map(|()| self.handle.latest_snapshot());
        }

        let mut pre_scan_probe = match self.probe_repo_state_async().await {
            Ok(probe) => probe,
            Err(ProbeError::IdentityDrifted(msg)) => {
                self.record_drift_and_stop(msg);
                return self
                    .ensure_running_for_action()
                    .map(|()| self.handle.latest_snapshot());
            }
            Err(ProbeError::Cancelled) => {
                let (state_ver, index_ver) = self.handle.current_versions();
                return Err(AppError::cancelled(
                    None,
                    format!("Repository watcher '{}' is stopped", self.handle.repo_id()),
                    Some(state_ver),
                    Some(index_ver),
                ));
            }
            Err(ProbeError::Failed(err)) => {
                self.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
                self.record_transient_failure(batch.kind);
                return Err(err);
            }
        };

        if count_coalesced {
            let coalesced = batch.event_count.saturating_sub(1) as u64;
            if coalesced > 0 {
                self.metrics
                    .coalesced_events
                    .fetch_add(coalesced, Ordering::SeqCst);
            }
            if batch.storm_triggered {
                self.metrics.storm_coalesces.fetch_add(1, Ordering::SeqCst);
            }
        }
        self.metrics.scans_triggered.fetch_add(1, Ordering::SeqCst);
        self.metrics.debounced_scans.fetch_add(1, Ordering::SeqCst);
        self.metrics.set_last_event_kind(batch.kind);

        match self.run_refresh_snapshot().await {
            Ok(snapshot) => match self
                .reconcile_newly_tracked_paths(&mut pre_scan_probe, snapshot, false)
                .await
            {
                Ok(final_snap) => {
                    self.commit_published_probe(pre_scan_probe);
                    Ok(final_snap)
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    self.record_drift_and_stop(msg);
                    self.ensure_running_for_action()
                        .map(|()| self.handle.latest_snapshot())
                }
                Err(ProbeError::Cancelled) => {
                    let (state_ver, index_ver) = self.handle.current_versions();
                    Err(AppError::cancelled(
                        None,
                        format!("Repository watcher '{}' is stopped", self.handle.repo_id()),
                        Some(state_ver),
                        Some(index_ver),
                    ))
                }
                Err(ProbeError::Failed(err)) => {
                    Err(self.handle_refresh_error(err, batch.kind).await)
                }
            },
            Err(err) => Err(self.handle_refresh_error(err, batch.kind).await),
        }
    }
}

/// 单仓库定向防抖监听器：以只读轮询与事件注入作为刷新触发信号，防抖合并后统一驱动 `RepoHandle::refresh_snapshot`
///
/// 注：当前使用跨平台纯标准库/Tokio 定向探测、焦点校验与不完整探测有界权威重扫兜底；
/// 原生 `notify` crate 事件源待 `src-tauri/Cargo.toml` 冻结变更审批后直接接入 `notify_raw_paths`。
pub struct RepoWatcher {
    shared: WatcherShared,
    startup_settled_rx: watch::Receiver<bool>,
    loop_exited_rx: watch::Receiver<bool>,
    task_handle: StdMutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for RepoWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoWatcher")
            .field("repo_id", &self.shared.handle.repo_id())
            .field("session_generation", &self.session_generation())
            .field("config", &self.shared.config)
            .field("running", &self.is_running())
            .field("drift_error", &self.drift_error())
            .field("metrics", &self.metrics())
            .finish()
    }
}

impl RepoWatcher {
    /// 启动指定仓库的后台定向防抖监听器（必须在活跃 Tokio runtime 内调用，初始化异步执行不阻塞调用线程）
    pub fn start(handle: Arc<RepoHandle>, config: WatchConfig) -> Result<Self, AppError> {
        let rt_handle = tokio::runtime::Handle::try_current().map_err(|_| {
            AppError::internal_error(
                "Active Tokio runtime is required to start RepoWatcher background task",
            )
        })?;
        let identity = WatcherIdentity::capture(&handle);
        Ok(Self::start_with_prepared(
            &rt_handle,
            handle,
            config,
            identity,
            ProbeLimits::default(),
        ))
    }

    #[cfg(test)]
    fn start_with_limits(
        handle: Arc<RepoHandle>,
        config: WatchConfig,
        limits: ProbeLimits,
    ) -> Result<Self, AppError> {
        let rt_handle = tokio::runtime::Handle::try_current().map_err(|_| {
            AppError::internal_error(
                "Active Tokio runtime is required to start RepoWatcher background task",
            )
        })?;
        let identity = WatcherIdentity::capture(&handle);
        Ok(Self::start_with_prepared(
            &rt_handle, handle, config, identity, limits,
        ))
    }

    fn start_with_prepared(
        rt_handle: &tokio::runtime::Handle,
        handle: Arc<RepoHandle>,
        config: WatchConfig,
        identity: WatcherIdentity,
        limits: ProbeLimits,
    ) -> Self {
        let (startup_settled_tx, startup_settled_rx) = watch::channel(false);
        let (loop_exited_tx, loop_exited_rx) = watch::channel(false);

        let session_token = handle.session_token();
        let shared = WatcherShared {
            handle,
            session_token,
            config,
            identity,
            limits,
            stopped: Arc::new(AtomicBool::new(false)),
            cancel_token: CancellationToken::new(),
            wakeup: Arc::new(Notify::new()),
            pending: Arc::new(StdMutex::new(PendingBatch::default())),
            metrics: Arc::new(WatchMetricsAtomic::default()),
            sync_state: Arc::new(StdMutex::new(ProbeSyncState::new())),
            probe_epoch: Arc::new(AtomicU64::new(0)),
            scan_mutex: Arc::new(AsyncMutex::new(())),
            drift_error: Arc::new(StdMutex::new(None)),
            blocking_probes: BlockingProbeTracker::new(),
            #[cfg(test)]
            test_fail_refreshes: Arc::new(AtomicUsize::new(0)),
        };

        let loop_shared = shared.clone();
        let task_handle = rt_handle.spawn(run_watcher_loop(
            loop_shared,
            startup_settled_tx,
            loop_exited_tx,
        ));

        Self {
            shared,
            startup_settled_rx,
            loop_exited_rx,
            task_handle: StdMutex::new(Some(task_handle)),
        }
    }

    /// 返回当前监听仓库的稳定唯一标识 `repo_id`
    pub fn repo_id(&self) -> &str {
        self.shared.handle.repo_id()
    }

    /// 返回当前监听器绑定的仓库打开会话代次（用于防错代停止校验）
    pub fn session_generation(&self) -> u64 {
        self.shared.session_token.session_generation()
    }

    /// 返回当前监听器绑定的打开会话令牌引用
    pub fn session_token(&self) -> &Arc<RepoSessionToken> {
        &self.shared.session_token
    }

    /// 返回绑定的 `RepoHandle` 引用
    pub fn handle(&self) -> &Arc<RepoHandle> {
        &self.shared.handle
    }

    /// 返回当前生效的监听配置
    pub fn config(&self) -> &WatchConfig {
        &self.shared.config
    }

    /// 查询后台监听任务当前是否仍在运行
    pub fn is_running(&self) -> bool {
        !self.shared.is_stopped_or_session_closed() && !*self.loop_exited_rx.borrow()
    }

    /// 若监听器因工作树根目录或 `git_dir` 发生漂移而自停，返回脱敏后的漂移错误说明
    pub fn drift_error(&self) -> Option<String> {
        self.shared.drift_error_message()
    }

    /// 查询最近一次探测是否触发条目/深度/I/O 预算上限并安排了有界权威重扫
    pub fn is_last_probe_incomplete(&self) -> bool {
        lock_mutex(&self.shared.sync_state).last_probe_incomplete
    }

    /// 获取当前监听器指标快照（无锁原子读取）
    pub fn metrics(&self) -> WatchMetrics {
        self.shared.metrics.snapshot()
    }

    /// 使用当前仓库路径上下文对指定路径执行定向分类
    pub fn classify_path(&self, path: &Path) -> WatchedPathClass {
        classify_watched_path(
            self.shared.handle.worktree_root(),
            self.shared.handle.git_dir(),
            self.shared.handle.common_dir(),
            path,
        )
    }

    /// 测试专用：注入连续 `count` 次暂时性 `refresh_snapshot` 失败，用于确定性验证失败保留脏状态与退避重试
    #[cfg(test)]
    fn inject_transient_refresh_failures(&self, count: usize) {
        self.shared
            .test_fail_refreshes
            .store(count, Ordering::SeqCst);
    }

    /// 注入一批原始变更路径信号（用于外部事件源与确定性风暴/过滤测试）：
    /// - 严格排除 `objects/` 并计入 `ignored_objects_events`；
    /// - 跳过未追踪噪声目录并计入 `ignored_noise_dir_events`，但若路径属于当前 `FixedIndexSnapshot.entries` 中已追踪文件则不漏报；
    /// - 合法事件进入防抖合并队列，唤醒后台任务按防抖窗口统一调用 `RepoHandle::refresh_snapshot`。
    pub fn notify_raw_paths(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.shared.is_stopped_or_session_closed() {
            return;
        }

        let worktree_root = self.shared.handle.worktree_root();
        let git_dir = self.shared.handle.git_dir();
        let common_dir = self.shared.handle.common_dir();
        let clean_worktree = clean_lexical_path(worktree_root);
        let clean_git_dir = clean_lexical_path(git_dir);
        let clean_common_dir = clean_lexical_path(common_dir);

        let mut tracked_segments_cache: Option<HashSet<Vec<OsString>>> = None;
        let mut raw_count = 0u64;
        let mut accepted_count = 0usize;
        let mut ignored_objects = 0u64;
        let mut ignored_noise = 0u64;
        let mut ignored_other = 0u64;
        let mut batch_kind: Option<WatchEventKind> = None;

        for path in paths {
            raw_count = raw_count.saturating_add(1);
            let class = classify_watched_path(worktree_root, git_dir, common_dir, &path);
            match class {
                WatchedPathClass::GitMetadata => {
                    accepted_count = accepted_count.saturating_add(1);
                    batch_kind = Some(WatchEventKind::merge_batch_kind(
                        batch_kind,
                        WatchEventKind::GitMetadata,
                    ));
                }
                WatchedPathClass::Worktree => {
                    accepted_count = accepted_count.saturating_add(1);
                    batch_kind = Some(WatchEventKind::merge_batch_kind(
                        batch_kind,
                        WatchEventKind::Worktree,
                    ));
                }
                WatchedPathClass::IgnoredObjects => {
                    ignored_objects = ignored_objects.saturating_add(1);
                }
                WatchedPathClass::IgnoredNoiseDir => {
                    // 若噪声目录内路径属于当前 Index 已追踪文件，仍需触发重扫确保不漏报
                    let resolved = resolve_candidate_path(
                        &clean_worktree,
                        &clean_git_dir,
                        &clean_common_dir,
                        &path,
                    );
                    let is_tracked = strip_prefix_with_safe_alias(&resolved, &clean_worktree)
                        .is_some_and(|rel| {
                            let tracked_set = tracked_segments_cache.get_or_insert_with(|| {
                                build_tracked_segments_set(&self.shared.handle)
                            });
                            let cand_segs: Vec<OsString> = rel
                                .components()
                                .filter_map(|comp| match comp {
                                    Component::Normal(seg) => Some(seg.to_os_string()),
                                    _ => None,
                                })
                                .collect();
                            !cand_segs.is_empty() && tracked_set.contains(&cand_segs)
                        });

                    if is_tracked {
                        accepted_count = accepted_count.saturating_add(1);
                        batch_kind = Some(WatchEventKind::merge_batch_kind(
                            batch_kind,
                            WatchEventKind::Worktree,
                        ));
                    } else {
                        ignored_noise = ignored_noise.saturating_add(1);
                    }
                }
                WatchedPathClass::IgnoredGitInternal | WatchedPathClass::OutsideRepo => {
                    ignored_other = ignored_other.saturating_add(1);
                }
            }
        }

        self.shared
            .metrics
            .raw_events_received
            .fetch_add(raw_count, Ordering::SeqCst);
        if ignored_objects > 0 {
            self.shared
                .metrics
                .ignored_objects_events
                .fetch_add(ignored_objects, Ordering::SeqCst);
        }
        if ignored_noise > 0 {
            self.shared
                .metrics
                .ignored_noise_dir_events
                .fetch_add(ignored_noise, Ordering::SeqCst);
        }
        if ignored_other > 0 {
            self.shared
                .metrics
                .ignored_other_events
                .fetch_add(ignored_other, Ordering::SeqCst);
        }

        if accepted_count > 0 {
            self.shared
                .metrics
                .accepted_events
                .fetch_add(accepted_count as u64, Ordering::SeqCst);
            if !self.shared.stopped.load(Ordering::SeqCst) {
                let kind = batch_kind.unwrap_or(WatchEventKind::Worktree);
                enqueue_accepted_events(
                    &self.shared.pending,
                    accepted_count,
                    kind,
                    self.shared.config.effective_storm_threshold(),
                    TokioInstant::now(),
                );
                self.shared.wakeup.notify_one();
            }
        }
    }

    /// 等待启动期权威校验落定并立即冲洗当前待合并防抖批次，便于确定性验收验证（已停止实例直接拒绝）
    pub async fn flush(&self) -> Result<RepoSnapshot, AppError> {
        self.shared.ensure_running_for_action()?;
        let mut startup_rx = self.startup_settled_rx.clone();
        while !*startup_rx.borrow_and_update() {
            if self.shared.stopped.load(Ordering::SeqCst) {
                break;
            }
            if startup_rx.changed().await.is_err() {
                break;
            }
        }
        self.shared.ensure_running_for_action()?;

        let _scan_guard = self.shared.scan_mutex.lock().await;
        self.shared.ensure_running_for_action()?;

        let maybe_batch = {
            let mut pending = lock_mutex(&self.shared.pending);
            take_pending_batch_locked(&mut pending)
        };
        if let Some(mut batch) = maybe_batch {
            let prior_dirty = lock_mutex(&self.shared.sync_state).dirty_kind;
            if let Some(dirty_kind) = prior_dirty {
                batch.kind = WatchEventKind::merge_batch_kind(Some(dirty_kind), batch.kind);
            }
            return self
                .shared
                .execute_debounced_batch_locked(batch, true)
                .await;
        }

        let dirty_kind = lock_mutex(&self.shared.sync_state).dirty_kind;
        if let Some(kind) = dirty_kind {
            return self
                .shared
                .execute_debounced_batch_locked(
                    ReadyBatch {
                        event_count: 1,
                        kind,
                        storm_triggered: false,
                    },
                    false,
                )
                .await;
        }

        Ok(self.shared.handle.latest_snapshot())
    }

    /// 窗口切回焦点时立即执行兜底校验与重扫（绕过防抖窗口；已停止实例拒绝执行）
    pub async fn on_window_focus(&self) -> Result<RepoSnapshot, AppError> {
        self.run_immediate_validation(WatchEventKind::FocusValidation)
            .await
    }

    /// 手动刷新入口：立即执行纯只读重扫并返回最新权威快照（已停止实例拒绝执行）
    pub async fn trigger_manual_refresh(&self) -> Result<RepoSnapshot, AppError> {
        self.run_immediate_validation(WatchEventKind::ManualRefresh)
            .await
    }

    async fn run_immediate_validation(
        &self,
        kind: WatchEventKind,
    ) -> Result<RepoSnapshot, AppError> {
        self.shared.ensure_running_for_action()?;
        let _scan_guard = self.shared.scan_mutex.lock().await;
        self.shared.ensure_running_for_action()?;

        if let Err(drift_msg) = self.shared.verify_identity_async().await {
            self.shared.record_drift_and_stop(drift_msg);
            return self
                .shared
                .ensure_running_for_action()
                .map(|()| self.shared.handle.latest_snapshot());
        }

        let mut pre_scan_probe = match self.shared.probe_repo_state_async().await {
            Ok(probe) => probe,
            Err(ProbeError::IdentityDrifted(msg)) => {
                self.shared.record_drift_and_stop(msg);
                return self
                    .shared
                    .ensure_running_for_action()
                    .map(|()| self.shared.handle.latest_snapshot());
            }
            Err(ProbeError::Cancelled) => {
                return self
                    .shared
                    .ensure_running_for_action()
                    .map(|()| self.shared.handle.latest_snapshot());
            }
            Err(ProbeError::Failed(err)) => {
                self.shared
                    .metrics
                    .scan_errors
                    .fetch_add(1, Ordering::SeqCst);
                self.shared.record_transient_failure(kind);
                return Err(err);
            }
        };

        let absorbed = {
            let mut pending = lock_mutex(&self.shared.pending);
            take_pending_batch_locked(&mut pending)
        };
        let failure_fallback_kind = if let Some(batch) = absorbed {
            self.shared
                .metrics
                .coalesced_events
                .fetch_add(batch.event_count as u64, Ordering::SeqCst);
            if batch.storm_triggered {
                self.shared
                    .metrics
                    .storm_coalesces
                    .fetch_add(1, Ordering::SeqCst);
            }
            batch.kind
        } else {
            WatchEventKind::Worktree
        };

        self.shared
            .metrics
            .raw_events_received
            .fetch_add(1, Ordering::SeqCst);
        self.shared
            .metrics
            .accepted_events
            .fetch_add(1, Ordering::SeqCst);
        self.shared
            .metrics
            .scans_triggered
            .fetch_add(1, Ordering::SeqCst);
        match kind {
            WatchEventKind::FocusValidation => {
                self.shared
                    .metrics
                    .focus_validations
                    .fetch_add(1, Ordering::SeqCst);
            }
            WatchEventKind::ManualRefresh => {
                self.shared
                    .metrics
                    .manual_refreshes
                    .fetch_add(1, Ordering::SeqCst);
            }
            WatchEventKind::GitMetadata | WatchEventKind::Worktree => {
                self.shared
                    .metrics
                    .debounced_scans
                    .fetch_add(1, Ordering::SeqCst);
            }
        }
        self.shared.metrics.set_last_event_kind(kind);

        match self.shared.run_refresh_snapshot().await {
            Ok(snapshot) => match self
                .shared
                .reconcile_newly_tracked_paths(&mut pre_scan_probe, snapshot, false)
                .await
            {
                Ok(final_snap) => {
                    self.shared.commit_published_probe(pre_scan_probe);
                    Ok(final_snap)
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    self.shared.record_drift_and_stop(msg);
                    self.shared
                        .ensure_running_for_action()
                        .map(|()| self.shared.handle.latest_snapshot())
                }
                Err(ProbeError::Cancelled) => self
                    .shared
                    .ensure_running_for_action()
                    .map(|()| self.shared.handle.latest_snapshot()),
                Err(ProbeError::Failed(err)) => Err(self
                    .shared
                    .handle_refresh_error(err, failure_fallback_kind)
                    .await),
            },
            Err(err) => Err(self
                .shared
                .handle_refresh_error(err, failure_fallback_kind)
                .await),
        }
    }

    /// 幂等、非阻塞地停止后台监听任务（保留可等待退出信号，确保后续 `stop_and_wait` 仍可真正等待彻底退出）
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel_token.cancel();
        self.shared.wakeup.notify_waiters();
    }

    /// 停止后台监听任务并异步等待后台循环、全部在途阻塞探测与并发扫描彻底退出（即使已先调用 `stop()` 亦有效）
    pub async fn stop_and_wait(&self) {
        self.stop();

        let mut loop_rx = self.loop_exited_rx.clone();
        while !*loop_rx.borrow_and_update() {
            if loop_rx.changed().await.is_err() {
                break;
            }
        }

        let mut probe_rx = self.shared.blocking_probes.subscribe();
        while *probe_rx.borrow_and_update() > 0 {
            if probe_rx.changed().await.is_err() {
                break;
            }
        }

        let task = {
            let mut guard = lock_mutex(&self.task_handle);
            guard.take()
        };
        if let Some(handle) = task {
            let _ = handle.await;
        }

        // 确认所有在途手动刷新/焦点校验/flush 均已释放扫描互斥锁
        let _scan_guard = self.shared.scan_mutex.lock().await;
    }
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_tracked_segments_set(handle: &RepoHandle) -> HashSet<Vec<OsString>> {
    let fixed = handle.latest_fixed_index_snapshot();
    fixed
        .entries
        .into_iter()
        .filter_map(|entry| decode_safe_repo_rel_segments(&entry.repo_path).map(|(_, segs)| segs))
        .collect()
}

async fn run_watcher_loop(
    shared: WatcherShared,
    startup_settled_tx: watch::Sender<bool>,
    loop_exited_tx: watch::Sender<bool>,
) {
    let exit_guard = LoopExitGuard {
        startup_settled_tx,
        loop_exited_tx,
    };

    // 0. 启动后先在后台执行一次权威快照校验（不阻塞 `RepoWatcher::start` 调用线程，且防止启动前变更被吸收）
    shared.reconcile_startup_if_needed().await;
    exit_guard.mark_startup_settled();

    let poll_interval = shared.config.effective_poll_interval();
    let debounce_window = shared.config.effective_debounce_window();
    let max_debounce_wait = shared.config.effective_max_debounce_wait();
    let storm_threshold = shared.config.effective_storm_threshold();
    let incomplete_rescan_interval = effective_incomplete_rescan_interval(poll_interval);

    let mut next_poll_at = TokioInstant::now() + poll_interval;

    loop {
        if shared.is_stopped_or_session_closed() {
            break;
        }

        let now = TokioInstant::now();

        // 1. 防抖队列已到期：优先消费并执行单次重扫（防止慢盘轮询饿死防抖刷新）
        if matches!(
            inspect_pending_status(&shared.pending, now, debounce_window, max_debounce_wait),
            PendingStatus::Ready
        ) {
            drain_and_scan_if_ready(&shared, false).await;
            next_poll_at = TokioInstant::now() + poll_interval;
            continue;
        }

        // 2. 上次刷新失败的退避重试窗口已到期：重新执行受控重扫以恢复脏状态（P1-11）
        let retry_due = {
            let sync = lock_mutex(&shared.sync_state);
            (sync.dirty_kind.is_some() || !sync.startup_reconciled)
                && sync.next_retry_at.is_some_and(|retry_at| now >= retry_at)
        };
        if retry_due {
            drain_and_scan_if_ready(&shared, true).await;
            next_poll_at = TokioInstant::now() + poll_interval;
            continue;
        }

        // 3. 到达轮询周期：先复核根目录身份，再执行纯只读定向探测（绝不 stat objects/ 与实际 git_dir）
        if now >= next_poll_at {
            let before_epoch = shared.probe_epoch.load(Ordering::SeqCst);
            match shared.probe_repo_state_async().await {
                Ok(current_probe) => {
                    shared.metrics.poll_cycles.fetch_add(1, Ordering::SeqCst);
                    if shared.probe_epoch.load(Ordering::SeqCst) == before_epoch {
                        let poll_now = TokioInstant::now();
                        let pending_empty = lock_mutex(&shared.pending).event_count == 0;
                        let decision = {
                            let mut sync = lock_mutex(&shared.sync_state);
                            let incomplete = current_probe.incomplete;
                            let incomplete_kind = current_probe.incomplete_kind();
                            sync.last_probe_incomplete = incomplete;

                            if let Some(ref published) = sync.published {
                                let diff_from_published = published.detect_change(&current_probe);
                                let diff_from_observed =
                                    sync.observed.as_ref().map_or(diff_from_published, |obs| {
                                        obs.detect_change(&current_probe)
                                    });
                                let in_backoff = sync.next_retry_at.is_some();
                                let last_rescan_at = sync.last_authoritative_rescan_at;
                                sync.observed = Some(current_probe);

                                if let Some(kind) = diff_from_published {
                                    sync.dirty_kind = Some(WatchEventKind::merge_batch_kind(
                                        sync.dirty_kind,
                                        kind,
                                    ));
                                    if !in_backoff
                                        && (diff_from_observed.is_some() || pending_empty)
                                    {
                                        PollDecision::Enqueue(kind)
                                    } else {
                                        PollDecision::NoOp
                                    }
                                } else if incomplete
                                    && !in_backoff
                                    && pending_empty
                                    && poll_now.saturating_duration_since(last_rescan_at)
                                        >= incomplete_rescan_interval
                                {
                                    PollDecision::Enqueue(
                                        incomplete_kind.unwrap_or(WatchEventKind::Worktree),
                                    )
                                } else {
                                    PollDecision::NoOp
                                }
                            } else {
                                sync.observed = Some(current_probe);
                                PollDecision::NoOp
                            }
                        };

                        if let PollDecision::Enqueue(kind) = decision {
                            shared
                                .metrics
                                .raw_events_received
                                .fetch_add(1, Ordering::SeqCst);
                            shared
                                .metrics
                                .accepted_events
                                .fetch_add(1, Ordering::SeqCst);
                            enqueue_accepted_events(
                                &shared.pending,
                                1,
                                kind,
                                storm_threshold,
                                TokioInstant::now(),
                            );
                        }
                    }
                }
                Err(ProbeError::IdentityDrifted(msg)) => {
                    shared.record_drift_and_stop(msg);
                    break;
                }
                Err(ProbeError::Cancelled) => {
                    break;
                }
                Err(ProbeError::Failed(_)) => {
                    shared.metrics.scan_errors.fetch_add(1, Ordering::SeqCst);
                    shared.record_transient_failure(WatchEventKind::Worktree);
                }
            }
            next_poll_at = TokioInstant::now() + poll_interval;
            continue;
        }

        // 4. 在独立作用域内先启用 Notify 监听节点再检查全部到期点，彻底消除丢唤醒竞态
        enum WaitAction {
            ScanPending,
            RetryDirty,
            Slept,
        }

        let action = {
            let notified = shared.wakeup.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();

            if shared.is_stopped_or_session_closed() {
                break;
            }

            let check_now = TokioInstant::now();
            let retry_at = {
                let sync = lock_mutex(&shared.sync_state);
                if sync.dirty_kind.is_some() || !sync.startup_reconciled {
                    sync.next_retry_at
                } else {
                    None
                }
            };

            match inspect_pending_status(
                &shared.pending,
                check_now,
                debounce_window,
                max_debounce_wait,
            ) {
                PendingStatus::Ready => WaitAction::ScanPending,
                PendingStatus::WaitUntil(debounce_deadline) => {
                    if retry_at.is_some_and(|t| check_now >= t) {
                        WaitAction::RetryDirty
                    } else {
                        let mut wait_until = next_poll_at.min(debounce_deadline);
                        if let Some(t) = retry_at {
                            wait_until = wait_until.min(t);
                        }
                        let _ = tokio::time::timeout_at(wait_until, notified).await;
                        WaitAction::Slept
                    }
                }
                PendingStatus::Idle => {
                    if retry_at.is_some_and(|t| check_now >= t) {
                        WaitAction::RetryDirty
                    } else {
                        let wait_until = retry_at.map_or(next_poll_at, |t| next_poll_at.min(t));
                        let _ = tokio::time::timeout_at(wait_until, notified).await;
                        WaitAction::Slept
                    }
                }
            }
        };

        match action {
            WaitAction::ScanPending => {
                drain_and_scan_if_ready(&shared, false).await;
                next_poll_at = TokioInstant::now() + poll_interval;
            }
            WaitAction::RetryDirty => {
                drain_and_scan_if_ready(&shared, true).await;
                next_poll_at = TokioInstant::now() + poll_interval;
            }
            WaitAction::Slept => {}
        }
    }
}

async fn drain_and_scan_if_ready(shared: &WatcherShared, allow_dirty_retry: bool) {
    let needs_startup_retry = {
        let sync = lock_mutex(&shared.sync_state);
        !sync.startup_reconciled
    };
    if needs_startup_retry && allow_dirty_retry {
        let has_pending = lock_mutex(&shared.pending).event_count > 0;
        if !has_pending {
            shared.reconcile_startup_if_needed().await;
            return;
        }
    }

    let _scan_guard = shared.scan_mutex.lock().await;
    if shared.is_stopped_or_session_closed() {
        return;
    }

    let maybe_batch = {
        let mut guard = lock_mutex(&shared.pending);
        take_pending_batch_locked(&mut guard)
    };
    if let Some(mut batch) = maybe_batch {
        let prior_dirty = lock_mutex(&shared.sync_state).dirty_kind;
        if let Some(dirty_kind) = prior_dirty {
            batch.kind = WatchEventKind::merge_batch_kind(Some(dirty_kind), batch.kind);
        }
        let _ = shared.execute_debounced_batch_locked(batch, true).await;
    } else if allow_dirty_retry {
        let dirty_kind = lock_mutex(&shared.sync_state).dirty_kind;
        if let Some(kind) = dirty_kind {
            let _ = shared
                .execute_debounced_batch_locked(
                    ReadyBatch {
                        event_count: 1,
                        kind,
                        storm_triggered: false,
                    },
                    false,
                )
                .await;
        }
    }
}

/// 生产入口应用状态使用的仓库监听器注册表类型别名（与 `WatcherManager` 同源）
pub type RepoWatcherRegistry = WatcherManager;

/// 多仓库定向监听器管理器：按规范 `repo_id` 唯一管理 `RepoWatcher` 生命周期与焦点校验分发
#[derive(Debug, Default)]
pub struct WatcherManager {
    watchers: StdMutex<HashMap<String, Arc<RepoWatcher>>>,
}

impl WatcherManager {
    /// 获取进程级全局共享 `WatcherManager` 实例
    pub fn shared() -> &'static Arc<WatcherManager> {
        static SHARED: OnceLock<Arc<WatcherManager>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(WatcherManager::new()))
    }

    /// 创建独立的多仓库监听器管理器实例
    pub fn new() -> Self {
        Self {
            watchers: StdMutex::new(HashMap::new()),
        }
    }

    /// 创建 `Arc<WatcherManager>` 实例
    pub fn new_shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// 为指定仓库原子启动（或幂等复用同句柄同会话代次活跃中的）定向防抖监听器：
    /// - 若句柄所属打开会话已关闭，立即拒绝启动并返回 `StaleState`；
    /// - 锁内执行二次检查与非阻塞任务派生，消除并发注册返回已停止旧实例的竞态（P2-05 / P1-05）。
    pub fn watch_repo(
        &self,
        handle: Arc<RepoHandle>,
        config: WatchConfig,
    ) -> Result<Arc<RepoWatcher>, AppError> {
        if handle.is_closed() {
            let (state_ver, index_ver) = handle.current_versions();
            return Err(AppError::stale_state(
                format!(
                    "Refusing to start watcher for closed repository session '{}' (gen={})",
                    handle.repo_id(),
                    handle.session_generation()
                ),
                None,
                Some(state_ver),
                Some(index_ver),
            ));
        }

        let rt_handle = tokio::runtime::Handle::try_current().map_err(|_| {
            AppError::internal_error(
                "Active Tokio runtime is required to start RepoWatcher background task",
            )
        })?;
        let repo_id = handle.repo_id().to_string();
        let target_generation = handle.session_generation();
        let identity = WatcherIdentity::capture(&handle);

        let (watcher, displaced) = {
            let mut guard = lock_mutex(&self.watchers);
            if handle.is_closed() {
                let (state_ver, index_ver) = handle.current_versions();
                return Err(AppError::stale_state(
                    format!(
                        "Repository session '{}' (gen={target_generation}) closed before watcher registration",
                        handle.repo_id()
                    ),
                    None,
                    Some(state_ver),
                    Some(index_ver),
                ));
            }
            if let Some(existing) = guard.get(&repo_id) {
                if Arc::ptr_eq(existing.handle(), &handle)
                    && existing.session_generation() == target_generation
                    && existing.is_running()
                    && existing.config() == &config
                {
                    return Ok(Arc::clone(existing));
                }
            }

            let created = Arc::new(RepoWatcher::start_with_prepared(
                &rt_handle,
                handle,
                config,
                identity,
                ProbeLimits::default(),
            ));
            let old = guard.insert(repo_id, Arc::clone(&created));
            (created, old)
        };

        if let Some(old_watcher) = displaced {
            old_watcher.stop();
        }
        Ok(watcher)
    }

    /// 按 `repo_id` 获取已注册的监听器句柄
    pub fn get_watcher(&self, repo_id: &str) -> Option<Arc<RepoWatcher>> {
        let trimmed = repo_id.trim();
        let guard = lock_mutex(&self.watchers);
        guard.get(trimmed).cloned()
    }

    /// 仅当当前注册的监听器绑定的是指定 `session_generation` 时原子摘除并返回具体实例（不触发停止）；
    /// 若注册表中已是关闭后立即重开产生的新代次监听器，绝不触碰并返回 `None`，彻底消除错代停机竞态（P1-05）。
    pub fn take_watcher_for_session(
        &self,
        repo_id: &str,
        session_generation: u64,
    ) -> Option<Arc<RepoWatcher>> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() || session_generation == 0 {
            return None;
        }
        let mut guard = lock_mutex(&self.watchers);
        let matches_generation = guard
            .get(trimmed)
            .is_some_and(|watcher| watcher.session_generation() == session_generation);
        if matches_generation {
            guard.remove(trimmed)
        } else {
            None
        }
    }

    /// 仅当当前注册的监听器绑定的是指定 `session_generation` 时原子摘除并在锁外非阻塞触发 `stop()`，
    /// 返回被摘除的具体实例供调用方在锁外执行 `stop_and_wait().await`。
    pub fn unwatch_session(
        &self,
        repo_id: &str,
        session_generation: u64,
    ) -> Option<Arc<RepoWatcher>> {
        let removed = self.take_watcher_for_session(repo_id, session_generation);
        if let Some(ref watcher) = removed {
            watcher.stop();
        }
        removed
    }

    /// 仅当当前注册的监听器绑定的是指定 `session_generation` 时原子摘除并在锁外等待该具体实例彻底退出，
    /// 绝不误伤重开后的新代次监听器。
    pub async fn unwatch_session_and_wait(&self, repo_id: &str, session_generation: u64) -> bool {
        let removed = self.take_watcher_for_session(repo_id, session_generation);
        if let Some(watcher) = removed {
            watcher.stop_and_wait().await;
            true
        } else {
            false
        }
    }

    /// 停止并移除指定仓库的监听器（同步非阻塞入口，返回是否实际移除了条目）
    pub fn unwatch_repo(&self, repo_id: &str) -> bool {
        let trimmed = repo_id.trim();
        let removed = {
            let mut guard = lock_mutex(&self.watchers);
            guard.remove(trimmed)
        };
        if let Some(watcher) = removed {
            watcher.stop();
            true
        } else {
            false
        }
    }

    /// 移除指定仓库的监听器并异步等待其后台循环与在途阻塞探测彻底退出（供 `repo_close` 生产关闭路径调用）
    pub async fn unwatch_repo_and_wait(&self, repo_id: &str) -> bool {
        let trimmed = repo_id.trim();
        let removed = {
            let mut guard = lock_mutex(&self.watchers);
            guard.remove(trimmed)
        };
        if let Some(watcher) = removed {
            watcher.stop_and_wait().await;
            true
        } else {
            false
        }
    }

    /// 列出当前已注册监听的全部 `repo_id`（按字典序稳定排列）
    pub fn watched_repo_ids(&self) -> Vec<String> {
        let guard = lock_mutex(&self.watchers);
        let mut ids: Vec<String> = guard.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// 对指定受监听仓库执行窗口焦点切回校验刷新
    pub async fn on_window_focus(&self, repo_id: &str) -> Result<RepoSnapshot, AppError> {
        let watcher = self.get_watcher(repo_id).ok_or_else(|| {
            AppError::invalid_input(format!("Repository watcher is not registered: {repo_id}"))
        })?;
        watcher.on_window_focus().await
    }

    /// 对当前全部受监听仓库执行窗口焦点切回校验刷新
    pub async fn on_window_focus_all(&self) -> Vec<(String, Result<RepoSnapshot, AppError>)> {
        let targets: Vec<(String, Arc<RepoWatcher>)> = {
            let guard = lock_mutex(&self.watchers);
            let mut list: Vec<(String, Arc<RepoWatcher>)> = guard
                .iter()
                .map(|(id, watcher)| (id.clone(), Arc::clone(watcher)))
                .collect();
            list.sort_by(|a, b| a.0.cmp(&b.0));
            list
        };

        let mut results = Vec::with_capacity(targets.len());
        for (repo_id, watcher) in targets {
            let outcome = watcher.on_window_focus().await;
            results.push((repo_id, outcome));
        }
        results
    }

    /// 对指定受监听仓库触发手动刷新
    pub async fn trigger_manual_refresh(&self, repo_id: &str) -> Result<RepoSnapshot, AppError> {
        let watcher = self.get_watcher(repo_id).ok_or_else(|| {
            AppError::invalid_input(format!("Repository watcher is not registered: {repo_id}"))
        })?;
        watcher.trigger_manual_refresh().await
    }

    /// 安全停止并清空全部受管仓库监听器（非阻塞，安全用于 `Drop` 与应用退出钩子）
    pub fn stop_all(&self) {
        let drained: Vec<Arc<RepoWatcher>> = {
            let mut guard = lock_mutex(&self.watchers);
            guard.drain().map(|(_, watcher)| watcher).collect()
        };
        for watcher in drained {
            watcher.stop();
        }
    }

    /// 安全停止并异步等待全部受管仓库监听器彻底退出
    pub async fn stop_all_and_wait(&self) {
        let drained: Vec<Arc<RepoWatcher>> = {
            let mut guard = lock_mutex(&self.watchers);
            guard.drain().map(|(_, watcher)| watcher).collect()
        };
        for watcher in drained {
            watcher.stop_and_wait().await;
        }
    }
}

impl Drop for WatcherManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::process::Command;

    use crate::env_fix::EnvFixState;
    use crate::ipc::{FileChangeStatus, RepoOperationKind};
    use crate::platform::strip_inherited_git_env;
    use crate::repo_manager::RepoManager;

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "turret-watcher-{prefix}-{}-{}",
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
            .worker_threads(2)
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
        let output = cmd.output().expect("spawn git helper");
        assert!(
            output.status.success(),
            "git {args:?} failed in {}: stdout={}, stderr={}",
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
        fs::write(dir.join("README.md"), "initial\n").expect("write README.md");
        run_git(dir, &["add", "README.md"]);
        run_git(dir, &["commit", "-m", "init commit"]);
    }

    #[test]
    fn classify_watched_path_covers_allowlist_objects_noise_and_linked_worktree() {
        let wt = Path::new("/workspace/repo");
        let git = Path::new("/workspace/repo/.git");
        let common = git;

        // 1. `git_dir` 精确白名单路径
        for name in [
            "HEAD",
            "index",
            "MERGE_HEAD",
            "REBASE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "packed-refs",
        ] {
            assert_eq!(
                classify_watched_path(wt, git, common, &git.join(name)),
                WatchedPathClass::GitMetadata,
                "expected GitMetadata for {name}"
            );
        }
        for subpath in [
            "rebase-merge/msgnum",
            "rebase-apply/next",
            "sequencer/todo",
            "refs/heads/main",
            "refs/tags/v1.0.0",
        ] {
            assert_eq!(
                classify_watched_path(wt, git, common, &git.join(subpath)),
                WatchedPathClass::GitMetadata,
                "expected GitMetadata for {subpath}"
            );
        }

        // 2. 严格排除 `objects/` 下任意路径
        for obj_path in [
            git.join("objects"),
            git.join("objects/ab/cdef0123456789"),
            git.join("objects/pack/pack-abc.pack"),
            PathBuf::from(".git/objects/info/packs"),
        ] {
            assert_eq!(
                classify_watched_path(wt, git, common, &obj_path),
                WatchedPathClass::IgnoredObjects
            );
        }

        // 3. 非白名单 Git 内部文件忽略（不触发扫描）
        for internal in ["logs/HEAD", "index.lock", "hooks/pre-commit", "config"] {
            assert_eq!(
                classify_watched_path(wt, git, common, &git.join(internal)),
                WatchedPathClass::IgnoredGitInternal
            );
        }

        // 4. 工作区巨型噪声目录（含嵌套）与有效路径（含用户自定义 `src/objects/`）
        for noise in [
            "node_modules/pkg/index.js",
            "packages/web/node_modules/a.js",
            "target/debug/app",
            "src-tauri/target/release/turret",
            "dist/bundle.js",
            "build/output.js",
            ".next/cache/chunk.js",
            ".cache/data.bin",
        ] {
            assert_eq!(
                classify_watched_path(wt, git, common, &wt.join(noise)),
                WatchedPathClass::IgnoredNoiseDir,
                "expected IgnoredNoiseDir for {noise}"
            );
        }

        assert_eq!(
            classify_watched_path(wt, git, common, &wt.join("src/main.rs")),
            WatchedPathClass::Worktree
        );
        assert_eq!(
            classify_watched_path(wt, git, common, &wt.join("src/objects/model.rs")),
            WatchedPathClass::Worktree
        );
        assert_eq!(
            classify_watched_path(wt, git, common, Path::new("src/relative.rs")),
            WatchedPathClass::Worktree
        );
        assert_eq!(
            classify_watched_path(wt, git, common, Path::new("../outside/escape.rs")),
            WatchedPathClass::OutsideRepo
        );

        // 5. linked worktree：`git_dir` 与 `common_dir` 分离场景
        let linked_wt = Path::new("/workspace/wt-feature");
        let linked_git = Path::new("/workspace/main/.git/worktrees/wt-feature");
        let linked_common = Path::new("/workspace/main/.git");

        assert_eq!(
            classify_watched_path(
                linked_wt,
                linked_git,
                linked_common,
                &linked_git.join("HEAD")
            ),
            WatchedPathClass::GitMetadata
        );
        assert_eq!(
            classify_watched_path(
                linked_wt,
                linked_git,
                linked_common,
                &linked_git.join("index")
            ),
            WatchedPathClass::GitMetadata
        );
        assert_eq!(
            classify_watched_path(
                linked_wt,
                linked_git,
                linked_common,
                &linked_common.join("packed-refs")
            ),
            WatchedPathClass::GitMetadata
        );
        assert_eq!(
            classify_watched_path(
                linked_wt,
                linked_git,
                linked_common,
                &linked_common.join("refs/heads/feature")
            ),
            WatchedPathClass::GitMetadata
        );
        assert_eq!(
            classify_watched_path(
                linked_wt,
                linked_git,
                linked_common,
                &linked_common.join("objects/ab/123456")
            ),
            WatchedPathClass::IgnoredObjects
        );
        // 主仓自己的 HEAD 不属于该 linked worktree 的局部状态，归为内部忽略
        assert_eq!(
            classify_watched_path(
                linked_wt,
                linked_git,
                linked_common,
                &linked_common.join("HEAD")
            ),
            WatchedPathClass::IgnoredGitInternal
        );
    }

    #[test]
    fn objects_storm_is_strictly_excluded_and_triggers_zero_scans() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("objects-exclude");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let index_path = handle.git_dir().join("index");
            let index_before = fs::read(&index_path).expect("read index before");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

            // 真实写入 objects/ 下文件 + 注入 200 条 objects/ 路径风暴，验证轮询与事件过滤均零触发
            let obj_dir = handle.git_dir().join("objects").join("zz");
            fs::create_dir_all(&obj_dir).expect("create synthetic object dir");
            fs::write(obj_dir.join("001122334455"), b"synthetic-object-payload")
                .expect("write synthetic object file");

            let mut object_paths = Vec::with_capacity(201);
            for idx in 0..200usize {
                object_paths.push(
                    handle
                        .git_dir()
                        .join("objects")
                        .join("ab")
                        .join(format!("obj_{idx:04}")),
                );
            }
            // 同时注入未规范化原始路径别名（如 macOS `/var/...`），验证绝不漏判为仓外路径
            object_paths.push(
                repo_dir
                    .join(".git")
                    .join("objects")
                    .join("ff")
                    .join("nonexistent_alias"),
            );
            watcher.notify_raw_paths(object_paths);

            let poll_deadline = TokioInstant::now() + Duration::from_secs(3);
            while watcher.metrics().poll_cycles < 2 {
                assert!(
                    TokioInstant::now() < poll_deadline,
                    "background poller should complete at least 2 poll cycles"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            let flushed = watcher.flush().await.expect("flush watcher");
            assert_eq!(flushed.state_version, init_snap.state_version);

            let metrics = watcher.metrics();
            assert_eq!(metrics.ignored_objects_events, 201);
            assert_eq!(metrics.accepted_events, 0);
            assert_eq!(metrics.scans_triggered, 0);
            assert!(metrics.poll_cycles >= 2);

            let index_after = fs::read(&index_path).expect("read index after");
            assert_eq!(index_before, index_after);

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn noise_dir_storm_ignored_and_valid_storm_coalesced_into_single_scan() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("storm-coalesce");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let config = WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(50),
                max_debounce_wait: Duration::from_millis(200),
                storm_coalesce_threshold: 8,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

            // 1. 纯噪声目录路径风暴应全部忽略且不触发扫描
            let mut noise_paths = Vec::with_capacity(60);
            for idx in 0..30usize {
                noise_paths.push(
                    handle
                        .worktree_root()
                        .join("node_modules")
                        .join(format!("pkg_{idx}"))
                        .join("index.js"),
                );
                noise_paths.push(
                    handle
                        .worktree_root()
                        .join("target")
                        .join("debug")
                        .join(format!("dep_{idx}.o")),
                );
            }
            watcher.notify_raw_paths(noise_paths);
            let snap_after_noise = watcher.flush().await.expect("flush after noise");
            assert_eq!(snap_after_noise.state_version, init_snap.state_version);
            let m_noise = watcher.metrics();
            assert_eq!(m_noise.ignored_noise_dir_events, 60);
            assert_eq!(m_noise.scans_triggered, 0);

            // 2. 真实修改文件并注入混合风暴（objects + noise + 30 条有效工作区路径），验证合并为单次扫描
            fs::write(
                handle.worktree_root().join("README.md"),
                "updated by storm\n",
            )
            .expect("modify README.md");
            let mut mixed_storm = Vec::with_capacity(70);
            for idx in 0..20usize {
                mixed_storm.push(
                    handle
                        .git_dir()
                        .join("objects")
                        .join("cd")
                        .join(format!("blob_{idx}")),
                );
                mixed_storm.push(
                    handle
                        .worktree_root()
                        .join("dist")
                        .join(format!("chunk_{idx}.js")),
                );
            }
            for idx in 0..30usize {
                mixed_storm.push(
                    handle
                        .worktree_root()
                        .join("src")
                        .join(format!("mod_{idx}.rs")),
                );
            }
            watcher.notify_raw_paths(mixed_storm);

            // 等待防抖窗口自动触发（不手动 flush），验证真实后台异步防抖生效
            let mut rx = handle.subscribe();
            let changed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
            assert!(
                changed.is_ok(),
                "debounced storm scan should broadcast new snapshot"
            );

            let latest = handle.latest_snapshot();
            assert!(latest.state_version > init_snap.state_version);
            assert!(latest.files.iter().any(|entry| {
                entry.repo_path == "README.md"
                    && entry.worktree_status == FileChangeStatus::Modified
            }));

            let m_after = watcher.metrics();
            assert_eq!(m_after.ignored_objects_events, 20);
            assert_eq!(m_after.ignored_noise_dir_events, 80);
            assert_eq!(m_after.accepted_events, 30);
            assert_eq!(m_after.coalesced_events, 29);
            assert_eq!(m_after.storm_coalesces, 1);
            assert_eq!(m_after.scans_triggered, 1);
            assert_eq!(m_after.debounced_scans, 1);
            assert_eq!(m_after.last_event_kind, Some(WatchEventKind::Worktree));

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn poller_detects_tracked_ignored_and_tracked_noise_dir_files_without_mutating_index() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("tracked-ignored");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            // 预先追踪命中 .gitignore 的文件以及位于 node_modules/ 噪声目录内的已追踪文件
            fs::write(repo_dir.join("tracked.log"), b"log-v1\n").expect("write tracked.log");
            let tracked_noise_dir = repo_dir.join("node_modules").join("vendor");
            fs::create_dir_all(&tracked_noise_dir).expect("create node_modules/vendor");
            fs::write(tracked_noise_dir.join("keep.js"), b"export const v = 1;\n")
                .expect("write tracked noise file");
            run_git(
                &repo_dir,
                &["add", "-f", "tracked.log", "node_modules/vendor/keep.js"],
            );
            run_git(
                &repo_dir,
                &["commit", "-m", "track ignored and noise files"],
            );

            fs::write(repo_dir.join(".gitignore"), b"*.log\nnode_modules/\n")
                .expect("write .gitignore");
            run_git(&repo_dir, &["add", ".gitignore"]);
            run_git(&repo_dir, &["commit", "-m", "add gitignore"]);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let index_path = handle.git_dir().join("index");
            let index_before = fs::read(&index_path).expect("read index before");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
            let mut rx = handle.subscribe();

            // 1. 写入大量未追踪 node_modules/ 噪声不应触发扫描
            let cycles_before_noise = watcher.metrics().poll_cycles;
            for idx in 0..25usize {
                let pkg_dir = handle
                    .worktree_root()
                    .join("node_modules")
                    .join(format!("untracked_pkg_{idx}"));
                fs::create_dir_all(&pkg_dir).expect("create untracked pkg dir");
                fs::write(pkg_dir.join("index.js"), b"module.exports = 0;\n")
                    .expect("write untracked noise file");
            }
            let noise_deadline = TokioInstant::now() + Duration::from_secs(3);
            while watcher.metrics().poll_cycles < cycles_before_noise + 2 {
                assert!(
                    TokioInstant::now() < noise_deadline,
                    "poller should finish at least 2 cycles after noise writes"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert_eq!(watcher.metrics().scans_triggered, 0);
            assert_eq!(
                handle.latest_snapshot().state_version,
                init_snap.state_version
            );

            // 2. 修改已追踪但命中 *.log 忽略规则的文件（保持同字节长度，检验内容指纹感知）
            fs::write(handle.worktree_root().join("tracked.log"), b"log-v2\n")
                .expect("modify tracked.log");
            tokio::time::timeout(Duration::from_secs(3), rx.changed())
                .await
                .expect("poller must detect tracked-but-ignored file edit")
                .expect("watch channel active");
            let snap1 = rx.borrow_and_update().clone();
            assert!(snap1.files.iter().any(|entry| {
                entry.repo_path == "tracked.log"
                    && entry.worktree_status == FileChangeStatus::Modified
            }));

            // 3. 修改位于噪声目录 `node_modules/` 内的已追踪文件，轮询必须检出
            fs::write(
                handle
                    .worktree_root()
                    .join("node_modules")
                    .join("vendor")
                    .join("keep.js"),
                b"export const v = 2;\n",
            )
            .expect("modify tracked file inside node_modules");
            tokio::time::timeout(Duration::from_secs(3), rx.changed())
                .await
                .expect("poller must detect tracked file inside noise dir")
                .expect("watch channel active");
            let snap2 = rx.borrow_and_update().clone();
            assert!(snap2.files.iter().any(|entry| {
                entry.repo_path == "node_modules/vendor/keep.js"
                    && entry.worktree_status == FileChangeStatus::Modified
            }));

            // 4. 通过 notify_raw_paths 注入该已追踪噪声目录路径，也绝不应被归为噪声忽略
            let noise_ignored_before = watcher.metrics().ignored_noise_dir_events;
            let scans_before = watcher.metrics().scans_triggered;
            watcher.notify_raw_paths(vec![handle
                .worktree_root()
                .join("node_modules/vendor/keep.js")]);
            let _ = watcher.flush().await.expect("flush tracked noise path");
            let m_final = watcher.metrics();
            assert_eq!(m_final.ignored_noise_dir_events, noise_ignored_before);
            assert_eq!(m_final.scans_triggered, scans_before + 1);

            // 5. 全程纯只读扫描绝不改写 .git/index
            let index_after = fs::read(&index_path).expect("read index after");
            assert_eq!(index_before, index_after);

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn focus_validation_and_manual_refresh_bypass_debounce_and_detect_external_changes() {
        let rt = build_current_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("focus-manual");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            // 设置极长轮询与防抖窗口，验证焦点校验与手动刷新立即生效
            let config = WatchConfig {
                poll_interval: Duration::from_secs(60),
                debounce_window: Duration::from_secs(60),
                max_debounce_wait: Duration::from_secs(60),
                storm_coalesce_threshold: 16,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

            fs::write(
                handle.worktree_root().join("focus_check.txt"),
                b"from focus\n",
            )
            .expect("write focus_check.txt");
            let focus_snap = watcher
                .on_window_focus()
                .await
                .expect("on_window_focus should refresh immediately");
            assert!(focus_snap.state_version > init_snap.state_version);
            assert!(focus_snap
                .files
                .iter()
                .any(|entry| entry.repo_path == "focus_check.txt"));

            let m1 = watcher.metrics();
            assert_eq!(m1.focus_validations, 1);
            assert_eq!(m1.manual_refreshes, 0);
            assert_eq!(m1.scans_triggered, 1);
            assert_eq!(m1.last_event_kind, Some(WatchEventKind::FocusValidation));

            fs::write(
                handle.worktree_root().join("manual_check.txt"),
                b"from manual\n",
            )
            .expect("write manual_check.txt");
            let manual_snap = watcher
                .trigger_manual_refresh()
                .await
                .expect("trigger_manual_refresh should refresh immediately");
            assert!(manual_snap.state_version > focus_snap.state_version);
            assert!(manual_snap
                .files
                .iter()
                .any(|entry| entry.repo_path == "manual_check.txt"));

            let m2 = watcher.metrics();
            assert_eq!(m2.focus_validations, 1);
            assert_eq!(m2.manual_refreshes, 1);
            assert_eq!(m2.scans_triggered, 2);
            assert_eq!(m2.last_event_kind, Some(WatchEventKind::ManualRefresh));

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn stop_drop_and_watcher_manager_shutdown_cleanly_without_blocking() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("stop-drop-manager");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let repo_mgr = RepoManager::new(EnvFixState::new());
            let (handle, _) = repo_mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(100),
                storm_coalesce_threshold: 8,
            };

            // 1. 显式 stop 幂等且立即停止运行标记
            let watcher =
                RepoWatcher::start(Arc::clone(&handle), config.clone()).expect("start watcher");
            assert!(watcher.is_running());
            watcher.stop();
            watcher.stop();
            assert!(!watcher.is_running());

            // 2. 直接 Drop 监听器不阻塞当前 Tokio runtime
            {
                let ephemeral = RepoWatcher::start(Arc::clone(&handle), config.clone())
                    .expect("start ephemeral watcher");
                assert!(ephemeral.is_running());
            }

            // 3. WatcherManager 注册、幂等复用、焦点广播与统一停机
            let watch_mgr = WatcherManager::new();
            let w1 = watch_mgr
                .watch_repo(Arc::clone(&handle), config.clone())
                .expect("register watcher");
            let w2 = watch_mgr
                .watch_repo(Arc::clone(&handle), config)
                .expect("idempotent register watcher");
            assert!(Arc::ptr_eq(&w1, &w2));
            assert_eq!(
                watch_mgr.watched_repo_ids(),
                vec![handle.repo_id().to_string()]
            );

            let focus_results = watch_mgr.on_window_focus_all().await;
            assert_eq!(focus_results.len(), 1);
            assert!(focus_results[0].1.is_ok());

            assert!(watch_mgr.unwatch_repo(handle.repo_id()));
            assert!(!watch_mgr.unwatch_repo(handle.repo_id()));
            assert!(!w1.is_running());
            assert!(watch_mgr.watched_repo_ids().is_empty());

            // 4. 校验辅助方法与辅助枚举映射
            assert!(WatchedPathClass::GitMetadata.should_trigger_refresh());
            assert!(WatchedPathClass::Worktree.should_trigger_refresh());
            assert!(!WatchedPathClass::IgnoredObjects.should_trigger_refresh());
            assert!(!WatchedPathClass::IgnoredNoiseDir.should_trigger_refresh());
            assert_eq!(
                WatchedPathClass::GitMetadata.to_event_kind(),
                Some(WatchEventKind::GitMetadata)
            );
            assert_eq!(
                WatchedPathClass::Worktree.to_event_kind(),
                Some(WatchEventKind::Worktree)
            );
            assert_eq!(WatchedPathClass::IgnoredObjects.to_event_kind(), None);
        });
    }

    #[test]
    fn poller_detects_git_metadata_operation_markers_and_linked_worktree_refs() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("git-metadata-linked");
            let main_dir = tmp.path().join("main-repo");
            init_test_repo(&main_dir);

            let linked_dir = tmp.path().join("linked-wt");
            let linked_str = linked_dir.to_string_lossy().into_owned();
            run_git(
                &main_dir,
                &["worktree", "add", "-b", "feature-wt", &linked_str],
            );

            let repo_mgr = RepoManager::new(EnvFixState::new());
            let (wt_handle, init_snap) = repo_mgr
                .open_repo_handle(&linked_dir, None)
                .await
                .expect("open linked worktree");
            assert!(wt_handle.is_linked_worktree());
            assert_ne!(wt_handle.git_dir(), wt_handle.common_dir());

            let head_oid = init_snap
                .head_oid
                .expect("linked worktree should have valid head_oid");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher =
                RepoWatcher::start(Arc::clone(&wt_handle), config).expect("start linked watcher");
            // 先落定启动期校验基线，确保后续步骤真实由轮询链路检出且避免与启动期探测产生 ABA 交错
            let _ = watcher.flush().await.expect("settle startup");
            let mut rx = wt_handle.subscribe();

            // 1. 写入 linked worktree 专属 `git_dir/MERGE_HEAD`，轮询应检出并刷新为 Merging 状态
            let merge_head_path = wt_handle.git_dir().join("MERGE_HEAD");
            fs::write(&merge_head_path, format!("{head_oid}\n")).expect("write MERGE_HEAD");
            tokio::time::timeout(Duration::from_secs(3), rx.changed())
                .await
                .expect("poller must detect MERGE_HEAD creation")
                .expect("watch channel active");
            let merging_snap = rx.borrow_and_update().clone();
            assert_eq!(merging_snap.operation_kind, RepoOperationKind::Merging);
            let merge_metric_deadline = TokioInstant::now() + Duration::from_secs(3);
            while watcher.metrics().last_event_kind != Some(WatchEventKind::GitMetadata) {
                assert!(
                    TokioInstant::now() < merge_metric_deadline,
                    "watcher metrics.last_event_kind must reflect GitMetadata after MERGE_HEAD creation (metrics={:?})",
                    watcher.metrics()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                watcher.metrics().last_event_kind,
                Some(WatchEventKind::GitMetadata)
            );

            // 2. 清理 MERGE_HEAD 并在共享 `common_dir/refs/` 下创建新分支引用，轮询应检出 GitMetadata 变更
            fs::remove_file(&merge_head_path).expect("remove MERGE_HEAD");
            tokio::time::timeout(Duration::from_secs(3), rx.changed())
                .await
                .expect("poller must detect MERGE_HEAD removal")
                .expect("watch channel active");
            let clean_snap = rx.borrow_and_update().clone();
            assert_eq!(clean_snap.operation_kind, RepoOperationKind::None);
            let _ = watcher.flush().await.expect("settle MERGE_HEAD removal");

            let scans_before_ref = watcher.metrics().scans_triggered;
            run_git(&main_dir, &["branch", "shared-ref-check"]);
            run_git(&main_dir, &["pack-refs", "--all"]);

            let deadline = TokioInstant::now() + Duration::from_secs(3);
            loop {
                let m = watcher.metrics();
                if m.scans_triggered > scans_before_ref
                    && m.last_event_kind == Some(WatchEventKind::GitMetadata)
                {
                    break;
                }
                assert!(
                    TokioInstant::now() < deadline,
                    "poller must detect common_dir refs/ and packed-refs updates (metrics={m:?})"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(
                watcher.metrics().last_event_kind,
                Some(WatchEventKind::GitMetadata)
            );

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn startup_reconciliation_updates_last_event_kind_before_publishing_snapshot() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("startup-metrics-before-publish");
            let main_dir = tmp.path().join("main-repo");
            init_test_repo(&main_dir);

            let linked_dir = tmp.path().join("linked-wt");
            let linked_str = linked_dir.to_string_lossy().into_owned();
            run_git(
                &main_dir,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "feature-startup-order",
                    &linked_str,
                ],
            );

            let repo_mgr = RepoManager::new(EnvFixState::new());
            let (wt_handle, init_snap) = repo_mgr
                .open_repo_handle(&linked_dir, None)
                .await
                .expect("open linked worktree");
            let head_oid = init_snap
                .head_oid
                .expect("linked worktree should have valid head_oid");

            let long_poll_cfg = WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };

            // 1. 干净仓库启动期校验不得污染 last_event_kind 且不虚增 scans_triggered
            let clean_watcher = RepoWatcher::start(Arc::clone(&wt_handle), long_poll_cfg.clone())
                .expect("start clean watcher");
            let _ = clean_watcher.flush().await.expect("settle clean startup");
            let clean_metrics = clean_watcher.metrics();
            assert_eq!(clean_metrics.last_event_kind, None);
            assert_eq!(clean_metrics.scans_triggered, 0);
            clean_watcher.stop_and_wait().await;

            // 2. 启动前写入 MERGE_HEAD：仅靠启动期校验发布 Merging 快照，收到广播瞬间即须可见 GitMetadata（零等待）
            let merge_head_path = wt_handle.git_dir().join("MERGE_HEAD");
            let mut rx_meta = wt_handle.subscribe();
            fs::write(&merge_head_path, format!("{head_oid}\n")).expect("write MERGE_HEAD");

            let meta_watcher = RepoWatcher::start(Arc::clone(&wt_handle), long_poll_cfg.clone())
                .expect("start startup git-metadata watcher");
            tokio::time::timeout(Duration::from_secs(3), rx_meta.changed())
                .await
                .expect("startup reconciliation must broadcast MERGE_HEAD change")
                .expect("watch channel active");
            let immediate_meta_kind = meta_watcher.metrics().last_event_kind;
            let merging_snap = rx_meta.borrow_and_update().clone();
            assert_eq!(merging_snap.operation_kind, RepoOperationKind::Merging);
            assert_eq!(
                immediate_meta_kind,
                Some(WatchEventKind::GitMetadata),
                "last_event_kind must be updated before snapshot publication"
            );
            assert_eq!(meta_watcher.metrics().scans_triggered, 0);
            meta_watcher.stop_and_wait().await;

            // 3. 恢复干净基线后在启动前修改工作区文件：收到广播瞬间即须可见 Worktree（零等待）
            fs::remove_file(&merge_head_path).expect("remove MERGE_HEAD");
            let _ = wt_handle
                .refresh_snapshot(None)
                .await
                .expect("refresh after removing MERGE_HEAD");
            let mut rx_wt = wt_handle.subscribe();
            fs::write(
                wt_handle.worktree_root().join("README.md"),
                "modified before startup reconciliation\n",
            )
            .expect("modify README.md");

            let wt_watcher = RepoWatcher::start(Arc::clone(&wt_handle), long_poll_cfg)
                .expect("start startup worktree watcher");
            tokio::time::timeout(Duration::from_secs(3), rx_wt.changed())
                .await
                .expect("startup reconciliation must broadcast worktree change")
                .expect("watch channel active");
            let immediate_wt_kind = wt_watcher.metrics().last_event_kind;
            let wt_snap = rx_wt.borrow_and_update().clone();
            assert!(wt_snap.files.iter().any(|entry| {
                entry.repo_path == "README.md"
                    && entry.worktree_status == FileChangeStatus::Modified
            }));
            assert_eq!(
                immediate_wt_kind,
                Some(WatchEventKind::Worktree),
                "last_event_kind must be updated before worktree snapshot publication"
            );
            assert_eq!(wt_watcher.metrics().scans_triggered, 0);
            wt_watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn continuous_event_stream_respects_max_debounce_wait_without_starvation() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("max-debounce-wait");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let config = WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(120),
                max_debounce_wait: Duration::from_millis(150),
                storm_coalesce_threshold: 4,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

            // 每 25ms 持续注入事件（远小于 120ms 防抖窗口，静默窗口无法到期），验证 150ms 上限仍会触发合并扫描
            let mut sent_events = 0u64;
            for idx in 0..40usize {
                watcher.notify_raw_paths(vec![handle
                    .worktree_root()
                    .join("src")
                    .join(format!("stream_{idx}.rs"))]);
                sent_events += 1;
                if watcher.metrics().scans_triggered >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }

            let metrics = watcher.metrics();
            assert!(
                metrics.scans_triggered >= 1,
                "max_debounce_wait must prevent indefinite debounce starvation"
            );
            assert!(
                metrics.scans_triggered < sent_events,
                "continuous stream should be coalesced into fewer scans than raw events"
            );
            assert!(metrics.coalesced_events > 0);

            watcher.stop_and_wait().await;
        });
    }

    fn rename_dir_with_retry(from: &Path, to: &Path) {
        let mut last_err = None;
        for _ in 0..20 {
            match fs::rename(from, to) {
                Ok(()) => return,
                Err(err) => {
                    last_err = Some(err);
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
        }
        panic!(
            "failed to rename {} -> {}: {:?}",
            from.display(),
            to.display(),
            last_err
        );
    }

    #[test]
    fn separate_git_dir_inside_worktree_excludes_meta_and_objects_from_worktree_walk() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("separate-git-dir");
            let repo_dir = tmp.path().join("repo");
            let meta_dir = repo_dir.join(".meta");
            fs::create_dir_all(&repo_dir).expect("create repo dir");

            let meta_str = meta_dir.to_string_lossy().into_owned();
            run_git(
                &repo_dir,
                &["init", "-b", "main", "--separate-git-dir", &meta_str],
            );
            run_git(&repo_dir, &["config", "user.name", "Turret Test"]);
            run_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
            fs::write(repo_dir.join(".gitignore"), ".meta/\n").expect("write .gitignore");
            fs::write(repo_dir.join("README.md"), "initial\n").expect("write README.md");
            run_git(&repo_dir, &["add", ".gitignore", "README.md"]);
            run_git(&repo_dir, &["commit", "-m", "init separate git dir repo"]);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open separate git dir repo");

            let canon_meta = fs::canonicalize(&meta_dir).expect("canonicalize .meta");
            assert_eq!(handle.git_dir(), canon_meta.as_path());
            assert_eq!(
                classify_watched_path(
                    handle.worktree_root(),
                    handle.git_dir(),
                    handle.common_dir(),
                    &handle.git_dir().join("objects/ab/cdef0123"),
                ),
                WatchedPathClass::IgnoredObjects
            );
            assert_eq!(
                classify_watched_path(
                    handle.worktree_root(),
                    handle.git_dir(),
                    handle.common_dir(),
                    Path::new(".meta/objects/ff/9999"),
                ),
                WatchedPathClass::IgnoredObjects
            );
            assert_eq!(
                classify_watched_path(
                    handle.worktree_root(),
                    handle.git_dir(),
                    handle.common_dir(),
                    &handle.git_dir().join("HEAD"),
                ),
                WatchedPathClass::GitMetadata
            );

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
            let _ = watcher.flush().await.expect("settle startup");

            let cycles_before = watcher.metrics().poll_cycles;
            // 在工作树内部的 `.meta/objects/` 与 `.meta/logs/` 制造写入风暴，工作区遍历必须整棵跳过 `.meta`
            let obj_dir = handle.git_dir().join("objects").join("zz");
            fs::create_dir_all(&obj_dir).expect("create .meta/objects/zz");
            let mut raw_obj_paths = Vec::with_capacity(50);
            for idx in 0..50usize {
                let obj_file = obj_dir.join(format!("obj_{idx:04}"));
                if idx < 30 {
                    fs::write(&obj_file, b"synthetic-separate-git-dir-object")
                        .expect("write synthetic object under .meta/objects");
                }
                raw_obj_paths.push(obj_file);
            }
            let logs_dir = handle.git_dir().join("logs");
            fs::create_dir_all(&logs_dir).expect("create .meta/logs");
            fs::write(
                logs_dir.join("noise.log"),
                b"non-watched git internal log\n",
            )
            .expect("write .meta/logs/noise.log");
            watcher.notify_raw_paths(raw_obj_paths);

            let poll_deadline = TokioInstant::now() + Duration::from_secs(3);
            while watcher.metrics().poll_cycles < cycles_before + 3 {
                assert!(
                    TokioInstant::now() < poll_deadline,
                    "poller should finish at least 3 cycles after .meta/objects writes"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            let flushed = watcher.flush().await.expect("flush after .meta storm");
            assert_eq!(flushed.state_version, init_snap.state_version);
            let metrics = watcher.metrics();
            assert_eq!(metrics.ignored_objects_events, 50);
            assert_eq!(metrics.scans_triggered, 0);

            // 确认常规工作区文件变更仍可正常感知
            let mut rx = handle.subscribe();
            fs::write(
                handle.worktree_root().join("README.md"),
                "updated in separate git dir worktree\n",
            )
            .expect("edit README.md");
            tokio::time::timeout(Duration::from_secs(3), rx.changed())
                .await
                .expect("watcher must still detect real worktree edit")
                .expect("watch channel active");
            assert!(rx.borrow_and_update().files.iter().any(|entry| {
                entry.repo_path == "README.md"
                    && entry.worktree_status == FileChangeStatus::Modified
            }));

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn pre_start_changes_are_reconciled_and_not_absorbed_as_initial_baseline() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("pre-start-change");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");
            assert!(init_snap.files.is_empty());

            let mut rx = handle.subscribe();

            // 初始快照发布后、监听器启动前发生外部变更，启动后必须触发刷新而非被直接吸收为基线
            fs::write(
                handle.worktree_root().join("README.md"),
                "modified before watcher start\n",
            )
            .expect("modify README.md before start");
            fs::write(
                handle.worktree_root().join("pre_start.txt"),
                "created before watcher start\n",
            )
            .expect("create pre_start.txt before start");

            let long_poll_cfg = WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher =
                RepoWatcher::start(Arc::clone(&handle), long_poll_cfg).expect("start watcher");

            tokio::time::timeout(Duration::from_secs(3), rx.changed())
                .await
                .expect("startup reconciliation must broadcast pre-start changes")
                .expect("watch channel active");
            let reconciled = watcher.flush().await.expect("flush after startup");
            assert!(reconciled.state_version > init_snap.state_version);
            assert!(reconciled.files.iter().any(|entry| {
                entry.repo_path == "README.md"
                    && entry.worktree_status == FileChangeStatus::Modified
            }));
            assert!(reconciled
                .files
                .iter()
                .any(|entry| entry.repo_path == "pre_start.txt"));
            watcher.stop_and_wait().await;

            // 再次启动短周期监听，确认后续新增修改仍可被检测
            let fast_cfg = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher2 =
                RepoWatcher::start(Arc::clone(&handle), fast_cfg).expect("start second watcher");
            let _ = watcher2.flush().await.expect("settle second startup");
            let mut rx2 = handle.subscribe();
            fs::write(
                handle.worktree_root().join("post_start.txt"),
                "created after watcher start\n",
            )
            .expect("create post_start.txt");
            tokio::time::timeout(Duration::from_secs(3), rx2.changed())
                .await
                .expect("poller must detect post-start file creation")
                .expect("watch channel active");
            assert!(rx2
                .borrow_and_update()
                .files
                .iter()
                .any(|entry| entry.repo_path == "post_start.txt"));

            watcher2.stop_and_wait().await;
        });
    }

    #[test]
    fn failed_refresh_preserves_dirty_state_and_recovers_on_bounded_retry() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("retry-after-fail");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
            let _ = watcher.flush().await.expect("settle startup");

            // 注入 2 次连续暂时性刷新失败，然后仅修改一次文件且此后不再触碰磁盘
            watcher.inject_transient_refresh_failures(2);
            fs::write(
                handle.worktree_root().join("README.md"),
                "must survive transient refresh failure\n",
            )
            .expect("modify README.md once");

            let deadline = TokioInstant::now() + Duration::from_secs(5);
            loop {
                let latest = handle.latest_snapshot();
                let updated = latest.state_version > init_snap.state_version
                    && latest.files.iter().any(|entry| {
                        entry.repo_path == "README.md"
                            && entry.worktree_status == FileChangeStatus::Modified
                    });
                if updated {
                    break;
                }
                assert!(
                    TokioInstant::now() < deadline,
                    "bounded retry must recover failed refresh without requiring another disk write (metrics={:?})",
                    watcher.metrics()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            let metrics = watcher.metrics();
            assert!(
                metrics.scan_errors >= 2,
                "expected at least 2 recorded transient scan errors, got {}",
                metrics.scan_errors
            );

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn worktree_root_drift_stops_watcher_without_reading_outside_files() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("root-drift");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            // 跨平台构造替换目录：指向另一独立 separate git dir 并含越界哨兵文件（不使用平台专属 symlink API）
            let decoy_dir = tmp.path().join("decoy");
            let other_git_dir = tmp.path().join("other-git-dir");
            fs::create_dir_all(&decoy_dir).expect("create decoy dir");
            let other_git_str = other_git_dir.to_string_lossy().into_owned();
            run_git(
                &decoy_dir,
                &["init", "-b", "main", "--separate-git-dir", &other_git_str],
            );
            fs::write(
                decoy_dir.join("outside_secret.txt"),
                "OUTSIDE_SECRET_DO_NOT_READ\n",
            )
            .expect("write outside_secret.txt");
            fs::write(decoy_dir.join("README.md"), "REPLACED_REPO_CONTENT\n")
                .expect("write decoy README.md");

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, init_snap) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open original repo");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(40),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };
            let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
            let _ = watcher.flush().await.expect("settle startup");

            // 移走原工作树并在原路径替换为指向他处的仓库目录
            let moved_dir = tmp.path().join("repo-moved");
            rename_dir_with_retry(&repo_dir, &moved_dir);
            rename_dir_with_retry(&decoy_dir, &repo_dir);

            let deadline = TokioInstant::now() + Duration::from_secs(5);
            while watcher.is_running() {
                assert!(
                    TokioInstant::now() < deadline,
                    "watcher must stop automatically upon worktree root identity drift"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            assert!(!watcher.is_running());
            assert!(
                watcher.drift_error().is_some(),
                "drift error must be recorded when worktree root is replaced"
            );
            assert!(watcher.metrics().scan_errors >= 1);

            let latest = handle.latest_snapshot();
            assert_eq!(latest.state_version, init_snap.state_version);
            assert!(
                latest
                    .files
                    .iter()
                    .all(|entry| entry.repo_path != "outside_secret.txt"),
                "drifted watcher must never publish files from replaced directory"
            );

            // 漂移自停后拒绝手动刷新、焦点校验与 flush
            assert!(watcher.on_window_focus().await.is_err());
            assert!(watcher.trigger_manual_refresh().await.is_err());
            assert!(watcher.flush().await.is_err());

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn probe_detects_portable_metadata_changes_and_marks_incomplete_for_bounded_rescan() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("portable-meta-incomplete");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let script_path = repo_dir.join("tool.sh");
            fs::write(&script_path, "#!/bin/sh\necho ok\n").expect("write tool.sh");
            run_git(&repo_dir, &["add", "tool.sh"]);
            run_git(&repo_dir, &["commit", "-m", "add tool.sh"]);

            let manager = RepoManager::new(EnvFixState::new());
            let (handle, _) = manager
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            // 1. 验证纯可移植权限元数据变更（readonly 位 + 跨平台可执行位）进入指纹
            let identity = WatcherIdentity::capture(&handle);
            let tracked = collect_tracked_repo_paths(&handle);
            let cancel = AtomicBool::new(false);

            let p1 = probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
                .expect("initial sync probe");
            assert!(!p1.incomplete);

            let mut perms = fs::metadata(&script_path)
                .expect("stat tool.sh")
                .permissions();
            perms.set_readonly(true);
            fs::set_permissions(&script_path, perms).expect("set readonly");

            let p2 = probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
                .expect("probe after readonly change");
            assert_eq!(p1.detect_change(&p2), Some(WatchEventKind::Worktree));

            let mut restore_perms = fs::metadata(&script_path)
                .expect("stat tool.sh")
                .permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            restore_perms.set_readonly(false);
            fs::set_permissions(&script_path, restore_perms).expect("clear readonly");

            if platform::current_platform() != platform::PlatformTarget::Windows {
                let p_before_exec =
                    probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
                        .expect("probe before chmod +x");
                platform::set_executable_permissions(&script_path)
                    .expect("set executable permission");
                let p_after_exec =
                    probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
                        .expect("probe after chmod +x");
                assert_eq!(
                    p_before_exec.detect_change(&p_after_exec),
                    Some(WatchEventKind::Worktree)
                );
            }

            // 2. 验证触发深度/追踪哈希预算上限时显式置位 `incomplete = true` 并经有界权威重扫感知深层变更
            let deep_dir = handle.worktree_root().join("deep/l1/l2/l3");
            fs::create_dir_all(&deep_dir).expect("create deep dir before start");
            let tight_limits = ProbeLimits {
                max_worktree_walk_depth: 1,
                max_worktree_walk_entries: 100,
                max_tracked_content_hash_files: 1,
                ..ProbeLimits::default()
            };
            let fast_cfg = WatchConfig {
                poll_interval: Duration::from_millis(20),
                debounce_window: Duration::from_millis(15),
                max_debounce_wait: Duration::from_millis(60),
                storm_coalesce_threshold: 8,
            };
            let watcher =
                RepoWatcher::start_with_limits(Arc::clone(&handle), fast_cfg, tight_limits)
                    .expect("start watcher with tight limits");
            let _ = watcher.flush().await.expect("settle startup");
            assert!(
                watcher.is_last_probe_incomplete(),
                "probe exceeding tight limits must mark incomplete = true"
            );

            fs::write(
                deep_dir.join("truncated_target.txt"),
                "beyond depth limit\n",
            )
            .expect("write deep file beyond walk depth");

            let deadline = TokioInstant::now() + Duration::from_secs(5);
            loop {
                if handle
                    .latest_snapshot()
                    .files
                    .iter()
                    .any(|entry| entry.repo_path == "deep/l1/l2/l3/truncated_target.txt")
                {
                    break;
                }
                assert!(
                    TokioInstant::now() < deadline,
                    "bounded authoritative rescan must surface changes beyond truncated walk limits"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }

            watcher.stop_and_wait().await;
        });
    }

    #[test]
    fn concurrent_watch_repo_returns_same_live_instance_and_stop_and_wait_guards_stopped_watcher() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("concurrent-register-stop");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let repo_mgr = RepoManager::new(EnvFixState::new());
            let (handle, _) = repo_mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo");

            let config = WatchConfig {
                poll_interval: Duration::from_millis(25),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };

            // P2-05：并发注册同一 repo_id 必须原子收敛到同一个存活实例，绝不返回已被替换停止的旧实例
            let watch_mgr = WatcherManager::new_shared();
            let mut joins = Vec::with_capacity(8);
            for _ in 0..8 {
                let mgr = Arc::clone(&watch_mgr);
                let h = Arc::clone(&handle);
                let cfg = config.clone();
                joins.push(tokio::spawn(async move { mgr.watch_repo(h, cfg) }));
            }

            let mut instances = Vec::with_capacity(8);
            for join in joins {
                let w = join
                    .await
                    .expect("join watch_repo task")
                    .expect("watch_repo ok");
                instances.push(w);
            }
            let first = &instances[0];
            assert!(first.is_running());
            for inst in &instances[1..] {
                assert!(Arc::ptr_eq(first, inst));
                assert!(inst.is_running());
            }

            // P2-06：先调用非阻塞 stop()，再调用 stop_and_wait() 仍能真正等待后台任务退出
            first.stop();
            assert!(!first.is_running());
            first.stop_and_wait().await;

            // 已停止实例必须拒绝焦点校验、手动刷新、flush 与事件注入，且不再推进指标
            let frozen_metrics = first.metrics();
            assert!(first.on_window_focus().await.is_err());
            assert!(first.trigger_manual_refresh().await.is_err());
            assert!(first.flush().await.is_err());
            first.notify_raw_paths(vec![handle.worktree_root().join("README.md")]);
            assert_eq!(first.metrics(), frozen_metrics);

            // 注册表中已停止的旧实例在再次 watch_repo 时自动重建，并通过 unwatch_repo_and_wait 彻底回收
            let replacement = watch_mgr
                .watch_repo(Arc::clone(&handle), config)
                .expect("re-register stopped watcher");
            assert!(!Arc::ptr_eq(first, &replacement));
            assert!(replacement.is_running());

            assert!(watch_mgr.unwatch_repo_and_wait(handle.repo_id()).await);
            assert!(!replacement.is_running());
            assert!(!watch_mgr.unwatch_repo_and_wait(handle.repo_id()).await);
            assert!(watch_mgr.watched_repo_ids().is_empty());
        });
    }

    /// P1-05：关仓一次性摘除对应会话代次的 watcher 实例，即使关仓后立即重开同仓，
    /// 旧关闭流程等待旧实例退出或迟到按旧代次摘除绝不会错杀新代次 watcher。
    #[test]
    fn p1_05_session_generation_unwatch_prevents_stopping_reopened_watcher() {
        let rt = build_multi_thread_rt();
        rt.block_on(async {
            let tmp = TestTempDir::new("p1-05-generation-unwatch");
            let data_dir = tmp.path().join("app-data");
            let repo_dir = tmp.path().join("repo");
            init_test_repo(&repo_dir);

            let watch_mgr = WatcherManager::new_shared();
            let repo_mgr = RepoManager::with_env_data_dir_and_watcher_shared(
                EnvFixState::new(),
                &data_dir,
                Arc::clone(&watch_mgr),
            );

            let config = WatchConfig {
                poll_interval: Duration::from_secs(30),
                debounce_window: Duration::from_millis(20),
                max_debounce_wait: Duration::from_millis(80),
                storm_coalesce_threshold: 8,
            };

            // 1. 首次打开并启动第 1 代 watcher
            let (handle_v1, _) = repo_mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo v1");
            let repo_id = handle_v1.repo_id().to_string();
            let gen1 = handle_v1.session_generation();
            let watcher_v1 = watch_mgr
                .watch_repo(Arc::clone(&handle_v1), config.clone())
                .expect("start watcher v1");
            assert_eq!(watcher_v1.session_generation(), gen1);
            assert!(watcher_v1.is_running());

            // 2. 一次性原子关仓摘除旧会话与 watcher_v1（暂不等待其退出，模拟关闭与重开交错竞态）
            let closed_v1 = repo_mgr
                .close_repo_session(&repo_id)
                .expect("close repo v1 session must return ClosedRepoSession");
            assert_eq!(closed_v1.repo_id, repo_id);
            assert_eq!(closed_v1.session_generation, gen1);
            assert!(handle_v1.is_closed());
            assert!(closed_v1
                .watcher
                .as_ref()
                .is_some_and(|w| Arc::ptr_eq(w, &watcher_v1)));
            assert!(watch_mgr.get_watcher(&repo_id).is_none());

            // 对已关闭的旧会话句柄再次注册 watcher 必须被明确拒绝
            let stale_watch_err = watch_mgr
                .watch_repo(Arc::clone(&handle_v1), config.clone())
                .expect_err("watch_repo on closed handle must return StaleState");
            assert_eq!(stale_watch_err.code, AppErrorCode::StaleState);

            // 3. 在旧关闭任务尚未 await 完成前，立即重开同一仓库并注册第 2 代 watcher
            let (handle_v2, _) = repo_mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("reopen repo v2");
            let gen2 = handle_v2.session_generation();
            assert!(
                gen2 > gen1,
                "reopened session generation ({gen2}) must strictly exceed closed generation ({gen1})"
            );
            assert!(!handle_v2.is_closed());
            let watcher_v2 = watch_mgr
                .watch_repo(Arc::clone(&handle_v2), config)
                .expect("start watcher v2");
            assert_eq!(watcher_v2.session_generation(), gen2);
            assert!(watcher_v2.is_running());

            // 4. 旧关闭流程锁外等待被摘除的 watcher_v1 退出，并模拟迟到的旧代次 unwatch_session_and_wait
            closed_v1.wait_for_watcher_stop().await;
            assert!(!watcher_v1.is_running());
            assert!(
                !watch_mgr.unwatch_session_and_wait(&repo_id, gen1).await,
                "stale generation unwatch must never touch reopened watcher"
            );

            // 新代次 watcher_v2 与 handle_v2 必须依然存活且仍注册在表内
            assert!(!handle_v2.is_closed());
            assert!(watcher_v2.is_running());
            let active_in_table = watch_mgr
                .get_watcher(&repo_id)
                .expect("reopened watcher v2 must remain registered");
            assert!(Arc::ptr_eq(&active_in_table, &watcher_v2));

            // 5. 正常关闭第 2 代会话并等待 watcher_v2 彻底停机
            let closed_v2 = repo_mgr
                .close_repo_session(&repo_id)
                .expect("close repo v2 session");
            assert_eq!(closed_v2.session_generation, gen2);
            assert!(handle_v2.is_closed());
            closed_v2.wait_for_watcher_stop().await;
            assert!(!watcher_v2.is_running());
            assert!(watch_mgr.watched_repo_ids().is_empty());
        });
    }
}
