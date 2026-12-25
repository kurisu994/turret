//! 克隆收尾阶段独立子步骤：目标路径前置校验、git clone 后结构与身份复核、原子无覆盖交付及登记后身份探测。

use super::clone_cleanup::{
    verify_clone_artifact_identity_sync, verify_cloned_staging_repo_sync,
    VerifiedCloneArtifactIdentity,
};
use super::clone_crypto::run_blocking_hook_propagating_panic;
use super::clone_frames::CloneFrameEmitter;
use super::clone_manifest::StagingContentManifest;
use super::clone_process::CloneGitExecOutcome;
use super::clone_registry::{CloneSessionRegistrationGuard, CloneTerminalOutcome};
use super::clone_staging::{
    verify_clone_staging_ownership_sync, ClonePathHook, CloneStagingContext,
};
use super::init_target::{resolve_and_validate_repo_target_path, ResolvedRepoTarget};
use crate::env_fix::EnvFixState;
use crate::ipc::{
    AppError, CloneCleanupStatus, ClonePhase, CloneRepoResponse, CloneTerminalKind, RepoSnapshot,
};
use crate::platform;
use crate::repo_manager::{derive_repo_id, RepoHandle, RepoManager};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 在首次异步等待前校验克隆目标路径安全边界，并保留 spawn_blocking 加入错误语义。
pub(super) async fn resolve_clone_target_path_async(
    raw_target: String,
) -> Result<Result<ResolvedRepoTarget, AppError>, AppError> {
    tokio::task::spawn_blocking(move || resolve_and_validate_repo_target_path(&raw_target, false))
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining clone_repo target path validation: {err}"
            ))
        })
}

/// 在 `git clone` 退出与验证开始钩子之间采集可信基线，并在钩子后再次复核冻结身份与清单。
pub(super) async fn verify_clone_after_git_clone(
    staging_ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    merged_extra_envs: &[(OsString, OsString)],
    emitter: &Arc<CloneFrameEmitter>,
    after_verify_start_hook: &mut Option<Box<dyn FnOnce() + Send>>,
) -> Result<
    Result<
        (VerifiedCloneArtifactIdentity, StagingContentManifest),
        (AppError, Option<Arc<StagingContentManifest>>),
    >,
    AppError,
> {
    let pre_hook_verify_ctx = (*staging_ctx).clone();
    let pre_hook_env = (*env_state).clone();
    let pre_hook_extra_envs = merged_extra_envs.to_vec();
    let pre_hook_verify_res = tokio::task::spawn_blocking(move || {
        verify_cloned_staging_repo_sync(&pre_hook_verify_ctx, &pre_hook_env, &pre_hook_extra_envs)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining clone verification task: {err}"))
    })?;

    emitter.emit_progress(
        ClonePhase::Verifying,
        None,
        None,
        None,
        Some("Verifying cloned repository structure".to_string()),
    );
    if let Some(hook) = after_verify_start_hook.take() {
        run_blocking_hook_propagating_panic(hook, "clone after_verify_start_hook").await?;
    }

    // 钩子执行后再次核验冻结身份与清单未被中途篡改；若失败则继续用钩子前可信清单（如有）执行清理
    Ok(match pre_hook_verify_res {
        Ok((identity, manifest)) => {
            let recheck_ctx = (*staging_ctx).clone();
            let recheck_ident = identity.clone();
            let recheck_env = (*env_state).clone();
            let recheck_envs = merged_extra_envs.to_vec();
            let recheck = tokio::task::spawn_blocking(move || {
                verify_clone_artifact_identity_sync(
                    &recheck_ctx.clone_work_dir,
                    &recheck_ident,
                    &recheck_env,
                    &recheck_envs,
                )
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining post-hook clone recheck: {err}"))
            })?;
            match recheck {
                Ok(()) => Ok((identity, manifest)),
                Err(err) => Err((err, Some(Arc::new(manifest)))),
            }
        }
        Err(err) => Err((err, None)),
    })
}

/// 在阻塞任务内复核交付前归属与冻结身份，原子无覆盖交付后再复核身份并规范化为规范路径。
pub(super) async fn deliver_clone_workspace_async(
    staging_ctx: &CloneStagingContext,
    target_path: &Path,
    operation_id: &str,
    verified_identity: &VerifiedCloneArtifactIdentity,
    env_state: &EnvFixState,
    merged_extra_envs: &[(OsString, OsString)],
    after_final_existence_check_before_rename_hook: &mut Option<ClonePathHook>,
) -> Result<Result<(PathBuf, PathBuf), AppError>, AppError> {
    let deliver_ctx = (*staging_ctx).clone();
    let deliver_target = target_path.to_path_buf();
    let deliver_op_id = operation_id.to_string();
    let deliver_identity = (*verified_identity).clone();
    let deliver_env = (*env_state).clone();
    let deliver_extra_envs = merged_extra_envs.to_vec();
    let after_check_hook = after_final_existence_check_before_rename_hook.take();
    run_blocking_hook_propagating_panic(
        move || -> Result<(PathBuf, PathBuf), AppError> {
            if !verify_clone_staging_ownership_sync(&deliver_ctx) {
                return Err(AppError::io_error(
                    "Clone staging directory ownership changed before delivery",
                ));
            }
            verify_clone_artifact_identity_sync(
                &deliver_ctx.clone_work_dir,
                &deliver_identity,
                &deliver_env,
                &deliver_extra_envs,
            )?;

            match fs::symlink_metadata(&deliver_target) {
                Ok(_) => {
                    return Err(AppError::repo_conflict(
                        format!(
                            "Target path '{}' appeared or became a symbolic link before delivery; refusing to overwrite",
                            deliver_target.display()
                        ),
                        Some(deliver_op_id),
                        None,
                        None,
                    ));
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed inspecting target path '{}' before delivery: {err}",
                        deliver_target.display()
                    )));
                }
            }

            if let Some(hook) = after_check_hook {
                hook(&deliver_target);
            }

            platform::rename_dir_no_replace(&deliver_ctx.clone_work_dir, &deliver_target)
                .map_err(|err| match err.kind() {
                    ErrorKind::AlreadyExists => AppError::repo_conflict(
                        format!(
                            "Target path '{}' appeared concurrently before atomic delivery; refusing to overwrite",
                            deliver_target.display()
                        ),
                        Some(deliver_op_id.clone()),
                        None,
                        None,
                    ),
                    ErrorKind::Unsupported => AppError::io_error(format!(
                        "Atomic no-replace directory delivery is unsupported for '{}': {err}",
                        deliver_target.display()
                    )),
                    _ => AppError::io_error(format!(
                        "Failed atomically delivering cloned repository to '{}': {err}",
                        deliver_target.display()
                    )),
                })?;

            verify_clone_artifact_identity_sync(
                &deliver_target,
                &deliver_identity,
                &deliver_env,
                &deliver_extra_envs,
            )?;
            let canonical_worktree = fs::canonicalize(&deliver_target).map_err(|err| {
                AppError::io_error(format!(
                    "Failed canonicalizing delivered repository '{}': {err}",
                    deliver_target.display()
                ))
            })?;
            let canonical_git_dir =
                fs::canonicalize(deliver_target.join(".git")).map_err(|err| {
                    AppError::io_error(format!(
                        "Failed canonicalizing delivered repository .git '{}': {err}",
                        deliver_target.display()
                    ))
                })?;
            Ok((canonical_worktree, canonical_git_dir))
        },
        "clone delivery task",
    )
    .await
}

/// 新仓库句柄登记后的基础字段与实时文件系统身份核验结果。
pub(super) struct CloneHandleCheck {
    pub(super) matches_basic: bool,
    pub(super) matches_live_fs: bool,
    pub(super) common_dir_identity: Option<platform::FileIdentity>,
    pub(super) expected_worktree_identity: platform::FileIdentity,
    pub(super) expected_git_dir_identity: platform::FileIdentity,
}

/// 登记新仓库句柄后复核基础字段与实时文件系统身份，返回基本匹配、实时匹配与共用的身份快照。
pub(super) async fn verify_opened_clone_handle(
    handle: &RepoHandle,
    snapshot: &RepoSnapshot,
    delivered_canonical: &Path,
    delivered_canonical_git_dir: &Path,
    verified_identity: &VerifiedCloneArtifactIdentity,
) -> CloneHandleCheck {
    let expected_repo_id = derive_repo_id(delivered_canonical_git_dir);
    let handle_matches_basic = handle.worktree_root() == delivered_canonical
        && handle.git_dir() == delivered_canonical_git_dir
        && handle.repo_id() == expected_repo_id
        && snapshot.head_oid == verified_identity.resolved_head_oid;

    let post_open_wt = delivered_canonical.to_path_buf();
    let post_open_gd = delivered_canonical_git_dir.to_path_buf();
    let post_open_cd = handle.common_dir().to_path_buf();
    let expected_wt_id = verified_identity.work_dir_identity;
    let expected_gd_id = verified_identity.git_dir_identity;
    let live_fs_probe = tokio::task::spawn_blocking(move || {
        let wt_ok = platform::symlink_file_identity(&post_open_wt).ok() == Some(expected_wt_id);
        let gd_ok = platform::symlink_file_identity(&post_open_gd).ok() == Some(expected_gd_id);
        let cd_id = platform::symlink_file_identity(&post_open_cd).ok();
        (wt_ok && gd_ok, cd_id)
    })
    .await
    .unwrap_or((false, None));
    let (handle_matches_live_fs, common_dir_identity_opt) = live_fs_probe;
    CloneHandleCheck {
        matches_basic: handle_matches_basic,
        matches_live_fs: handle_matches_live_fs,
        common_dir_identity: common_dir_identity_opt,
        expected_worktree_identity: expected_wt_id,
        expected_git_dir_identity: expected_gd_id,
    }
}

/// 处理交付仓库在登记句柄后的身份漂移：按会话代次关闭句柄、锁定失败终态并发射失败响应。
pub(super) async fn finish_drifted_clone_registration(
    manager: &RepoManager,
    handle: &RepoHandle,
    session_guard: &mut CloneSessionRegistrationGuard,
    exec: CloneGitExecOutcome,
    emitter: &Arc<CloneFrameEmitter>,
    operation_id: String,
) -> CloneRepoResponse {
    // I-R2-P1-04：按精确会话代次摘除当前未引用句柄并等待对应 watcher 停机，绝不无代次限制地误伤已有会话
    if let Some(closed) = manager.close_unreferenced_repo_session_for_generation(
        handle.repo_id(),
        handle.session_generation(),
    ) {
        closed.wait_for_watcher_stop().await;
    }
    let _ = session_guard.lock_failed_or_cancelled(false);
    exec.disarm_on_completed();
    let drift_err = AppError::repo_conflict(
        "Delivered repository identity drifted during registration; closed mismatched handle",
        Some(operation_id.clone()),
        None,
        None,
    );
    emitter.emit_failed(drift_err, CloneCleanupStatus::NotNeeded, None);
    session_guard.finish(CloneTerminalOutcome {
        cleanup_status: CloneCleanupStatus::NotNeeded,
        retained_temp_path: None,
    });
    CloneRepoResponse {
        operation_id,
        terminal_kind: CloneTerminalKind::Failed,
        repo_id: None,
        worktree_path: None,
        cleanup_status: CloneCleanupStatus::NotNeeded,
        retained_temp_path: None,
    }
}
