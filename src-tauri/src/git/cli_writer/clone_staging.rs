//! 克隆独占暂存目录分配、归属校验与测试 Hook 类型。

use super::clone_frames::sanitize_retained_temp_path;
use super::clone_registry::{
    ensure_no_bare_repo_or_git_metadata_in_ancestors, normalize_canonical_path_string,
    NEXT_CLONE_STAGING_SEQ,
};
use super::init_target::{inspect_target_path_entry, ResolvedRepoTarget};
use super::CLONE_OWNER_MARKER_FILE;
use crate::env_fix::EnvFixState;
use crate::ipc::{AppError, CloneCleanupStatus};
use crate::platform;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 克隆独占暂存目录归属标记文件内容（写入暂存包装目录内，交付前与清理前严格核验）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloneStagingOwnerMarker {
    pub(super) operation_id: String,
    target_leaf: String,
    canonical_parent_dir: String,
    canonical_staging_dir: String,
    owner_pid: u32,
}

#[derive(Debug, Clone)]
pub(super) struct CloneStagingContext {
    pub(super) staging_dir: PathBuf,
    canonical_staging_dir: PathBuf,
    pub(super) canonical_parent: PathBuf,
    pub(super) clone_work_dir: PathBuf,
    target_leaf: String,
    pub(super) operation_id: String,
    pub(super) marker_bytes: Vec<u8>,
    pub(super) staging_identity: platform::FileIdentity,
    pub(super) marker_identity: platform::FileIdentity,
    /// 本次克隆请求的预期远端地址（用于无清单阶段绑定 `.git/config` `remote.origin.url` 归属）
    pub(super) expected_remote_url: Option<String>,
    /// 本次克隆请求的预期分支或标签名（用于无清单阶段校验 `.git/HEAD` 归属一致性）
    pub(super) expected_branch: Option<String>,
}

impl CloneStagingContext {
    pub(super) fn display_staging_path(&self) -> String {
        normalize_canonical_path_string(&self.staging_dir)
    }

    pub(super) fn with_expected_remote_url(mut self, remote_url: String) -> Self {
        self.expected_remote_url = Some(remote_url);
        self
    }

    pub(super) fn with_expected_branch(mut self, branch: Option<String>) -> Self {
        self.expected_branch = branch;
        self
    }
}

pub(super) type ClonePathHook = Box<dyn FnOnce(&Path) + Send>;
type CloneStagingAndTargetHook = Box<dyn FnOnce(&Path, &Path) + Send>;

/// 仅供集成测试验证克隆取消与交付竞态的受控测试钩子（不改变生产 `clone_repo` 行为）
#[doc(hidden)]
#[derive(Default)]
pub struct CloneTestHooks {
    pub env_state: Option<EnvFixState>,
    pub extra_clone_args: Vec<OsString>,
    pub extra_envs: Vec<(OsString, OsString)>,
    pub after_verify_start_hook: Option<Box<dyn FnOnce() + Send>>,
    pub before_deliver_hook: Option<ClonePathHook>,
    pub before_cleanup_hook: Option<ClonePathHook>,
}

#[derive(Default)]
pub(super) struct CloneInternalOptions {
    pub(super) env_state: Option<EnvFixState>,
    pub(super) extra_clone_args: Vec<OsString>,
    pub(super) extra_envs: Vec<(OsString, OsString)>,
    pub(super) before_cleanup_hook: Option<ClonePathHook>,
    pub(super) before_deliver_hook: Option<ClonePathHook>,
    pub(super) before_deliver_staging_hook: Option<CloneStagingAndTargetHook>,
    pub(super) after_final_existence_check_before_rename_hook: Option<ClonePathHook>,
    pub(super) after_verify_start_hook: Option<Box<dyn FnOnce() + Send>>,
    pub(super) fail_marker_write_hook: Option<ClonePathHook>,
    #[cfg(test)]
    pub(super) after_staging_before_build_cmd_hook: Option<ClonePathHook>,
    pub(super) timeout_override: Option<Duration>,
}

/// 暂存目录创建期间发生故障时的结构化错误（携带 RAII 守卫的实际安全回收结果，绝不误报 `NotNeeded`）
pub(super) struct StagingAllocationError {
    pub(super) error: AppError,
    pub(super) cleanup_status: CloneCleanupStatus,
    pub(super) retained_temp_path: Option<String>,
}

/// 暂存目录创建后第一时间挂载的 RAII 回收守卫：
/// 即使后续规范化或归属标记写入/落盘失败也执行非递归安全回收；
/// 无法安全确认身份或出现外来文件时保留现场并返回 `RetainedUncertain` 与实际路径。
struct StagingDirCreationGuard {
    pub(super) staging_dir: PathBuf,
    pub(super) staging_identity: Option<platform::FileIdentity>,
    marker_path: PathBuf,
    pub(super) marker_identity: Option<platform::FileIdentity>,
    pub(super) disarmed: bool,
}

impl StagingDirCreationGuard {
    pub(super) fn new(
        staging_dir: PathBuf,
        staging_identity: Option<platform::FileIdentity>,
    ) -> Self {
        let marker_path = staging_dir.join(CLONE_OWNER_MARKER_FILE);
        Self {
            staging_dir,
            staging_identity,
            marker_path,
            marker_identity: None,
            disarmed: false,
        }
    }

    fn record_marker_identity(&mut self, identity: Option<platform::FileIdentity>) {
        self.marker_identity = identity;
    }

    pub(super) fn disarm(&mut self) {
        self.disarmed = true;
    }

    fn perform_safe_cleanup(&self) -> (CloneCleanupStatus, Option<String>) {
        let retained_display =
            sanitize_retained_temp_path(Some(normalize_canonical_path_string(&self.staging_dir)));
        let dir_meta = match fs::symlink_metadata(&self.staging_dir) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return (CloneCleanupStatus::NotNeeded, None);
            }
            Err(_) => return (CloneCleanupStatus::RetainedUncertain, retained_display),
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        }
        let Some(expected_dir_id) = self.staging_identity else {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        };
        if platform::symlink_file_identity(&self.staging_dir).ok() != Some(expected_dir_id) {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        }

        let Ok(entries) = fs::read_dir(&self.staging_dir) else {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        };
        let mut saw_marker = false;
        for entry_res in entries {
            let Ok(entry) = entry_res else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            let name = entry.file_name();
            if name != OsStr::new(CLONE_OWNER_MARKER_FILE) {
                // 暂存目录内出现任何非我们创建的归属标记条目 -> 立即保留
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }
            let Some(expected_marker_id) = self.marker_identity else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            if platform::symlink_file_identity(&path).ok() != Some(expected_marker_id) {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }
            saw_marker = true;
        }

        if saw_marker && fs::remove_file(&self.marker_path).is_err() {
            return (CloneCleanupStatus::CleanupFailed, retained_display);
        }
        // 严格采用非递归 fs::remove_dir，防止审计至删除期间外插条目被误删
        match fs::remove_dir(&self.staging_dir) {
            Ok(()) => (CloneCleanupStatus::Cleaned, None),
            Err(err) if err.kind() == ErrorKind::NotFound => (CloneCleanupStatus::NotNeeded, None),
            Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => {
                (CloneCleanupStatus::RetainedUncertain, retained_display)
            }
            Err(_) => (CloneCleanupStatus::CleanupFailed, retained_display),
        }
    }

    fn cleanup_now(mut self) -> (CloneCleanupStatus, Option<String>) {
        self.disarmed = true;
        self.perform_safe_cleanup()
    }
}

impl Drop for StagingDirCreationGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.disarmed = true;
            let _ = self.perform_safe_cleanup();
        }
    }
}

/// 递归校验目录树内不含任何符号链接（全程仅使用 `symlink_metadata`，绝不跟随符号链接）
pub(super) fn tree_contains_no_symlinks(dir: &Path) -> Result<bool, String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("Failed reading directory '{}': {err}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| {
            format!(
                "Failed reading directory entry in '{}': {err}",
                dir.display()
            )
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("Failed stat '{}': {err}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Ok(false);
        }
        if meta.is_dir() && !tree_contains_no_symlinks(&path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 在目标同父目录下原子独占创建暂存包装目录并写入归属标记文件（创建成功第一时间挂载 RAII 回收守卫）
pub(super) fn create_owned_clone_staging_dir_sync(
    resolved: &ResolvedRepoTarget,
    operation_id: &str,
    fail_marker_write_hook: Option<ClonePathHook>,
) -> Result<CloneStagingContext, Box<StagingAllocationError>> {
    let no_dir_err = |error: AppError| {
        Box::new(StagingAllocationError {
            error,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        })
    };

    ensure_no_bare_repo_or_git_metadata_in_ancestors(&resolved.canonical_existing_ancestor)
        .map_err(no_dir_err)?;

    if !resolved.parent_exists {
        fs::create_dir_all(&resolved.canonical_parent)
            .map_err(|err| {
                AppError::io_error(format!(
                    "Failed creating clone parent directory '{}': {err}",
                    resolved.canonical_parent.display()
                ))
            })
            .map_err(no_dir_err)?;
    }

    let actual_parent = fs::canonicalize(&resolved.canonical_parent)
        .map_err(|err| {
            AppError::io_error(format!(
                "Failed canonicalizing clone parent directory '{}': {err}",
                resolved.canonical_parent.display()
            ))
        })
        .map_err(no_dir_err)?;
    if normalize_canonical_path_string(&actual_parent)
        != normalize_canonical_path_string(&resolved.canonical_parent)
    {
        return Err(no_dir_err(AppError::repo_conflict(
            "Clone parent directory changed unexpectedly before staging allocation",
            Some(operation_id.to_string()),
            None,
            None,
        )));
    }
    ensure_no_bare_repo_or_git_metadata_in_ancestors(&actual_parent).map_err(no_dir_err)?;

    inspect_target_path_entry(&resolved.target_path, false).map_err(no_dir_err)?;

    let pid = std::process::id();
    let staging_dir = loop {
        let seq = NEXT_CLONE_STAGING_SEQ.fetch_add(1, Ordering::SeqCst);
        let nonce = uuid::Uuid::new_v4().simple();
        let candidate = actual_parent.join(format!(".turret-clone-tmp-{pid}-{seq}-{nonce}"));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(no_dir_err(AppError::io_error(format!(
                    "Failed creating exclusive clone staging directory '{}': {err}",
                    candidate.display()
                ))));
            }
        }
    };

    // 暂存目录创建成功后第一时间采集节点身份并挂载 RAII 回收守卫
    let staging_identity_res = platform::symlink_file_identity(&staging_dir);
    let mut creation_guard = StagingDirCreationGuard::new(
        staging_dir.clone(),
        staging_identity_res.as_ref().ok().copied(),
    );

    let fail_with_guard = |guard: StagingDirCreationGuard, error: AppError| {
        let (cleanup_status, retained_temp_path) = guard.cleanup_now();
        Box::new(StagingAllocationError {
            error,
            cleanup_status,
            retained_temp_path,
        })
    };

    let staging_identity = match staging_identity_res {
        Ok(id) => id,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed querying clone staging directory identity '{}': {err}",
                    staging_dir.display()
                )),
            ));
        }
    };

    let staging_meta = match fs::symlink_metadata(&staging_dir) {
        Ok(m) => m,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed verifying clone staging directory '{}': {err}",
                    staging_dir.display()
                )),
            ));
        }
    };
    if staging_meta.file_type().is_symlink() || !staging_meta.is_dir() {
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error("Created clone staging path is not a regular directory"),
        ));
    }

    let canonical_staging_dir = match fs::canonicalize(&staging_dir) {
        Ok(p) => p,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed canonicalizing clone staging directory '{}': {err}",
                    staging_dir.display()
                )),
            ));
        }
    };
    if canonical_staging_dir.parent() != Some(actual_parent.as_path())
        || canonical_staging_dir == actual_parent
    {
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error("Clone staging directory escaped target parent directory boundary"),
        ));
    }

    let marker = CloneStagingOwnerMarker {
        operation_id: operation_id.to_string(),
        target_leaf: resolved.leaf_name.clone(),
        canonical_parent_dir: normalize_canonical_path_string(&actual_parent),
        canonical_staging_dir: normalize_canonical_path_string(&canonical_staging_dir),
        owner_pid: pid,
    };
    let marker_bytes = match serde_json::to_vec_pretty(&marker) {
        Ok(b) => b,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::serialization_error(format!(
                    "Failed serializing clone owner marker: {err}"
                )),
            ));
        }
    };

    let marker_path = staging_dir.join(CLONE_OWNER_MARKER_FILE);
    let mut marker_file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker_path)
    {
        Ok(f) => f,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed creating clone owner marker '{}': {err}",
                    marker_path.display()
                )),
            ));
        }
    };
    let marker_identity_res = platform::symlink_file_identity(&marker_path);
    creation_guard.record_marker_identity(marker_identity_res.as_ref().ok().copied());
    let marker_identity = match marker_identity_res {
        Ok(id) => id,
        Err(err) => {
            drop(marker_file);
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed querying clone owner marker identity '{}': {err}",
                    marker_path.display()
                )),
            ));
        }
    };

    if let Some(hook) = fail_marker_write_hook {
        drop(marker_file);
        hook(&staging_dir);
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error("Simulated clone owner marker write/sync failure"),
        ));
    }

    if let Err(err) = marker_file.write_all(&marker_bytes) {
        drop(marker_file);
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error(format!(
                "Failed writing clone owner marker '{}': {err}",
                marker_path.display()
            )),
        ));
    }
    if let Err(err) = marker_file.sync_all() {
        drop(marker_file);
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error(format!(
                "Failed syncing clone owner marker '{}': {err}",
                marker_path.display()
            )),
        ));
    }
    drop(marker_file);

    creation_guard.disarm();
    Ok(CloneStagingContext {
        clone_work_dir: staging_dir.join("repo"),
        staging_dir,
        canonical_staging_dir,
        canonical_parent: actual_parent,
        target_leaf: resolved.leaf_name.clone(),
        operation_id: operation_id.to_string(),
        marker_bytes,
        staging_identity,
        marker_identity,
        expected_remote_url: None,
        expected_branch: None,
    })
}

/// 严格核验暂存目录非符号链接、底层节点身份一致、规范路径一致且归属标记文件完整未被篡改
pub(super) fn verify_clone_staging_ownership_sync(ctx: &CloneStagingContext) -> bool {
    let Ok(dir_meta) = fs::symlink_metadata(&ctx.staging_dir) else {
        return false;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return false;
    }
    if platform::symlink_file_identity(&ctx.staging_dir).ok() != Some(ctx.staging_identity) {
        return false;
    }

    let Ok(actual_canonical) = fs::canonicalize(&ctx.staging_dir) else {
        return false;
    };
    if actual_canonical != ctx.canonical_staging_dir
        || actual_canonical.parent() != Some(ctx.canonical_parent.as_path())
        || actual_canonical == ctx.canonical_parent
    {
        return false;
    }

    let marker_path = ctx.staging_dir.join(CLONE_OWNER_MARKER_FILE);
    let Ok(marker_meta) = fs::symlink_metadata(&marker_path) else {
        return false;
    };
    if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
        return false;
    }
    if platform::symlink_file_identity(&marker_path).ok() != Some(ctx.marker_identity) {
        return false;
    }

    let Ok(raw_bytes) = fs::read(&marker_path) else {
        return false;
    };
    if raw_bytes != ctx.marker_bytes {
        return false;
    }

    let Ok(marker) = serde_json::from_slice::<CloneStagingOwnerMarker>(&raw_bytes) else {
        return false;
    };
    marker.operation_id == ctx.operation_id
        && marker.target_leaf == ctx.target_leaf
        && marker.canonical_parent_dir == normalize_canonical_path_string(&ctx.canonical_parent)
        && marker.canonical_staging_dir
            == normalize_canonical_path_string(&ctx.canonical_staging_dir)
        && marker.owner_pid == std::process::id()
}

// ----------------------------------------------------------------------------
// 纯 Rust 流式 SHA-1 / SHA-256 哈希与克隆半成品内容/元数据完整性核验（P0-02）
// ----------------------------------------------------------------------------
