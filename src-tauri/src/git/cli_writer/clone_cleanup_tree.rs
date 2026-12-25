//! 暂存工作树逐项 blob 哈希核验与受审计安全删除。

use super::clone_crypto::{
    compute_git_blob_oid_from_bytes, sha256_bytes_hex, stream_file_matches_sha256_sync,
    verify_open_worktree_file_and_sha256_sync,
};
use super::clone_git_audit::verify_entry_against_effective_inventory;
use super::clone_inventory::LocalTrustedCloneInventory;
use super::clone_manifest::{
    AuditedStagingDeletePlan, AuditedStagingDir, AuditedStagingFile, ManifestEntryKind,
    StagingContentManifest, TrackedIndexBlob,
};
use super::clone_staging::{verify_clone_staging_ownership_sync, CloneStagingContext};
use super::CLONE_OWNER_MARKER_FILE;
use crate::ipc::CloneCleanupStatus;
use crate::platform;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 递归核验暂存工作树内每个非 `.git` 条目的文件类型、精确 Git blob 内容哈希与基线清单（兼容原签名包装器）
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn audit_worktree_matches_tracked_index_sync(
    staging_root: &Path,
    dir: &Path,
    rel_prefix: &[u8],
    is_repo_root: bool,
    depth: usize,
    tracked_files: &HashMap<Vec<u8>, TrackedIndexBlob>,
    tracked_dir_prefixes: &HashSet<Vec<u8>>,
    autocrlf_true: bool,
    manifest: Option<&StagingContentManifest>,
    local_inventory: Option<&LocalTrustedCloneInventory>,
    plan: &mut AuditedStagingDeletePlan,
) -> bool {
    audit_worktree_matches_tracked_index_with_hook_sync(
        staging_root,
        dir,
        rel_prefix,
        is_repo_root,
        depth,
        tracked_files,
        tracked_dir_prefixes,
        autocrlf_true,
        manifest,
        local_inventory,
        plan,
        None,
    )
}

/// 递归核验暂存工作树内每个非 `.git` 条目：基于已钉住目录句柄单次打开普通文件并在单一流内同步完成
/// Git blob OID 归属校验与 SHA-256 删除基线建立，彻底消除内容校验与基线采集分离的等长改写空窗（RES-R2-P0-03）
#[allow(clippy::too_many_arguments)]
pub(super) fn audit_worktree_matches_tracked_index_with_hook_sync(
    staging_root: &Path,
    dir: &Path,
    rel_prefix: &[u8],
    is_repo_root: bool,
    depth: usize,
    tracked_files: &HashMap<Vec<u8>, TrackedIndexBlob>,
    tracked_dir_prefixes: &HashSet<Vec<u8>>,
    autocrlf_true: bool,
    manifest: Option<&StagingContentManifest>,
    local_inventory: Option<&LocalTrustedCloneInventory>,
    plan: &mut AuditedStagingDeletePlan,
    during_baseline_stream_hook: Option<&(dyn Fn(&Path) + Send + Sync)>,
) -> bool {
    if manifest.is_none() && local_inventory.is_none() {
        return false;
    }
    let Ok(dir_pin) = platform::open_pinned_directory_nofollow(dir) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            return false;
        };
        let name_os = entry.file_name();
        if is_repo_root && name_os == OsStr::new(".git") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        let Ok(identity) = platform::symlink_file_identity(&path) else {
            return false;
        };
        let name_bytes = name_os.as_encoded_bytes();
        let rel_path = if rel_prefix.is_empty() {
            name_bytes.to_vec()
        } else {
            let mut joined = Vec::with_capacity(rel_prefix.len() + 1 + name_bytes.len());
            joined.extend_from_slice(rel_prefix);
            joined.push(b'/');
            joined.extend_from_slice(name_bytes);
            joined
        };

        if meta.file_type().is_symlink() {
            let Some(expected) = tracked_files.get(&rel_path) else {
                return false;
            };
            if expected.mode != 0o120000 {
                return false;
            }
            let Ok(target) = fs::read_link(&path) else {
                return false;
            };
            let target_bytes = target.as_os_str().as_encoded_bytes();
            let actual_oid = compute_git_blob_oid_from_bytes(target_bytes, expected.oid.len());
            if actual_oid.as_deref() != Some(expected.oid.as_str()) {
                return false;
            }
            let target_sha256 = sha256_bytes_hex(target_bytes);
            let local_evidenced = local_inventory
                .is_some_and(|inv| inv.verified_head_tree_files.get(&rel_path) == Some(expected));
            if !verify_entry_against_effective_inventory(
                staging_root,
                &path,
                ManifestEntryKind::Symlink,
                identity,
                target_bytes.len() as u64,
                Some(&target_sha256),
                manifest,
                local_inventory,
                local_evidenced,
            ) {
                return false;
            }
            plan.files.push(AuditedStagingFile {
                path,
                identity,
                expected_len: target_bytes.len() as u64,
                is_symlink: true,
                expected_sha256: target_sha256,
            });
            continue;
        }
        if meta.is_dir() {
            if !tracked_dir_prefixes.contains(&rel_path) {
                return false;
            }
            let local_evidenced =
                local_inventory.is_some_and(|inv| inv.verified_head_tree_dirs.contains(&rel_path));
            if !verify_entry_against_effective_inventory(
                staging_root,
                &path,
                ManifestEntryKind::Dir,
                identity,
                0,
                None,
                manifest,
                local_inventory,
                local_evidenced,
            ) {
                return false;
            }
            plan.dirs.push(AuditedStagingDir {
                path: path.clone(),
                identity,
                depth,
            });
            if !audit_worktree_matches_tracked_index_with_hook_sync(
                staging_root,
                &path,
                &rel_path,
                false,
                depth + 1,
                tracked_files,
                tracked_dir_prefixes,
                autocrlf_true,
                manifest,
                local_inventory,
                plan,
                during_baseline_stream_hook,
            ) {
                return false;
            }
            continue;
        }
        if meta.is_file() {
            let Some(expected) = tracked_files.get(&rel_path) else {
                return false;
            };
            if !matches!(expected.mode, 0o100644 | 0o100755) {
                return false;
            }
            let Ok(Some((reg_info, mut open_file))) =
                dir_pin.open_child_regular_file_nofollow_os(&name_os, false)
            else {
                return false;
            };
            let Ok(open_meta) = open_file.metadata() else {
                return false;
            };
            if reg_info.identity != identity || reg_info.nlink != 1 || !open_meta.is_file() {
                return false;
            }
            let len = open_meta.len();
            let path_for_hook = path.clone();
            let mid_hook_cb = || {
                if let Some(hook) = during_baseline_stream_hook {
                    hook(&path_for_hook);
                }
            };
            let hook_ref: Option<&dyn Fn()> = during_baseline_stream_hook
                .is_some()
                .then_some(&mid_hook_cb as &dyn Fn());
            let Some(actual_sha256) = verify_open_worktree_file_and_sha256_sync(
                &mut open_file,
                len,
                &expected.oid,
                autocrlf_true,
                hook_ref,
            ) else {
                return false;
            };
            if platform::symlink_file_identity(&path).ok() != Some(identity) {
                return false;
            }
            let local_evidenced = local_inventory
                .is_some_and(|inv| inv.verified_head_tree_files.get(&rel_path) == Some(expected));
            if !verify_entry_against_effective_inventory(
                staging_root,
                &path,
                ManifestEntryKind::File,
                identity,
                len,
                Some(&actual_sha256),
                manifest,
                local_inventory,
                local_evidenced,
            ) {
                return false;
            }
            plan.files.push(AuditedStagingFile {
                path,
                identity,
                expected_len: len,
                is_symlink: false,
                expected_sha256: actual_sha256,
            });
            continue;
        }
        return false;
    }
    true
}

/// 严格按两遍式“全量复核 + 句柄锚定受约束删除”执行暂存目录回收（兼容原签名包装器）
#[cfg(test)]
pub(super) fn safe_remove_audited_staging_tree_sync(
    ctx: &CloneStagingContext,
    plan: AuditedStagingDeletePlan,
) -> CloneCleanupStatus {
    safe_remove_audited_staging_tree_with_hook_sync(ctx, plan, None, None)
}

/// 严格按两遍式“全量复核 + 句柄锚定受约束删除”执行暂存目录回收（零 `remove_dir_all`，贯穿身份与内容约束至实际删除，RES-R2-P0-03 / NARROW-P0-06）：
/// - 第一遍：打开并持有 `staging_dir` 与全部待删子目录的 `PinnedDirectoryHandle`，核对每个目录无计划外子项，并锚定父目录句柄逐一复核每个文件的节点身份、硬链接数、长度与完整 SHA-256；任一条目漂移在删除任何文件前整体返回 `RetainedUncertain`；
/// - 第二遍：所有普通文件、多硬链接 `.git/objects` 文件、工作树符号链接及归属标记全部通过 `PinnedDirectoryHandle::unlink_verified_child_entry_nofollow_with_barrier` 携带必选 `FileIdentity` 与内容核验回调执行对象绑定删除，不能可靠确认时返回 `RetainedUncertain`。
pub(super) fn safe_remove_audited_staging_tree_with_hook_sync(
    ctx: &CloneStagingContext,
    mut plan: AuditedStagingDeletePlan,
    before_each_unlink_hook: Option<&(dyn Fn(&Path) + Send + Sync)>,
    inside_platform_unlink_before_commit_hook: Option<&(dyn Fn(&Path) + Send + Sync)>,
) -> CloneCleanupStatus {
    if !verify_clone_staging_ownership_sync(ctx) {
        return CloneCleanupStatus::RetainedUncertain;
    }

    let Ok(staging_pin) = platform::open_pinned_directory_nofollow(&ctx.staging_dir) else {
        return CloneCleanupStatus::RetainedUncertain;
    };
    if staging_pin.identity() != ctx.staging_identity {
        return CloneCleanupStatus::RetainedUncertain;
    }
    // 通过已钉住 staging_dir 句柄核对归属标记
    let Ok(Some((marker_info, mut marker_file))) =
        staging_pin.open_child_regular_file_nofollow(CLONE_OWNER_MARKER_FILE, false)
    else {
        return CloneCleanupStatus::RetainedUncertain;
    };
    let mut marker_disk = Vec::new();
    if marker_info.identity != ctx.marker_identity
        || marker_info.nlink != 1
        || marker_file.read_to_end(&mut marker_disk).is_err()
        || marker_disk != ctx.marker_bytes
    {
        return CloneCleanupStatus::RetainedUncertain;
    }
    drop(marker_file);

    // 1. 第一遍：打开并钉住全部待删目录句柄，收集每个目录的预期子项名集合
    let mut pinned_dirs: HashMap<PathBuf, platform::PinnedDirectoryHandle> = HashMap::new();
    pinned_dirs.insert(ctx.staging_dir.clone(), staging_pin);
    let mut expected_children_by_dir: HashMap<PathBuf, HashSet<OsString>> = HashMap::new();
    expected_children_by_dir
        .entry(ctx.staging_dir.clone())
        .or_default()
        .insert(OsString::from(CLONE_OWNER_MARKER_FILE));

    for dir in &plan.dirs {
        let Some(parent_path) = dir.path.parent() else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let Some(dir_name) = dir.path.file_name() else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let Ok(dir_pin) = platform::open_pinned_directory_nofollow(&dir.path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        if dir_pin.identity() != dir.identity {
            return CloneCleanupStatus::RetainedUncertain;
        }
        expected_children_by_dir
            .entry(parent_path.to_path_buf())
            .or_default()
            .insert(dir_name.to_os_string());
        expected_children_by_dir
            .entry(dir.path.clone())
            .or_default();
        pinned_dirs.insert(dir.path.clone(), dir_pin);
    }

    let staging_git_objects_dir = ctx.clone_work_dir.join(".git").join("objects");
    struct VerifiedUnlinkOp {
        parent_path: PathBuf,
        full_path: PathBuf,
        file_name: OsString,
        identity: platform::FileIdentity,
        is_symlink: bool,
        max_nlink: u64,
        expected_len: u64,
        expected_sha256: String,
    }
    let mut verified_file_ops: Vec<VerifiedUnlinkOp> = Vec::with_capacity(plan.files.len());

    // 在删除任意文件之前，逐一通过父目录钉住句柄复核计划内全部文件的身份、硬链接数与完整 SHA-256
    for file in &plan.files {
        let Some(parent_path) = file.path.parent() else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let Some(file_name) = file.path.file_name() else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let Some(parent_pin) = pinned_dirs.get(parent_path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        expected_children_by_dir
            .entry(parent_path.to_path_buf())
            .or_default()
            .insert(file_name.to_os_string());

        let is_git_object_file = file.path.strip_prefix(&staging_git_objects_dir).is_ok();
        if file.is_symlink {
            let Ok(meta) = fs::symlink_metadata(&file.path) else {
                return CloneCleanupStatus::RetainedUncertain;
            };
            if !meta.file_type().is_symlink()
                || platform::symlink_file_identity(&file.path).ok() != Some(file.identity)
            {
                return CloneCleanupStatus::RetainedUncertain;
            }
            let Ok(target) = fs::read_link(&file.path) else {
                return CloneCleanupStatus::RetainedUncertain;
            };
            let actual_sha256 = sha256_bytes_hex(target.as_os_str().as_encoded_bytes());
            if actual_sha256 != file.expected_sha256 {
                return CloneCleanupStatus::RetainedUncertain;
            }
            verified_file_ops.push(VerifiedUnlinkOp {
                parent_path: parent_path.to_path_buf(),
                full_path: file.path.clone(),
                file_name: file_name.to_os_string(),
                identity: file.identity,
                is_symlink: true,
                max_nlink: 1,
                expected_len: file.expected_len,
                expected_sha256: file.expected_sha256.clone(),
            });
        } else {
            let Ok(Some((reg_info, mut open_file))) =
                parent_pin.open_child_regular_file_nofollow_os(file_name, false)
            else {
                return CloneCleanupStatus::RetainedUncertain;
            };
            if reg_info.identity != file.identity || (!is_git_object_file && reg_info.nlink > 1) {
                return CloneCleanupStatus::RetainedUncertain;
            }
            let Ok(meta) = open_file.metadata() else {
                return CloneCleanupStatus::RetainedUncertain;
            };
            if !meta.is_file() || meta.len() != file.expected_len {
                return CloneCleanupStatus::RetainedUncertain;
            }
            if !stream_file_matches_sha256_sync(
                &mut open_file,
                file.expected_len,
                &file.expected_sha256,
            )
            .unwrap_or(false)
            {
                return CloneCleanupStatus::RetainedUncertain;
            }
            verified_file_ops.push(VerifiedUnlinkOp {
                parent_path: parent_path.to_path_buf(),
                full_path: file.path.clone(),
                file_name: file_name.to_os_string(),
                identity: file.identity,
                is_symlink: false,
                max_nlink: if is_git_object_file {
                    reg_info.nlink
                } else {
                    1
                },
                expected_len: file.expected_len,
                expected_sha256: file.expected_sha256.clone(),
            });
        }
    }

    // 确认所有已钉住目录内不存在任何计划外新增条目（全量复核通过后才进入删除）
    for (dir_path, expected_names) in &expected_children_by_dir {
        let Ok(entries) = fs::read_dir(dir_path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        for entry_res in entries {
            let Ok(entry) = entry_res else {
                return CloneCleanupStatus::RetainedUncertain;
            };
            if !expected_names.contains(&entry.file_name()) {
                return CloneCleanupStatus::RetainedUncertain;
            }
        }
    }

    // 2. 第二遍：全量复核全部通过后，严格基于已持有的 `PinnedDirectoryHandle` 执行对象身份与内容双约束删除
    for op in verified_file_ops {
        if let Some(hook) = before_each_unlink_hook {
            hook(&op.full_path);
        }
        let Some(parent_pin) = pinned_dirs.get(&op.parent_path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let expected_sha_file = op.expected_sha256.clone();
        let expected_sha_link = op.expected_sha256;
        let expected_len = op.expected_len;
        let full_path_for_commit = op.full_path.clone();
        if let Err(err) = parent_pin.unlink_verified_child_entry_nofollow_with_barrier(
            &op.file_name,
            op.identity,
            op.is_symlink,
            op.max_nlink,
            expected_len,
            |file| stream_file_matches_sha256_sync(file, expected_len, &expected_sha_file),
            |target_bytes| sha256_bytes_hex(target_bytes) == expected_sha_link,
            || {
                if let Some(hook) = inside_platform_unlink_before_commit_hook {
                    hook(&full_path_for_commit);
                }
            },
        ) {
            if err.kind() == ErrorKind::InvalidInput {
                return CloneCleanupStatus::RetainedUncertain;
            }
            return CloneCleanupStatus::CleanupFailed;
        }
    }

    plan.dirs.sort_by_key(|d| std::cmp::Reverse(d.depth));
    for dir in &plan.dirs {
        // 先释放待删子目录自身句柄（Windows 需要先关闭子目录句柄再删除）
        pinned_dirs.remove(&dir.path);
        let Some(parent_path) = dir.path.parent() else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let Some(dir_name) = dir.path.file_name() else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        let Some(parent_pin) = pinned_dirs.get(parent_path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        match parent_pin.rmdir_child_dir_nofollow(dir_name, dir.identity) {
            Ok(()) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::DirectoryNotEmpty | ErrorKind::InvalidInput
                ) =>
            {
                return CloneCleanupStatus::RetainedUncertain;
            }
            Err(_) => return CloneCleanupStatus::CleanupFailed,
        }
    }

    let Some(staging_pin) = pinned_dirs.remove(&ctx.staging_dir) else {
        return CloneCleanupStatus::RetainedUncertain;
    };
    if !verify_clone_staging_ownership_sync(ctx) {
        return CloneCleanupStatus::RetainedUncertain;
    }
    let expected_marker_bytes = ctx.marker_bytes.clone();
    let marker_path_for_commit = ctx.staging_dir.join(CLONE_OWNER_MARKER_FILE);
    if let Err(err) = staging_pin.unlink_verified_child_entry_nofollow_with_barrier(
        OsStr::new(CLONE_OWNER_MARKER_FILE),
        ctx.marker_identity,
        false,
        1,
        ctx.marker_bytes.len() as u64,
        |file| {
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)?;
            Ok(buf == expected_marker_bytes)
        },
        |_| false,
        || {
            if let Some(hook) = inside_platform_unlink_before_commit_hook {
                hook(&marker_path_for_commit);
            }
        },
    ) {
        if err.kind() == ErrorKind::InvalidInput {
            return CloneCleanupStatus::RetainedUncertain;
        }
        return CloneCleanupStatus::CleanupFailed;
    }
    drop(staging_pin);

    let Some(staging_leaf) = ctx.staging_dir.file_name() else {
        return CloneCleanupStatus::RetainedUncertain;
    };
    let Ok(parent_pin) = platform::open_pinned_directory_nofollow(&ctx.canonical_parent) else {
        return CloneCleanupStatus::RetainedUncertain;
    };
    match parent_pin.rmdir_child_dir_nofollow(staging_leaf, ctx.staging_identity) {
        Ok(()) if fs::symlink_metadata(&ctx.staging_dir).is_err() => CloneCleanupStatus::Cleaned,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::DirectoryNotEmpty | ErrorKind::InvalidInput
            ) =>
        {
            CloneCleanupStatus::RetainedUncertain
        }
        _ => CloneCleanupStatus::CleanupFailed,
    }
}
