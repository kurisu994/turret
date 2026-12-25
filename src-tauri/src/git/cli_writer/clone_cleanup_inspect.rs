//! 暂存目录清理前归属、符号链接与外来项审计。

use super::clone_cleanup_manifest::build_plan_from_frozen_interrupted_manifest_sync;
use super::clone_git_audit::{
    audit_clone_git_dir_recursive_sync, verify_entry_against_effective_inventory,
};
use super::clone_inventory::CloneGitConfigAudit;
use super::clone_manifest::{
    AuditedStagingDeletePlan, AuditedStagingDir, CloneCleanupBaseline, ManifestEntryKind,
};
use super::clone_staging::{verify_clone_staging_ownership_sync, CloneStagingContext};
use super::CLONE_OWNER_MARKER_FILE;
use crate::platform;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;

/// 检查暂存目录顶层与 `repo/.git` 是否存在符号链接或未授权外来条目
pub(super) enum StagingPreCleanupAudit {
    NotFound,
    CleanReadyToDelete(AuditedStagingDeletePlan),
    NeedsTrackedWorktreeCheck(AuditedStagingDeletePlan),
    Uncertain,
}

pub(super) fn inspect_staging_dir_before_cleanup_sync(
    ctx: &CloneStagingContext,
    baseline: &CloneCleanupBaseline,
    template_hashes: Option<&HashMap<String, String>>,
    config_audit: &CloneGitConfigAudit,
) -> StagingPreCleanupAudit {
    if let CloneCleanupBaseline::GitInterruptedLiveSession(interrupted_manifest) = baseline {
        return match interrupted_manifest {
            Some(m) => build_plan_from_frozen_interrupted_manifest_sync(ctx, m.as_ref()),
            None => match fs::symlink_metadata(&ctx.staging_dir) {
                Err(err) if err.kind() == ErrorKind::NotFound => StagingPreCleanupAudit::NotFound,
                _ => StagingPreCleanupAudit::Uncertain,
            },
        };
    }

    match fs::symlink_metadata(&ctx.staging_dir) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return StagingPreCleanupAudit::NotFound,
        Err(_) => return StagingPreCleanupAudit::Uncertain,
    }

    if !verify_clone_staging_ownership_sync(ctx) {
        return StagingPreCleanupAudit::Uncertain;
    }

    let manifest = baseline.manifest();
    let local_inv = config_audit.local_inventory.as_ref();
    let git_not_started = matches!(baseline, CloneCleanupBaseline::GitNotStarted);

    let Ok(top_entries) = fs::read_dir(&ctx.staging_dir) else {
        return StagingPreCleanupAudit::Uncertain;
    };

    let mut has_repo_dir = false;
    let mut plan = AuditedStagingDeletePlan::default();
    for entry_res in top_entries {
        let Ok(entry) = entry_res else {
            return StagingPreCleanupAudit::Uncertain;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return StagingPreCleanupAudit::Uncertain;
        };
        if meta.file_type().is_symlink() {
            return StagingPreCleanupAudit::Uncertain;
        }
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            return StagingPreCleanupAudit::Uncertain;
        };
        if name == CLONE_OWNER_MARKER_FILE {
            if !meta.is_file() {
                return StagingPreCleanupAudit::Uncertain;
            }
            continue;
        }
        if name == "repo" {
            // RES-R1-P0-03 / RES-R2-P0-03：Git 未启动或既无 StagingContentManifest 又无 LocalTrustedCloneInventory 时，
            // 任何 `repo/` 目录项均缺少可信创建或内容清单，必须一律保守保留并返回 RetainedUncertain
            if git_not_started || (manifest.is_none() && local_inv.is_none()) {
                return StagingPreCleanupAudit::Uncertain;
            }
            if !meta.is_dir() {
                return StagingPreCleanupAudit::Uncertain;
            }
            let Ok(repo_id) = platform::symlink_file_identity(&path) else {
                return StagingPreCleanupAudit::Uncertain;
            };
            if !verify_entry_against_effective_inventory(
                &ctx.staging_dir,
                &path,
                ManifestEntryKind::Dir,
                repo_id,
                0,
                None,
                manifest,
                local_inv,
                local_inv.is_some(),
            ) {
                return StagingPreCleanupAudit::Uncertain;
            }
            plan.dirs.push(AuditedStagingDir {
                path: path.clone(),
                identity: repo_id,
                depth: 0,
            });
            has_repo_dir = true;
            continue;
        }
        // 暂存包装目录顶层出现任何未授权外来文件或目录 -> 保留并上报 RetainedUncertain
        return StagingPreCleanupAudit::Uncertain;
    }

    if !has_repo_dir {
        return StagingPreCleanupAudit::CleanReadyToDelete(plan);
    }

    let Ok(repo_entries) = fs::read_dir(&ctx.clone_work_dir) else {
        return StagingPreCleanupAudit::Uncertain;
    };

    let mut has_non_git_entries = false;
    let mut has_git_dir = false;
    for entry_res in repo_entries {
        let Ok(entry) = entry_res else {
            return StagingPreCleanupAudit::Uncertain;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return StagingPreCleanupAudit::Uncertain;
        };
        if entry.file_name() == OsStr::new(".git") {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return StagingPreCleanupAudit::Uncertain;
            }
            let Ok(git_id) = platform::symlink_file_identity(&path) else {
                return StagingPreCleanupAudit::Uncertain;
            };
            if !verify_entry_against_effective_inventory(
                &ctx.staging_dir,
                &path,
                ManifestEntryKind::Dir,
                git_id,
                0,
                None,
                manifest,
                local_inv,
                local_inv.is_some(),
            ) {
                return StagingPreCleanupAudit::Uncertain;
            }
            plan.dirs.push(AuditedStagingDir {
                path: path.clone(),
                identity: git_id,
                depth: 1,
            });
            let mut rel_components = Vec::new();
            if !audit_clone_git_dir_recursive_sync(
                &ctx.staging_dir,
                &path,
                git_id,
                &mut rel_components,
                2,
                manifest,
                template_hashes,
                config_audit,
                &mut plan,
            ) {
                return StagingPreCleanupAudit::Uncertain;
            }
            has_git_dir = true;
        } else {
            has_non_git_entries = true;
        }
    }

    if !has_git_dir {
        return StagingPreCleanupAudit::Uncertain;
    }

    if !has_non_git_entries {
        return StagingPreCleanupAudit::CleanReadyToDelete(plan);
    }

    // 工作树中出现非 `.git` 条目：必须存在真实 `.git/index` 文件才能逐项核验类型与内容哈希
    let index_path = ctx.clone_work_dir.join(".git").join("index");
    let has_real_index = fs::symlink_metadata(&index_path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file());
    if !has_real_index {
        return StagingPreCleanupAudit::Uncertain;
    }

    StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(plan)
}
