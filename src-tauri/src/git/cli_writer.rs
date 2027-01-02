//! Git CLI 串行写引擎：路径安全校验、暂存/撤暂存、提交（含 Amend 与 Hook 实时输出脱敏）、仓库初始化、克隆流式进度与取消清理、头部建分支与状态机退出操作

use crate::env_fix::ProcessRunner;
#[cfg(test)]
use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState};
#[cfg(test)]
use crate::git::reader;
use crate::git::state::OperationExitAction;
#[cfg(test)]
use crate::ipc::{
    validate_clone_stream_frame, AppErrorCode, BranchCreateRequest, BranchDeleteRequest,
    BranchRenameRequest, CheckoutRefRequest, CloneCancelRequest, CloneCleanupStatus, ClonePhase,
    CloneProgressStreamAccumulator, CloneRepoRequest, CloneStreamFrame, CloneTerminalKind,
    CommitRequest, FetchRequest, FileChangeStatus, GpgSignFieldPatch, GpgSignSetting, HeadKind,
    IdentityValueOrigin, InitRepoRequest, ListRefsRequest, MergeBranchRequest, PullRequest,
    PullStrategy, PushRequest, RebaseBranchRequest, RefSelectionIntent, RepoIdentityField,
    RepoIdentityPatchOp, RepoIdentityRequest, RepoIdentityUpdateRequest, RepoOperationKind,
    StagePathsRequest, StringFieldPatch, SyncAuthMode, SyncStreamFrame, UnstagePathsRequest,
};
use crate::ipc::{AppError, RepoIdentityGitConfigKey, RepoSnapshot};
#[cfg(test)]
use crate::platform;
#[cfg(test)]
use crate::platform::{AuthMode, ExclusiveTempDir, PathResolutionMode, PlatformTarget};
use crate::repo_manager::WriteContext;
#[cfg(test)]
use crate::repo_manager::{RepoManager, WriteOpRequest};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::ffi::{OsStr, OsString};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex as StdMutex;
#[cfg(test)]
use std::sync::OnceLock;
use std::time::Duration;

/// 常规本地 Git 写命令超时上限（30 秒）
const WRITE_GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// `git commit`（可能运行本地 pre-commit / commit-msg Hook）超时上限（120 秒）
const COMMIT_GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// 引用名格式校验与只读辅助查询超时上限（10 秒）
const AUX_GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// `git clone` 远端传输超时上限（30 分钟，防止失控任务永久占用目标路径锁）
const CLONE_GIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 进程树优雅退出宽限期与强杀确认超时（与 `env_fix` 保持一致）
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);
const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Hook 实时输出轮询间隔、有界队列容量与超时强停回收窗口
const HOOK_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(10);
const HOOK_LINE_QUEUE_CAPACITY: usize = 1_024;
const FORWARD_ABORT_RECLAIM_TIMEOUT: Duration = Duration::from_millis(100);

/// 克隆子进程 stderr/stdout 有界诊断尾部容量上限（64 KiB，彻底消除长克隆无限内存增长）
const MAX_CLONE_DIAGNOSTIC_TAIL_BYTES: usize = 64 * 1024;

/// 克隆进度解析未断行单行分片安全上限（16 KiB，防止无 `\r`/`\n` 超长输出撑爆内存）
const MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES: usize = 16 * 1024;

/// 克隆独占暂存目录归属标记文件名（仅存在于暂存包装目录顶层，绝不进入目标仓库工作区）
const CLONE_OWNER_MARKER_FILE: &str = ".turret-clone-owner";

/// 克隆终态记录与提前取消记录有界记忆表容量上限及提前取消存活期
const MAX_BOUNDED_CLONE_TERMINAL_RECORDS: usize = 512;
const MAX_BOUNDED_EARLY_CLONE_CANCELS: usize = 512;
const EARLY_CLONE_CANCEL_TTL: Duration = Duration::from_secs(60);

/// 远端同步（Fetch / Pull / Push）传输超时上限、有界诊断尾部与取消注册表容量上限
const SYNC_GIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_SYNC_DIAGNOSTIC_TAIL_BYTES: usize = 64 * 1024;
const MAX_SYNC_UNBROKEN_LINE_BYTES: usize = 16 * 1024;
const MAX_BOUNDED_SYNC_TERMINAL_RECORDS: usize = 512;
const MAX_BOUNDED_EARLY_SYNC_CANCELS: usize = 512;
const EARLY_SYNC_CANCEL_TTL: Duration = Duration::from_secs(60);

/// `git commit --no-verify` 跳过范围的如实说明
const NO_VERIFY_SKIPPED_NOTE: &str = "git commit --no-verify skips only pre-commit and commit-msg hooks; prepare-commit-msg, commit signing, author identity checks, and repository locks remain enforced.";

/// Hook 实时输出行回调句柄（线程安全，按脱敏后的逐行文本实时转发）
pub type HookOutputSink = Arc<dyn Fn(&str) + Send + Sync>;

/// 提交成功后的结构化返回结果（含最新快照、新提交 OID、Hook 输出与 `--no-verify` 跳过范围说明）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitOutcome {
    pub snapshot: RepoSnapshot,
    pub commit_oid: String,
    pub hook_stdout: String,
    pub hook_stderr: String,
    pub skipped_hooks: Vec<String>,
    pub skipped_hooks_note: Option<String>,
}

/// 基于当前 HEAD 创建新分支的请求（不切走 HEAD）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBranchAtHeadRequest {
    pub branch_name: String,
    pub operation_id: String,
    pub expected_state_version: Option<u64>,
    pub expected_index_version: Option<u64>,
}

impl CreateBranchAtHeadRequest {
    /// 构造不附带版本预期的基于 HEAD 建分支请求
    pub fn new(branch_name: impl Into<String>, operation_id: impl Into<String>) -> Self {
        Self {
            branch_name: branch_name.into(),
            operation_id: operation_id.into(),
            expected_state_version: None,
            expected_index_version: None,
        }
    }

    /// 绑定写前乐观并发预期版本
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

/// 基于当前 HEAD 创建新分支成功后的返回结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBranchOutcome {
    pub branch_name: String,
    pub target_oid: String,
    pub snapshot: RepoSnapshot,
}

/// 进行中仓库操作（Merge / Rebase / CherryPick / Revert）的推进或退出请求
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationExitRequest {
    pub action: OperationExitAction,
    pub operation_id: String,
    pub expected_state_version: Option<u64>,
    pub expected_index_version: Option<u64>,
}

impl OperationExitRequest {
    /// 构造不附带版本预期的仓库操作推进/退出请求
    pub fn new(action: OperationExitAction, operation_id: impl Into<String>) -> Self {
        Self {
            action,
            operation_id: operation_id.into(),
            expected_state_version: None,
            expected_index_version: None,
        }
    }

    /// 绑定写前乐观并发预期版本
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

mod write_support;
pub(crate) use write_support::{
    build_readonly_aux_git_command_for_paths, build_write_git_command_with_auth_and_envs,
    check_cancelled, ensure_no_external_index_lock, path_for_git_env,
};
#[cfg(test)]
pub(crate) use sync_command::build_sync_git_command as build_sync_git_command_for_test;
#[cfg(test)]
pub(crate) use write_support::build_write_git_command_with_auth_and_envs as build_write_git_command_with_auth_and_envs_for_test;
#[cfg(test)]
use write_support::{
    build_readonly_aux_git_command, build_write_git_command, build_write_git_command_with_auth,
};
mod stage;
pub use stage::{stage_paths, unstage_paths};
mod stage_classify;
mod stage_state;
#[cfg(test)]
use stage_classify::expand_unstage_paths_with_rename_pairs;
mod stage_paths_guard;
#[cfg(test)]
use stage_paths_guard::{validate_single_write_path, validate_write_repo_paths_sync};
mod commit;
pub use commit::commit;
#[cfg(test)]
pub(crate) use commit::commit_internal;
mod commit_oid;
#[cfg(test)]
use commit_oid::{
    assemble_sanitized_hook_failure_detail, parse_trace2_hook_failure_evidence,
    sanitize_hook_diagnostic, HookFailureEvidence,
};
mod write_errors;
#[cfg(test)]
use write_errors::classify_commit_error;
mod process_io;
mod process_stdin;
pub(crate) use process_stdin::run_command_with_stdin_file;
#[cfg(test)]
pub(crate) use process_stdin::run_command_with_stdin_file_with_pre_spawn;
mod process_line_sink;
#[cfg(test)]
use process_line_sink::run_command_with_line_sink_with_drain_timeout;
mod operations;
pub use operations::{create_branch_at_head, execute_operation_exit};
mod branch_validate;
pub(crate) use branch_validate::{
    validate_branch_create_request, validate_branch_delete_request, validate_branch_rename_request,
    validate_merge_branch_request, validate_rebase_branch_request,
};
mod ignored_worktree;
pub(crate) use ignored_worktree::collect_active_git_operation_markers;
#[cfg(test)]
use ignored_worktree::IgnoredWorktreePaths;
mod branch_ref_check;
pub(crate) use branch_ref_check::{
    is_show_ref_verify_confirmed_absent, parse_show_ref_verify_output,
    worktree_git_dir_occupies_branch,
};
mod branch_remote_config;
mod branch_remote_refspec;
mod branch_remote_rollback;
mod branch_remote_track;
mod ignored_tree_check;
#[cfg(test)]
use branch_ref_check::{
    parse_worktree_porcelain_branch_owner, trace2_post_checkout_hook_failure,
};
#[cfg(test)]
use branch_remote_refspec::resolve_forward_tracking_ref;
pub(crate) use branch_remote_refspec::{
    parse_remote_fetch_refspecs_from_config_null,
    resolve_unique_tracking_target_from_fetch_refspecs,
};
#[cfg(test)]
use branch_remote_track::{
    classify_final_tracking_failure, classify_tracked_create_cancellation,
    evaluate_post_write_tracking_verification, parse_git_config_get_all_null_output,
    resolve_unique_fetch_mapping, FinalProbeState,
};
mod branch_errors;
#[cfg(test)]
use branch_errors::assemble_branch_response_in_write_lock;
mod branch_create_rename;
pub use branch_create_rename::{branch_create, branch_rename};
#[cfg(test)]
use branch_create_rename::{
    branch_create_internal, branch_create_with_hooks, BranchCreatePreWriteHook,
    BranchCreateTestHooks,
};
mod branch_delete;
pub use branch_delete::branch_delete;
#[cfg(test)]
use branch_delete::branch_delete_internal;
mod branch_integration;
pub use branch_integration::{checkout_ref, merge_branch, rebase_branch};
#[cfg(test)]
pub(crate) use branch_integration::checkout_ref_with_before_spawn_hook;
mod sync_registry;
pub use sync_registry::SyncCancelSignalOutcome;
#[cfg(test)]
use sync_registry::{SyncSessionRegistrationGuard, SyncTerminalOutcome};
mod sync_cancel;
pub use sync_cancel::{
    active_sync_operation_count, active_sync_operation_count_for_repo, cancel_sync,
    clear_early_sync_cancel, clear_early_sync_cancel_for_session, is_sync_operation_active,
    signal_cancel_sync, signal_cancel_sync_atomic, signal_cancel_sync_atomic_for_session,
    signal_cancel_syncs_for_repo, signal_cancel_syncs_for_repo_session,
};
mod sync_progress;
#[cfg(test)]
use sync_progress::SyncFrameEmitter;
mod sync_command;
#[cfg(test)]
use sync_command::{SyncGitExecOutcome, SyncProcessCleanupOutcome};
mod sync_exec;
pub use sync_exec::unconfirmed_sync_process_tree_count;
#[cfg(test)]
pub(crate) use sync_exec::SyncExecTerminationFault;
mod sync_error;
#[cfg(test)]
use sync_error::{
    classify_sync_error, parse_push_porcelain_non_fast_forward, trace2_pre_push_hook_failed,
};
mod sync_remote;
#[cfg(test)]
use sync_remote::{read_git_config_value_for_sync, select_push_remote, PushRemoteResolutionInputs};
mod sync_ref_guard;
#[cfg(test)]
use sync_ref_guard::{
    build_safe_pull_git_args, build_safe_push_git_args, build_safe_push_refspec,
    parse_single_for_merge_fetch_head_oid,
};
mod sync_response;
#[cfg(test)]
use sync_response::{assemble_sync_response_in_write_lock, finalize_sync_error};
mod sync_fetch;
pub use sync_fetch::{fetch_remote, fetch_remote_with_env};
mod sync_pull;
pub use sync_pull::{pull_remote, pull_remote_with_env};
#[cfg(test)]
use sync_pull::{pull_remote_with_env_and_hook, pull_remote_with_env_and_hooks};
mod sync_push;
pub use sync_push::{push_remote, push_remote_with_env};
mod clone_registry;
#[cfg(test)]
use clone_registry::{
    build_target_mutex_key, lock_std_mutex, normalize_canonical_path_string, CloneRegistryState,
    CloneSessionRegistrationGuard, CloneTerminalOutcome, TargetPathMutexGuard,
};
mod init_target;
#[cfg(test)]
use init_target::resolve_and_validate_repo_target_path;
mod init;
pub use init::init_repo;
#[cfg(test)]
use init::{init_repo_internal, InitInternalOptions};
mod clone_frames;
#[cfg(test)]
use clone_frames::CloneFrameEmitter;
mod clone_staging;
pub use clone_staging::CloneTestHooks;
#[cfg(test)]
use clone_staging::{
    create_owned_clone_staging_dir_sync, CloneInternalOptions, CloneStagingContext,
};
mod clone_crypto;
#[cfg(test)]
use clone_crypto::{compute_git_blob_oid_from_bytes, Sha1Hasher, Sha256Hasher};
mod clone_manifest;
#[cfg(test)]
use clone_manifest::{resolve_fresh_git_template_sha256_map_async, CloneCleanupBaseline};
mod clone_config_audit;
mod clone_inventory;
#[cfg(test)]
use clone_config_audit::audit_clone_dotgit_config_async;
mod clone_git_audit;
mod clone_git_files;
mod clone_interrupted;
#[cfg(test)]
use clone_interrupted::parse_clone_tracked_index_blobs_z;
mod clone_cleanup_inspect;
mod clone_cleanup_manifest;
#[cfg(test)]
use clone_cleanup_inspect::{inspect_staging_dir_before_cleanup_sync, StagingPreCleanupAudit};
mod clone_cleanup_tree;
#[cfg(test)]
use clone_cleanup_tree::{
    audit_worktree_matches_tracked_index_sync, safe_remove_audited_staging_tree_sync,
};
mod clone_cleanup;
#[cfg(test)]
use clone_cleanup::{
    cleanup_clone_staging_dir_async, cleanup_clone_staging_dir_with_detailed_hooks_async,
    cleanup_clone_staging_dir_with_hooks_async, CloneCleanupTestHooks,
};
mod clone_command;
#[cfg(test)]
use clone_command::{
    build_clone_git_command, classify_clone_error, classify_clone_error_for_mode,
    CloneGitCommandParams, CloneStderrIncrementalConsumer,
};
mod clone_process;
#[cfg(test)]
use clone_process::{run_clone_git_command, CloneProcessTreeExitState};
mod clone_entry;
pub use clone_entry::{
    cancel_clone, clone_repo, clone_repo_with_test_hooks, wait_for_clone_cancelling,
};
mod clone_finalization;
mod clone_repo;
#[cfg(test)]
use clone_repo::clone_repo_internal;
mod identity_core;
use identity_core::IdentityGitTarget;
#[cfg(test)]
use identity_core::{
    current_identity_write_epoch, get_shared_identity_write_mutex, IdentityAfterFieldHook,
    IdentityAfterReadNameHook, IdentitySha256, IdentityWriteTestHooks,
};
mod identity_config_guard;
use identity_config_guard::VerifiedLocalConfigTarget;
mod identity_config_safety;
mod identity_pinned;
use identity_pinned::PinnedLocalConfigSession;
mod identity_pinned_cmd;
#[cfg(test)]
use identity_pinned_cmd::{
    build_pinned_identity_write_git_command, build_strict_pinned_identity_write_git_command,
};
mod identity_safety;
#[cfg(test)]
use identity_safety::compute_identity_config_version_async;
mod identity_read;
#[cfg(test)]
use identity_read::{
    map_git_config_scope_to_origin, parse_git_config_null_values,
    parse_last_scope_from_show_scope_null, read_repo_identity_snapshot_core,
};
mod identity_guard_support;
#[cfg(test)]
use identity_guard_support::IdentityFieldWriteFact;
use identity_guard_support::{
    capture_local_config_raw_entries_async, verify_config_mutation_owned_by_this_write,
};
mod identity_execute;
mod identity_rollback;
#[cfg(test)]
use identity_execute::execute_direct_local_identity_config_key;
mod identity_api;
mod identity_write;
#[cfg(test)]
use identity_api::set_repo_identity_internal;
pub use identity_api::{get_repo_identity, set_repo_identity};
mod identity_readback;
mod identity_update;
#[cfg(test)]
use identity_update::set_repo_identity_with_test_hooks;

mod discard;
mod discard_guard;
mod discard_index;
mod discard_prepare;
mod identity_guard;
#[cfg(test)]
pub(crate) use discard::{discard_files_with_hooks, DiscardTestHooks};
#[cfg(test)]
use discard::resolve_default_trash_target;
pub use discard::{
    discard_files, discard_files_for_session_with_trash_target, discard_files_with_trash_target,
    probe_discard_expected_target_sync,
};
pub use discard_prepare::{prepare_discard_files, prepare_discard_files_for_session};
mod gitignore;
#[cfg(test)]
use gitignore::{
    append_gitignore_with_before_replace_hook, append_gitignore_with_hooks, GitignoreTestHooks,
};
pub use gitignore::{
    append_gitignore, append_gitignore_for_session, append_rule_to_gitignore_bytes,
    build_gitignore_rule,
};
mod hunk;
mod hunk_discard;
#[cfg(test)]
use hunk::{apply_hunk_with_before_spawn_hook, apply_hunk_with_publish_io_injector};
pub use hunk::{apply_hunk, apply_hunk_for_session};
mod wave3a_worktree_guard;
mod wave3a_gitlink_guard;
mod wave3a_merge_sim;
mod wave3a_support;
mod stash_reflog;
pub(crate) use stash_reflog::acquire_common_dir_stash_mutex_cancellable;
mod stash_save_evidence;
mod stash_save;
mod stash_apply_sim;
mod stash_sparse_guard;
mod stash_apply_guard;
mod stash_apply;
mod stash;
pub use stash::{
    stash_apply, stash_apply_for_session, stash_drop, stash_drop_for_session, stash_pop,
    stash_pop_for_session, stash_save, stash_save_for_session,
};
#[cfg(test)]
use stash::{
    stash_apply_with_hooks, stash_drop_with_before_lock_hook,
    stash_pop_with_before_drop_lock_hook, stash_pop_with_hooks, stash_save_with_after_push_hook,
    stash_save_with_hooks, StashApplyPopTestHooks, StashSaveTestHooks,
};
mod history_revert_continue_guard;
mod history_revert_guard;
mod history_revert;
mod history_reset_filter_check;
mod history_reset_guard;
mod history_reset;
mod history_ops;
pub use history_ops::{
    reset_commit, reset_commit_for_session, revert_abort, revert_abort_for_session, revert_commit,
    revert_commit_for_session, revert_continue, revert_continue_for_session,
};
#[cfg(test)]
use history_ops::{
    reset_commit_with_before_spawn_hook, revert_abort_with_hooks,
    revert_commit_with_before_spawn_hook, revert_commit_with_hooks, revert_continue_with_hooks,
    RevertTestHooks,
};
mod sync_force_push_target;
#[cfg(test)]
pub(crate) use sync_force_push_target::{
    build_force_push_config_overrides_with_strategy, find_conflicting_url_rewrite_rule,
    is_lockable_explicit_push_target, parse_unique_lossless_push_url,
    select_push_url_lock_strategy, PushUrlLockStrategy, UrlRewriteRule,
};
mod sync_force_push_tracking;
#[cfg(test)]
pub(crate) use sync_force_push_tracking::map_fetch_refspec_to_local_tracking_ref;
mod sync_force_push_guard;
pub(crate) use sync_force_push_guard::parse_git_version_major_minor;
#[cfg(test)]
pub(crate) use sync_force_push_guard::{
    evaluate_force_push_porcelain, ForcePushPorcelainVerdict,
};
mod sync_force_push;
#[cfg(test)]
pub(crate) use sync_force_push::{
    build_safe_force_push_with_lease_git_args, force_push_with_lease_with_hooks,
    parse_force_push_lease_porcelain_rejected, ForcePushTestHooks,
};
pub use sync_force_push::{
    force_push_with_lease, force_push_with_lease_for_session_with_env,
    force_push_with_lease_with_env,
};
mod remotes;
#[cfg(test)]
pub(crate) use remotes::{
    remote_add_for_session_with_hooks, remote_set_url_for_session_with_hooks, RemoteWriteTestHooks,
};
pub use remotes::{
    remote_add, remote_add_for_session, remote_delete, remote_delete_for_session, remote_rename,
    remote_rename_for_session, remote_set_url, remote_set_url_for_session,
};
mod remotes_guard;
#[cfg(test)]
pub(crate) use branch_remote_refspec::normalize_fetch_refspec_dst;
mod remotes_prune;
#[cfg(test)]
pub(crate) use remotes_prune::{remote_prune_for_session_with_hooks, RemotePruneTestHooks};
pub use remotes_prune::{remote_prune, remote_prune_for_session_with_env, remote_prune_with_env};
mod tags_local;
#[cfg(test)]
pub(crate) use tags_local::{
    tag_create_for_session_with_hooks, tag_delete_local_for_session_with_hooks,
    TagLocalWriteTestHooks,
};
pub use tags_local::{
    tag_create, tag_create_for_session, tag_delete_local, tag_delete_local_for_session,
};
mod tags_porcelain;
#[cfg(test)]
pub(crate) use tags_porcelain::{
    evaluate_tag_delete_remote_porcelain, parse_tag_push_porcelain, reconcile_tag_push_porcelain,
    TagDeleteRemotePorcelainVerdict, TagPorcelainStreamParser,
};
mod tags_remote_guard;
#[cfg(test)]
pub(crate) use tags_remote_guard::{
    estimate_command_arg_utf16_len, estimate_git_command_base_utf16_len,
    map_fetch_refspec_to_local_tracking_ref_for_tag, partition_strings_by_command_line_budget,
    SAFE_GIT_COMMAND_LINE_BUDGET_UTF16, WINDOWS_CREATE_PROCESS_MAX_CHARS,
};
mod tags_remote_prepare;
pub(crate) use tags_remote_prepare::git_version_supports_reliable_no_lazy_fetch;
#[cfg(test)]
pub(crate) use tags_remote_prepare::{
    prepare_tag_delete_remote_for_session_with_hooks, PrepareTagDeleteRemoteTestHooks,
};
pub use tags_remote_prepare::{
    prepare_tag_delete_remote, prepare_tag_delete_remote_for_session_with_env,
};
mod tags_remote;
#[cfg(test)]
pub(crate) use tags_remote::{
    build_safe_tag_push_git_args, tag_delete_remote_for_session_with_hooks,
    tag_push_for_session_with_hooks, TagRemoteSyncTestHooks,
};
pub use tags_remote::{
    tag_delete_remote, tag_delete_remote_for_session_with_env, tag_delete_remote_with_env,
    tag_push, tag_push_for_session_with_env, tag_push_with_env,
};

#[cfg(test)]
pub(crate) use history_reset::{reset_commit_with_hooks, ResetTestHooks};
#[cfg(test)]
pub(crate) use stash_apply::stash_drop_with_hooks;
#[cfg(test)]
pub(crate) use stash_reflog::{
    detect_files_ref_backend_compat_sync, parse_show_ref_format_output, StashDropTestHooks,
};

#[cfg(test)]
mod tests;
