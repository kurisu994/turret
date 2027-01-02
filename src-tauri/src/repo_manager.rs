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

mod bookmark_store;
mod bookmark_validation;
mod coordinator;
mod core_types;
mod disk_head;
mod handle;
mod handle_read;
mod handle_recovery;
mod handle_write;
mod handle_write_core;
mod identity_verify;
mod manager_bookmarks;
mod manager_core;
mod manager_focus_hook;
mod manager_focus_open;
mod manager_open;
mod manager_window;
mod paths;
mod pending_open;
mod summary_compute;
mod summary_git;
mod window_state;

use bookmark_store::{
    load_bookmark_store_on_disk, mutate_bookmark_store_on_disk, record_recent_repo_on_disk,
    RecentRepoWriteSpec,
};
use bookmark_validation::{
    apply_reorder_ids, canonical_dedup_key, canonical_path_to_string, default_bookmark_data_dir,
    default_repo_display_name, empty_bookmark_store, normalize_sort_orders, now_unix_ms,
    sanitize_bookmark_store, validate_bookmark_data_dir, validate_non_empty_field,
    validate_non_empty_path_field, validate_optional_folder_id, would_create_folder_cycle,
};
pub(crate) use coordinator::PreparedWorktreeBaseline;
use coordinator::{
    ActiveWriteCounterGuard, ActiveWriteEpochGuard, PreparedWorktreeTargetTable,
    RepoCoordinatorEntry, RepoRuntimeState, SimpleEpochGuard, VersionListenerHub,
    NEXT_PREPARED_DISCARD_GENERATION,
};
use core_types::{
    lock_mutex, PostScanHook, BOOKMARK_STORE_FILE_NAME, BOOKMARK_STORE_SCHEMA_VERSION,
    BOOKMARK_SUMMARY_GIT_TIMEOUT, BOOKMARK_SUMMARY_MAX_CONCURRENCY, MAX_RECENT_REPOS,
    MAX_SYMBOLIC_REF_DEPTH, NEXT_BOOKMARK_TMP_SEQ,
};
pub(crate) use core_types::IsolatedTrashPolicy;
pub use core_types::{
    CanonicalRepoPaths, ReadCommitOutcome, ReadTicket, ReadonlyContext, RecoveryState,
    RepoPhysicalIdentity, RepoSessionToken, RepoSnapshotUpdatedEvent, SessionLaunchPermit,
    WriteContext, WriteOpOutcome, WriteOpRequest, REPO_SNAPSHOT_UPDATED_EVENT,
    REPO_WINDOW_LABEL_PREFIX,
};
use disk_head::{
    has_valid_git_dir_layout, is_valid_dot_git_pointer_file, probe_disk_head_fast, DiskHeadProbe,
};
pub use handle::RepoHandle;
use identity_verify::{
    build_recovery_required_error, build_rescan_failure_error, validate_expected_versions,
    verify_initial_scan_identity, verify_live_canonical_identity_async,
    verify_live_worktree_identity_sync,
};
pub use manager_core::RepoManager;
use paths::snapshot_content_equals;
pub use paths::{derive_repo_id, resolve_canonical_repo_paths};
pub(crate) use paths::sha256_hex;
pub use pending_open::PendingWindowOpen;
use summary_compute::{compute_bookmark_summary_async, compute_bookmark_summary_sync};
use summary_git::{
    build_readonly_git_summary_command, parse_ahead_behind_stdout, parse_symbolic_ref_line,
    read_last_fetch_timestamp_ms, run_supervised_async_summary_cmd, run_supervised_std_summary_cmd,
    verify_real_git_repo_identity_async, verify_real_git_repo_identity_sync,
};
pub use window_state::{
    CloneDeliveryExpectation, ClosedRepoSession, FocusOrOpenFailure, WindowFocusPreparation,
};
use window_state::{
    DetachRepoPlan, ExpectedCloneDelivery, OpenReservation, OpenReservationGuard,
    WindowBindingState,
};

#[cfg(test)]
use bookmark_validation::is_app_data_dir_writable;

#[cfg(test)]
mod tests;
