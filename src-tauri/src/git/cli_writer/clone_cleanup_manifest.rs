//! 中断克隆清单捕获与已冻结清单转删除计划。

use super::clone_cleanup_inspect::{
    inspect_staging_dir_before_cleanup_sync, StagingPreCleanupAudit,
};
use super::clone_cleanup_tree::audit_worktree_matches_tracked_index_with_hook_sync;
use super::clone_config_audit::audit_clone_dotgit_config_with_inventory_async;
use super::clone_crypto::{sha256_bytes_hex, stream_file_matches_sha256_sync};
use super::clone_interrupted::{
    capture_interrupted_unborn_git_dir_recursive_sync, probe_interrupted_staging_repo_kind_sync,
    InterruptedGitProbeKind,
};
use super::clone_inventory::{build_clone_staging_readonly_git_cmd, CloneGitConfigAudit};
use super::clone_manifest::{
    resolve_fresh_git_template_sha256_map_async, AuditedStagingDeletePlan, AuditedStagingDir,
    AuditedStagingFile, CloneCleanupBaseline, ManifestEntryKind, ManifestEntrySnapshot,
    StagingContentManifest,
};
use super::clone_staging::{verify_clone_staging_ownership_sync, CloneStagingContext};
use super::{AUX_GIT_TIMEOUT, CLONE_OWNER_MARKER_FILE};
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::platform;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 将已通过审计的 `AuditedStagingDeletePlan` 与归属标记打包为冻结 `StagingContentManifest`
fn manifest_from_audited_plan(
    ctx: &CloneStagingContext,
    plan: &AuditedStagingDeletePlan,
) -> Option<StagingContentManifest> {
    let mut entries: HashMap<PathBuf, ManifestEntrySnapshot> = HashMap::new();
    entries.insert(
        PathBuf::from(CLONE_OWNER_MARKER_FILE),
        ManifestEntrySnapshot {
            kind: ManifestEntryKind::File,
            identity: ctx.marker_identity,
            len: ctx.marker_bytes.len() as u64,
            sha256: Some(sha256_bytes_hex(&ctx.marker_bytes)),
        },
    );
    for d in &plan.dirs {
        let rel = d.path.strip_prefix(&ctx.staging_dir).ok()?.to_path_buf();
        entries.insert(
            rel,
            ManifestEntrySnapshot {
                kind: ManifestEntryKind::Dir,
                identity: d.identity,
                len: 0,
                sha256: None,
            },
        );
    }
    for f in &plan.files {
        let rel = f.path.strip_prefix(&ctx.staging_dir).ok()?.to_path_buf();
        entries.insert(
            rel,
            ManifestEntrySnapshot {
                kind: if f.is_symlink {
                    ManifestEntryKind::Symlink
                } else {
                    ManifestEntryKind::File
                },
                identity: f.identity,
                len: f.expected_len,
                sha256: Some(f.expected_sha256.clone()),
            },
        );
    }
    Some(StagingContentManifest { entries })
}

/// 在活跃 `clone_repo_internal` 进程树确认退出后、进入 `before_cleanup_hook` 之前，
/// 基于纯本地归属证据实时审计并冻结中断现场为不可变 `StagingContentManifest`（RES-R2-P0-03 / b08 / 11I）：
/// - 任何已有外来文件、非法符号链接、无归属数据都会使采集返回 `None`，进而保守保留并返回 `RetainedUncertain`；
/// - 任何在 `before_cleanup_hook` 之后外部注入或篡改的文件均不在冻结清单内，后续清理一律拦截并返回 `RetainedUncertain`。
pub(super) async fn capture_verified_interrupted_live_clone_manifest_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Option<Arc<StagingContentManifest>> {
    // 1. 核验暂存包装目录顶层（仅允许归属标记与可选 repo/）并判定中断子形态
    let ctx_probe = ctx.clone();
    enum TopLevelProbe {
        WrapperOnly(StagingContentManifest),
        HasRepo(InterruptedGitProbeKind, platform::FileIdentity),
        Invalid,
    }
    let top_probe = tokio::task::spawn_blocking(move || -> TopLevelProbe {
        if !verify_clone_staging_ownership_sync(&ctx_probe) {
            return TopLevelProbe::Invalid;
        }
        let Ok(top_entries) = fs::read_dir(&ctx_probe.staging_dir) else {
            return TopLevelProbe::Invalid;
        };
        let mut repo_id: Option<platform::FileIdentity> = None;
        for entry_res in top_entries {
            let Ok(entry) = entry_res else {
                return TopLevelProbe::Invalid;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return TopLevelProbe::Invalid;
            };
            if meta.file_type().is_symlink() {
                return TopLevelProbe::Invalid;
            }
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                return TopLevelProbe::Invalid;
            };
            if name == CLONE_OWNER_MARKER_FILE {
                if !meta.is_file() {
                    return TopLevelProbe::Invalid;
                }
            } else if name == "repo" {
                if !meta.is_dir() {
                    return TopLevelProbe::Invalid;
                }
                let Ok(id) = platform::symlink_file_identity(&path) else {
                    return TopLevelProbe::Invalid;
                };
                repo_id = Some(id);
            } else {
                return TopLevelProbe::Invalid;
            }
        }
        let Some(rid) = repo_id else {
            let mut entries = HashMap::new();
            entries.insert(
                PathBuf::from(CLONE_OWNER_MARKER_FILE),
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::File,
                    identity: ctx_probe.marker_identity,
                    len: ctx_probe.marker_bytes.len() as u64,
                    sha256: Some(sha256_bytes_hex(&ctx_probe.marker_bytes)),
                },
            );
            return TopLevelProbe::WrapperOnly(StagingContentManifest { entries });
        };
        let kind = probe_interrupted_staging_repo_kind_sync(&ctx_probe);
        TopLevelProbe::HasRepo(kind, rid)
    })
    .await
    .ok()?;

    let (probe_kind, repo_identity) = match top_probe {
        TopLevelProbe::Invalid => return None,
        TopLevelProbe::WrapperOnly(m) => return Some(Arc::new(m)),
        TopLevelProbe::HasRepo(kind, rid) => (kind, rid),
    };

    match probe_kind {
        InterruptedGitProbeKind::InvalidOrForeign => None,
        InterruptedGitProbeKind::EmptyRepoOnly => {
            let mut entries = HashMap::new();
            entries.insert(
                PathBuf::from(CLONE_OWNER_MARKER_FILE),
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::File,
                    identity: ctx.marker_identity,
                    len: ctx.marker_bytes.len() as u64,
                    sha256: Some(sha256_bytes_hex(&ctx.marker_bytes)),
                },
            );
            entries.insert(
                PathBuf::from("repo"),
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::Dir,
                    identity: repo_identity,
                    len: 0,
                    sha256: None,
                },
            );
            Some(Arc::new(StagingContentManifest { entries }))
        }
        InterruptedGitProbeKind::UnbornDotGit { has_config } => {
            let template_hashes =
                resolve_fresh_git_template_sha256_map_async(extra_envs, None, AUX_GIT_TIMEOUT)
                    .await;
            let config_audit = if has_config {
                let audit = audit_clone_dotgit_config_with_inventory_async(
                    ctx, env_state, extra_envs, false, false,
                )
                .await;
                if !audit.config_valid
                    || (audit.observed_remote_url.is_some() && !audit.bound_to_expected_remote)
                {
                    return None;
                }
                audit
            } else {
                CloneGitConfigAudit::default()
            };

            let ctx_cap = ctx.clone();
            let manifest_opt =
                tokio::task::spawn_blocking(move || -> Option<StagingContentManifest> {
                    if !verify_clone_staging_ownership_sync(&ctx_cap) {
                        return None;
                    }
                    let dot_git = ctx_cap.clone_work_dir.join(".git");
                    let git_meta = fs::symlink_metadata(&dot_git).ok()?;
                    if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
                        return None;
                    }
                    let git_id = platform::symlink_file_identity(&dot_git).ok()?;
                    if platform::symlink_file_identity(&ctx_cap.clone_work_dir).ok()
                        != Some(repo_identity)
                    {
                        return None;
                    }
                    let mut entries: HashMap<PathBuf, ManifestEntrySnapshot> = HashMap::new();
                    entries.insert(
                        PathBuf::from(CLONE_OWNER_MARKER_FILE),
                        ManifestEntrySnapshot {
                            kind: ManifestEntryKind::File,
                            identity: ctx_cap.marker_identity,
                            len: ctx_cap.marker_bytes.len() as u64,
                            sha256: Some(sha256_bytes_hex(&ctx_cap.marker_bytes)),
                        },
                    );
                    entries.insert(
                        PathBuf::from("repo"),
                        ManifestEntrySnapshot {
                            kind: ManifestEntryKind::Dir,
                            identity: repo_identity,
                            len: 0,
                            sha256: None,
                        },
                    );
                    entries.insert(
                        PathBuf::from("repo").join(".git"),
                        ManifestEntrySnapshot {
                            kind: ManifestEntryKind::Dir,
                            identity: git_id,
                            len: 0,
                            sha256: None,
                        },
                    );
                    let mut rel_components = Vec::new();
                    if !capture_interrupted_unborn_git_dir_recursive_sync(
                        &ctx_cap.staging_dir,
                        &dot_git,
                        git_id,
                        &mut rel_components,
                        template_hashes.as_ref(),
                        &config_audit,
                        &mut entries,
                    ) {
                        return None;
                    }
                    Some(StagingContentManifest { entries })
                })
                .await
                .ok()
                .flatten();
            manifest_opt.map(Arc::new)
        }
        InterruptedGitProbeKind::RefOrWorktreePresent => {
            let template_hashes =
                resolve_fresh_git_template_sha256_map_async(extra_envs, None, AUX_GIT_TIMEOUT)
                    .await;
            let config_audit = audit_clone_dotgit_config_with_inventory_async(
                ctx, env_state, extra_envs, true, true,
            )
            .await;
            config_audit.local_inventory.as_ref()?;
            let ctx_pre = ctx.clone();
            let cfg_pre = config_audit.clone();
            let pre_audit = tokio::task::spawn_blocking(move || {
                inspect_staging_dir_before_cleanup_sync(
                    &ctx_pre,
                    &CloneCleanupBaseline::GitStartedNoManifest,
                    template_hashes.as_ref(),
                    &cfg_pre,
                )
            })
            .await
            .ok()?;
            let plan = match pre_audit {
                StagingPreCleanupAudit::CleanReadyToDelete(plan) => plan,
                StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(mut plan) => {
                    let local_inv = config_audit.local_inventory.as_ref()?;
                    let runner =
                        ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());
                    let autocrlf_true = {
                        let cfg_args = [
                            OsString::from("--no-optional-locks"),
                            OsString::from("config"),
                            OsString::from("--get"),
                            OsString::from("core.autocrlf"),
                        ];
                        let cfg_cmd = build_clone_staging_readonly_git_cmd(&runner, ctx, &cfg_args);
                        runner
                            .run_command(cfg_cmd, None, Some(AUX_GIT_TIMEOUT))
                            .await
                            .ok()
                            .filter(|o| o.success)
                            .is_some_and(|o| o.stdout_lossy().trim().eq_ignore_ascii_case("true"))
                    };
                    let ctx_wt = ctx.clone();
                    let inv_wt = local_inv.clone();
                    let ok = tokio::task::spawn_blocking(move || {
                        if !verify_clone_staging_ownership_sync(&ctx_wt) {
                            return None;
                        }
                        if audit_worktree_matches_tracked_index_with_hook_sync(
                            &ctx_wt.staging_dir,
                            &ctx_wt.clone_work_dir,
                            b"",
                            true,
                            1,
                            &inv_wt.verified_head_tree_files,
                            &inv_wt.verified_head_tree_dirs,
                            autocrlf_true,
                            None,
                            Some(&inv_wt),
                            &mut plan,
                            None,
                        ) {
                            Some(plan)
                        } else {
                            None
                        }
                    })
                    .await
                    .ok()
                    .flatten()?;
                    ok
                }
                StagingPreCleanupAudit::NotFound | StagingPreCleanupAudit::Uncertain => {
                    return None;
                }
            };
            manifest_from_audited_plan(ctx, &plan).map(Arc::new)
        }
    }
}

/// 严格按活跃中断会话冻结的 `StagingContentManifest` 逐目录/逐文件单流核验当前暂存目录并构建删除计划：
/// 任意计划外新增条目（含 `before_cleanup_hook` 注入）、改写、替换或类型漂移立即返回 `Uncertain`。
pub(super) fn build_plan_from_frozen_interrupted_manifest_sync(
    ctx: &CloneStagingContext,
    manifest: &StagingContentManifest,
) -> StagingPreCleanupAudit {
    match fs::symlink_metadata(&ctx.staging_dir) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return StagingPreCleanupAudit::NotFound,
        Err(_) => return StagingPreCleanupAudit::Uncertain,
    }
    if !verify_clone_staging_ownership_sync(ctx) {
        return StagingPreCleanupAudit::Uncertain;
    }

    let git_objects_root = ctx.clone_work_dir.join(".git").join("objects");
    let mut plan = AuditedStagingDeletePlan::default();

    #[allow(clippy::too_many_arguments)]
    fn walk_dir(
        ctx: &CloneStagingContext,
        manifest: &StagingContentManifest,
        git_objects_root: &Path,
        dir: &Path,
        expected_dir_id: platform::FileIdentity,
        depth: usize,
        is_staging_root: bool,
        plan: &mut AuditedStagingDeletePlan,
    ) -> bool {
        let Ok(dir_pin) = platform::open_pinned_directory_nofollow(dir) else {
            return false;
        };
        if dir_pin.identity() != expected_dir_id {
            return false;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry_res in entries {
            let Ok(entry) = entry_res else {
                return false;
            };
            let path = entry.path();
            let name_os = entry.file_name();
            let Ok(rel) = path.strip_prefix(&ctx.staging_dir) else {
                return false;
            };
            let Some(expected) = manifest.entries.get(rel) else {
                // 不在冻结清单中的任何新增/外来条目 -> 立即拒绝并保留现场
                return false;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return false;
            };
            let Ok(identity) = platform::symlink_file_identity(&path) else {
                return false;
            };
            if identity != expected.identity {
                return false;
            }
            if is_staging_root && name_os == OsStr::new(CLONE_OWNER_MARKER_FILE) {
                if expected.kind != ManifestEntryKind::File || !meta.is_file() {
                    return false;
                }
                continue;
            }
            if meta.file_type().is_symlink() {
                if expected.kind != ManifestEntryKind::Symlink {
                    return false;
                }
                let Ok(target) = fs::read_link(&path) else {
                    return false;
                };
                let target_bytes = target.as_os_str().as_encoded_bytes();
                let target_len = target_bytes.len() as u64;
                let target_sha = sha256_bytes_hex(target_bytes);
                if target_len != expected.len
                    || expected.sha256.as_deref() != Some(target_sha.as_str())
                {
                    return false;
                }
                plan.files.push(AuditedStagingFile {
                    path,
                    identity,
                    expected_len: target_len,
                    is_symlink: true,
                    expected_sha256: target_sha,
                });
            } else if meta.is_dir() {
                if expected.kind != ManifestEntryKind::Dir {
                    return false;
                }
                plan.dirs.push(AuditedStagingDir {
                    path: path.clone(),
                    identity,
                    depth,
                });
                if !walk_dir(
                    ctx,
                    manifest,
                    git_objects_root,
                    &path,
                    identity,
                    depth + 1,
                    false,
                    plan,
                ) {
                    return false;
                }
            } else if meta.is_file() {
                if expected.kind != ManifestEntryKind::File {
                    return false;
                }
                let Some(expected_sha) = expected.sha256.as_deref() else {
                    return false;
                };
                let Ok(Some((reg_info, mut open_file))) =
                    dir_pin.open_child_regular_file_nofollow_os(&name_os, false)
                else {
                    return false;
                };
                let Ok(open_meta) = open_file.metadata() else {
                    return false;
                };
                let allow_hardlink =
                    path.strip_prefix(git_objects_root).is_ok() && reg_info.nlink >= 1;
                if reg_info.identity != identity
                    || !open_meta.is_file()
                    || open_meta.len() != expected.len
                    || (!allow_hardlink && reg_info.nlink != 1)
                {
                    return false;
                }
                if !stream_file_matches_sha256_sync(&mut open_file, expected.len, expected_sha)
                    .unwrap_or(false)
                {
                    return false;
                }
                if platform::symlink_file_identity(&path).ok() != Some(identity) {
                    return false;
                }
                plan.files.push(AuditedStagingFile {
                    path,
                    identity,
                    expected_len: expected.len,
                    is_symlink: false,
                    expected_sha256: expected_sha.to_string(),
                });
            } else {
                return false;
            }
        }
        true
    }

    if walk_dir(
        ctx,
        manifest,
        &git_objects_root,
        &ctx.staging_dir,
        ctx.staging_identity,
        0,
        true,
        &mut plan,
    ) {
        StagingPreCleanupAudit::CleanReadyToDelete(plan)
    } else {
        StagingPreCleanupAudit::Uncertain
    }
}
