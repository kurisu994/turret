//! 克隆暂存目录清理：细粒度测试 Hook、受审计删除与交付身份核验。

use super::clone_cleanup_inspect::{
    inspect_staging_dir_before_cleanup_sync, StagingPreCleanupAudit,
};
use super::clone_cleanup_tree::{
    audit_worktree_matches_tracked_index_with_hook_sync,
    safe_remove_audited_staging_tree_with_hook_sync,
};
use super::clone_config_audit::audit_clone_dotgit_config_with_inventory_async;
use super::clone_crypto::run_blocking_hook_propagating_panic;
use super::clone_frames::sanitize_retained_temp_path;
use super::clone_interrupted::parse_clone_tracked_index_blobs_z;
use super::clone_inventory::CloneGitConfigAudit;
use super::clone_manifest::{
    capture_staging_content_manifest_sync, resolve_fresh_git_template_sha256_map_async,
    CloneCleanupBaseline, StagingContentManifest,
};
use super::clone_staging::{
    tree_contains_no_symlinks, verify_clone_staging_ownership_sync, CloneStagingContext,
};
use super::write_support::path_for_git_env;
use super::{AUX_GIT_TIMEOUT, CLONE_OWNER_MARKER_FILE};
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::git::state;
use crate::ipc::{AppError, CloneCleanupStatus};
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// 克隆暂存清理按路径触发的共享测试钩子类型
type CloneCleanupPathHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// Clone 暂存清理细粒度测试钩子（零生产路径开销，支持单流基线建立、逐项删除前与平台原子提交前边界测试）
#[derive(Default)]
pub(super) struct CloneCleanupTestHooks {
    pub(super) during_baseline_stream_hook: Option<CloneCleanupPathHook>,
    pub(super) before_delete_pass_hook: Option<Box<dyn FnOnce() + Send>>,
    pub(super) before_each_unlink_hook: Option<CloneCleanupPathHook>,
    pub(super) inside_platform_unlink_before_commit_hook: Option<CloneCleanupPathHook>,
}

/// 执行严格受控的克隆半成品暂存目录清理（RES-R1-P0-03 / RES-R2-P0-03 / P1-14）
pub(super) async fn cleanup_clone_staging_dir_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    baseline: CloneCleanupBaseline,
) -> (CloneCleanupStatus, Option<String>) {
    cleanup_clone_staging_dir_with_detailed_hooks_async(
        ctx,
        env_state,
        extra_envs,
        baseline,
        None,
        AUX_GIT_TIMEOUT,
        CloneCleanupTestHooks::default(),
    )
    .await
}

#[cfg(test)]
pub(super) async fn cleanup_clone_staging_dir_with_hooks_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    baseline: CloneCleanupBaseline,
    template_probe_env_override: Option<&EnvFixState>,
    template_probe_timeout: Duration,
    before_delete_pass_hook: Option<Box<dyn FnOnce() + Send>>,
) -> (CloneCleanupStatus, Option<String>) {
    cleanup_clone_staging_dir_with_detailed_hooks_async(
        ctx,
        env_state,
        extra_envs,
        baseline,
        template_probe_env_override,
        template_probe_timeout,
        CloneCleanupTestHooks {
            before_delete_pass_hook,
            ..Default::default()
        },
    )
    .await
}

pub(super) async fn cleanup_clone_staging_dir_with_detailed_hooks_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    baseline: CloneCleanupBaseline,
    template_probe_env_override: Option<&EnvFixState>,
    template_probe_timeout: Duration,
    mut hooks: CloneCleanupTestHooks,
) -> (CloneCleanupStatus, Option<String>) {
    let retained_display = sanitize_retained_temp_path(Some(ctx.display_staging_path()));
    let needs_git_meta_audit = !matches!(
        baseline,
        CloneCleanupBaseline::GitNotStarted | CloneCleanupBaseline::GitInterruptedLiveSession(_)
    );
    let derive_local_inventory = matches!(baseline, CloneCleanupBaseline::GitStartedNoManifest);
    let template_hashes = if needs_git_meta_audit {
        resolve_fresh_git_template_sha256_map_async(
            extra_envs,
            template_probe_env_override,
            template_probe_timeout,
        )
        .await
    } else {
        None
    };
    let config_audit = if needs_git_meta_audit {
        audit_clone_dotgit_config_with_inventory_async(
            ctx,
            env_state,
            extra_envs,
            derive_local_inventory,
            false,
        )
        .await
    } else {
        CloneGitConfigAudit::default()
    };

    let ctx_pre = ctx.clone();
    let baseline_pre = baseline.clone();
    let config_audit_pre = config_audit.clone();
    let pre_audit = tokio::task::spawn_blocking(move || {
        inspect_staging_dir_before_cleanup_sync(
            &ctx_pre,
            &baseline_pre,
            template_hashes.as_ref(),
            &config_audit_pre,
        )
    })
    .await
    .unwrap_or(StagingPreCleanupAudit::Uncertain);

    let audited_plan = match pre_audit {
        StagingPreCleanupAudit::NotFound => return (CloneCleanupStatus::NotNeeded, None),
        StagingPreCleanupAudit::Uncertain => {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        }
        StagingPreCleanupAudit::CleanReadyToDelete(plan) => plan,
        StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(mut plan) => {
            // 纯只读查询暂存仓库 `.git/index` 中的全部追踪条目（模式 + 对象 OID）与 `core.autocrlf` 设置，完整继承受控隔离环境变量
            let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());
            let args = [
                OsString::from("--no-optional-locks"),
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("ls-files"),
                OsString::from("-s"),
                OsString::from("-z"),
            ];
            let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
            let mut cmd = runner.build_git_std_command(
                None,
                &arg_refs,
                Some(&ctx.clone_work_dir),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            cmd.env(
                "GIT_DIR",
                path_for_git_env(&ctx.clone_work_dir.join(".git")),
            );
            cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.clone_work_dir));
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
            cmd.env("LC_ALL", "C").env("LANG", "C");

            let Ok(output) = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            if !output.success {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }

            let Some((tracked_files, tracked_dir_prefixes)) =
                parse_clone_tracked_index_blobs_z(&output.stdout)
            else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };

            let autocrlf_true = {
                let cfg_args = [
                    OsString::from("--no-optional-locks"),
                    OsString::from("config"),
                    OsString::from("--get"),
                    OsString::from("core.autocrlf"),
                ];
                let cfg_refs: Vec<&OsStr> = cfg_args.iter().map(OsString::as_os_str).collect();
                let mut cfg_cmd = runner.build_git_std_command(
                    None,
                    &cfg_refs,
                    Some(&ctx.clone_work_dir),
                    AuthMode::BackgroundNonInteractive,
                    PathResolutionMode::BuiltinFastPaths,
                );
                cfg_cmd.env(
                    "GIT_DIR",
                    path_for_git_env(&ctx.clone_work_dir.join(".git")),
                );
                cfg_cmd.env("GIT_OPTIONAL_LOCKS", "0");
                cfg_cmd.env("LC_ALL", "C").env("LANG", "C");
                runner
                    .run_command(cfg_cmd, None, Some(AUX_GIT_TIMEOUT))
                    .await
                    .ok()
                    .filter(|o| o.success)
                    .is_some_and(|o| o.stdout_lossy().trim().eq_ignore_ascii_case("true"))
            };

            let ctx_verify = ctx.clone();
            let baseline_verify = baseline.clone();
            let local_inv_verify = config_audit.local_inventory.clone();
            let stream_hook = hooks.during_baseline_stream_hook.clone();
            let audited = match run_blocking_hook_propagating_panic(
                move || {
                    if !verify_clone_staging_ownership_sync(&ctx_verify) {
                        return None;
                    }
                    if audit_worktree_matches_tracked_index_with_hook_sync(
                        &ctx_verify.staging_dir,
                        &ctx_verify.clone_work_dir,
                        b"",
                        true,
                        1,
                        &tracked_files,
                        &tracked_dir_prefixes,
                        autocrlf_true,
                        baseline_verify.manifest(),
                        local_inv_verify.as_ref(),
                        &mut plan,
                        stream_hook.as_deref(),
                    ) {
                        Some(plan)
                    } else {
                        None
                    }
                },
                "clone worktree tracked audit",
            )
            .await
            {
                Ok(v) => v,
                Err(_) => return (CloneCleanupStatus::RetainedUncertain, retained_display),
            };

            match audited {
                Some(verified_plan) => verified_plan,
                None => return (CloneCleanupStatus::RetainedUncertain, retained_display),
            }
        }
    };

    if let Some(hook) = hooks.before_delete_pass_hook.take() {
        run_blocking_hook_propagating_panic(hook, "clone before_delete_pass_hook")
            .await
            .expect("clone before_delete_pass_hook task failed unexpectedly");
    }

    let ctx_delete = ctx.clone();
    let unlink_hook = hooks.before_each_unlink_hook.clone();
    let platform_commit_hook = hooks.inside_platform_unlink_before_commit_hook.clone();
    let delete_outcome = match run_blocking_hook_propagating_panic(
        move || {
            safe_remove_audited_staging_tree_with_hook_sync(
                &ctx_delete,
                audited_plan,
                unlink_hook.as_deref(),
                platform_commit_hook.as_deref(),
            )
        },
        "clone safe_remove_audited_staging_tree",
    )
    .await
    {
        Ok(st) => st,
        Err(_) => CloneCleanupStatus::CleanupFailed,
    };

    match delete_outcome {
        CloneCleanupStatus::Cleaned => (CloneCleanupStatus::Cleaned, None),
        CloneCleanupStatus::NotNeeded => (CloneCleanupStatus::NotNeeded, None),
        CloneCleanupStatus::RetainedUncertain => {
            (CloneCleanupStatus::RetainedUncertain, retained_display)
        }
        CloneCleanupStatus::CleanupFailed => (CloneCleanupStatus::CleanupFailed, retained_display),
    }
}

/// Verifying 阶段通过校验后冻结的克隆产物精确身份（防范交付前或登记前被替换为另一普通仓库）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VerifiedCloneArtifactIdentity {
    pub(super) work_dir_identity: platform::FileIdentity,
    pub(super) git_dir_identity: platform::FileIdentity,
    head_file_identity: platform::FileIdentity,
    head_raw_bytes: Vec<u8>,
    config_file_identity: platform::FileIdentity,
    config_raw_bytes: Vec<u8>,
    pub(super) resolved_head_oid: Option<String>,
}

/// 核验指定仓库目录是否与 Verifying 阶段冻结的工作目录、gitdir、HEAD 与 config 身份精确匹配
pub(super) fn verify_clone_artifact_identity_sync(
    repo_dir: &Path,
    expected: &VerifiedCloneArtifactIdentity,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let work_meta = fs::symlink_metadata(repo_dir).map_err(|err| {
        AppError::io_error(format!(
            "Verified cloned repository missing at '{}': {err}",
            repo_dir.display()
        ))
    })?;
    if work_meta.file_type().is_symlink() || !work_meta.is_dir() {
        return Err(AppError::repo_conflict(
            "Cloned repository worktree path is no longer a regular directory",
            None,
            None,
            None,
        ));
    }
    let actual_work_id = platform::symlink_file_identity(repo_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned worktree identity '{}': {err}",
            repo_dir.display()
        ))
    })?;
    if actual_work_id != expected.work_dir_identity {
        return Err(AppError::repo_conflict(
            "Cloned repository worktree directory identity drifted before delivery; refusing to deliver",
            None,
            None,
            None,
        ));
    }

    let dot_git = repo_dir.join(".git");
    let git_meta = fs::symlink_metadata(&dot_git).map_err(|err| {
        AppError::repo_conflict(
            format!("Cloned repository .git directory missing before delivery: {err}"),
            None,
            None,
            None,
        )
    })?;
    if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
        return Err(AppError::repo_conflict(
            "Cloned repository .git entry is no longer a regular directory",
            None,
            None,
            None,
        ));
    }
    let actual_git_id = platform::symlink_file_identity(&dot_git).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git directory identity '{}': {err}",
            dot_git.display()
        ))
    })?;
    if actual_git_id != expected.git_dir_identity {
        return Err(AppError::repo_conflict(
            "Cloned repository .git directory identity drifted before delivery; refusing to deliver",
            None,
            None,
            None,
        ));
    }

    let head_path = dot_git.join("HEAD");
    let head_meta = fs::symlink_metadata(&head_path).map_err(|err| {
        AppError::repo_conflict(
            format!("Cloned repository .git/HEAD missing before delivery: {err}"),
            None,
            None,
            None,
        )
    })?;
    if head_meta.file_type().is_symlink()
        || !head_meta.is_file()
        || platform::symlink_file_identity(&head_path).ok() != Some(expected.head_file_identity)
        || fs::read(&head_path).ok().as_deref() != Some(expected.head_raw_bytes.as_slice())
    {
        return Err(AppError::repo_conflict(
            "Cloned repository .git/HEAD identity or content drifted before delivery",
            None,
            None,
            None,
        ));
    }

    let config_path = dot_git.join("config");
    let config_meta = fs::symlink_metadata(&config_path).map_err(|err| {
        AppError::repo_conflict(
            format!("Cloned repository .git/config missing before delivery: {err}"),
            None,
            None,
            None,
        )
    })?;
    if config_meta.file_type().is_symlink()
        || !config_meta.is_file()
        || platform::symlink_file_identity(&config_path).ok() != Some(expected.config_file_identity)
        || platform::read_regular_file_nonblocking(&config_path)
            .ok()
            .as_deref()
            != Some(expected.config_raw_bytes.as_slice())
    {
        return Err(AppError::repo_conflict(
            "Cloned repository .git/config identity or content drifted before delivery",
            None,
            None,
            None,
        ));
    }

    let probe = state::probe_repo_state_with_env_and_overrides(repo_dir, env_state, extra_envs)?;
    if probe.head_oid != expected.resolved_head_oid {
        return Err(AppError::repo_conflict(
            "Cloned repository HEAD OID drifted before delivery; refusing to deliver",
            None,
            None,
            None,
        ));
    }
    Ok(())
}

/// 校验克隆完成后的暂存仓库 `.git` 结构完整性，冻结工作目录/gitdir/HEAD 身份并采集清理保护基线清单
pub(super) fn verify_cloned_staging_repo_sync(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<(VerifiedCloneArtifactIdentity, StagingContentManifest), AppError> {
    if !verify_clone_staging_ownership_sync(ctx) {
        return Err(AppError::io_error(
            "Clone staging directory ownership verification failed before delivery",
        ));
    }

    let repo_meta = fs::symlink_metadata(&ctx.clone_work_dir).map_err(|err| {
        AppError::io_error(format!(
            "Cloned repository directory missing at '{}': {err}",
            ctx.clone_work_dir.display()
        ))
    })?;
    if repo_meta.file_type().is_symlink() || !repo_meta.is_dir() {
        return Err(AppError::io_error(
            "Cloned repository path is not a regular directory",
        ));
    }
    let work_dir_identity =
        platform::symlink_file_identity(&ctx.clone_work_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed querying cloned worktree identity '{}': {err}",
                ctx.clone_work_dir.display()
            ))
        })?;

    let dot_git = ctx.clone_work_dir.join(".git");
    let git_meta = fs::symlink_metadata(&dot_git).map_err(|err| {
        AppError::io_error(format!(
            "Cloned repository missing .git metadata directory: {err}"
        ))
    })?;
    if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
        return Err(AppError::io_error(
            "Cloned repository .git entry is not a regular directory",
        ));
    }
    if !tree_contains_no_symlinks(&dot_git).unwrap_or(false) {
        return Err(AppError::io_error(
            "Cloned repository .git directory contains unexpected symbolic links",
        ));
    }
    let git_dir_identity = platform::symlink_file_identity(&dot_git).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git identity '{}': {err}",
            dot_git.display()
        ))
    })?;

    let head_path = dot_git.join("HEAD");
    let head_meta = fs::symlink_metadata(&head_path)
        .map_err(|err| AppError::io_error(format!("Cloned repository missing .git/HEAD: {err}")))?;
    if head_meta.file_type().is_symlink() || !head_meta.is_file() || head_meta.len() == 0 {
        return Err(AppError::io_error(
            "Cloned repository .git/HEAD is invalid or empty",
        ));
    }
    let head_file_identity = platform::symlink_file_identity(&head_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git/HEAD identity '{}': {err}",
            head_path.display()
        ))
    })?;
    let head_raw_bytes = fs::read(&head_path)
        .map_err(|err| AppError::io_error(format!("Failed reading cloned .git/HEAD: {err}")))?;

    let objects_meta = fs::symlink_metadata(dot_git.join("objects")).map_err(|err| {
        AppError::io_error(format!("Cloned repository missing .git/objects: {err}"))
    })?;
    if objects_meta.file_type().is_symlink() || !objects_meta.is_dir() {
        return Err(AppError::io_error(
            "Cloned repository .git/objects is not a regular directory",
        ));
    }

    let has_valid_refs = fs::symlink_metadata(dot_git.join("refs"))
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        || fs::symlink_metadata(dot_git.join("reftable"))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir());
    if !has_valid_refs {
        return Err(AppError::io_error(
            "Cloned repository missing valid .git/refs or .git/reftable directory",
        ));
    }

    let config_path = dot_git.join("config");
    let config_meta = fs::symlink_metadata(&config_path).map_err(|err| {
        AppError::io_error(format!("Cloned repository missing .git/config: {err}"))
    })?;
    if config_meta.file_type().is_symlink() || !config_meta.is_file() {
        return Err(AppError::io_error(
            "Cloned repository .git/config is not a regular file",
        ));
    }
    let config_file_identity = platform::symlink_file_identity(&config_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git/config identity '{}': {err}",
            config_path.display()
        ))
    })?;
    let config_raw_bytes = platform::read_regular_file_nonblocking(&config_path)
        .map_err(|err| AppError::io_error(format!("Failed reading cloned .git/config: {err}")))?;

    let _ = state::resolve_git_paths(&ctx.clone_work_dir)?;
    let probe =
        state::probe_repo_state_with_env_and_overrides(&ctx.clone_work_dir, env_state, extra_envs)?;
    let manifest = capture_staging_content_manifest_sync(ctx)?;

    Ok((
        VerifiedCloneArtifactIdentity {
            work_dir_identity,
            git_dir_identity,
            head_file_identity,
            head_raw_bytes,
            config_file_identity,
            config_raw_bytes,
            resolved_head_oid: probe.head_oid,
        },
        manifest,
    ))
}

/// 交付成功后仅安全删除暂存包装目录内我们创建的归属标记文件与空包装目录（非递归，绝不误删外来文件）
pub(super) fn remove_staging_wrapper_after_delivery_sync(ctx: &CloneStagingContext) {
    if !verify_clone_staging_ownership_sync(ctx) {
        return;
    }
    let marker_path = ctx.staging_dir.join(CLONE_OWNER_MARKER_FILE);
    if let Ok(meta) = fs::symlink_metadata(&marker_path) {
        if !meta.file_type().is_symlink() && meta.is_file() {
            let _ = fs::remove_file(&marker_path);
        }
    }
    let _ = fs::remove_dir(&ctx.staging_dir);
}
