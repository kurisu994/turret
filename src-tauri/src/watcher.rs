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

mod config;
mod events;
mod instance;
mod loop_driver;
mod manager;
mod path;
mod probe_io;
mod probe_metadata;
mod probe_state;
mod probe_worktree;
mod state;

use config::{
    compute_retry_backoff, effective_incomplete_rescan_interval, lock_mutex, ProbeLimits,
    WatchMetricsAtomic,
};
pub use config::{
    WatchConfig, WatchEventKind, WatchMetrics, WatchedPathClass, IGNORED_NOISE_DIR_NAMES,
    WATCHED_COMMON_DIR_DIRS, WATCHED_COMMON_DIR_FILES, WATCHED_GIT_DIR_DIRS, WATCHED_GIT_DIR_FILES,
};
use events::{
    enqueue_accepted_events, infer_snapshot_change_kind,
    infer_snapshot_change_kind_with_index_hint, inspect_pending_status, snapshot_content_equals,
    take_pending_batch_locked, BlockingProbeTracker, LoopExitGuard, PendingBatch, PendingStatus,
    PollDecision, ProbeSyncState, ReadyBatch,
};
pub use instance::RepoWatcher;
use loop_driver::{build_tracked_segments_set, run_watcher_loop};
pub use manager::{RepoWatcherRegistry, WatcherManager};
pub use path::classify_watched_path;
use path::{
    clean_lexical_path, is_noise_dir_name, resolve_candidate_path, strip_prefix_with_safe_alias,
    Fnv1a64,
};
use probe_io::{
    decode_safe_repo_rel_segments, hash_portable_file_meta, hash_regular_file_content,
    metadata_mtime_nanos,
};
use probe_metadata::probe_git_metadata_digest;
use probe_state::{
    ExcludedSubtrees, FileHashBudget, ProbeError, ProbeIoError, ProbeRunCtx, ProbeState,
    SafeOpenError, WatcherIdentity,
};
use probe_worktree::{
    collect_tracked_repo_paths, probe_repo_state_sync, probe_single_tracked_file,
};
use state::WatcherShared;

#[cfg(test)]
mod tests;
