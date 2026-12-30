//! 固定快照暂存/工作区 Diff 重建。

use super::{
    build_deleted_bytes_diff, build_fixed_pair_diff, check_cancelled, contains_subslice,
    decode_repo_path_bytes, diff_two_byte_slices_with_git_no_index, encode_repo_path_bytes,
    format_git_diff_path, read_git_blob_by_oid_for_fixed_snapshot, read_git_blob_prefix_if_small,
    read_head_tree_entries, read_untracked_file_raw_diff, read_worktree_file_for_diff, short_oid,
    FixedIndexEntry, FixedIndexSnapshot, GitRepoBinding, RawDiffBasis, RawDiffFallback,
    RawDiffOutput, TreeBlobEntry, ValidatedRepoPath, WorktreeFileForDiff, LFS_HEAD_PEEK_BYTES,
    LFS_POINTER_VERSION_PREFIX,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::AppError;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

/// 基于固定快照的不可变 `head_oid` 树对象与 `fixed.entries` 重构 Staged Diff（绝不读取已变动的新 Index）
pub(super) async fn reconstruct_fixed_staged_diff(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    fixed: &FixedIndexSnapshot,
    repo_path: Option<&str>,
    validated: Option<&ValidatedRepoPath>,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot staged diff cancelled")?;

    // 按 stage 收集固定 Index 条目映射
    let mut fixed_stage0: BTreeMap<String, &FixedIndexEntry> = BTreeMap::new();
    let mut conflicted_paths: BTreeSet<String> = BTreeSet::new();
    for entry in &fixed.entries {
        if entry.stage == 0 {
            fixed_stage0.insert(entry.repo_path.clone(), entry);
        } else {
            conflicted_paths.insert(entry.repo_path.clone());
        }
    }

    let mut raw_bytes = Vec::new();
    let mut detected_lfs_pointer = false;

    if let Some(valid_target) = validated {
        let canonical_key = encode_repo_path_bytes(&valid_target.raw_bytes);
        if conflicted_paths.contains(&canonical_key) && !fixed_stage0.contains_key(&canonical_key) {
            return Err(AppError::stale_state(
                format!(
                    "Path '{canonical_key}' was unmerged in fixed snapshot '{}' and cannot produce a clean staged diff after index mutation",
                    fixed.snapshot_id
                ),
                None,
                None,
                None,
            ));
        }

        let head_entry = match fixed.head_oid.as_deref() {
            Some(head_oid) => {
                let tree_map = read_head_tree_entries(
                    runner,
                    binding,
                    head_oid,
                    Some(valid_target.os_path_spec.as_os_str()),
                    cancel,
                )
                .await?;
                tree_map.get(&canonical_key).cloned()
            }
            None => None,
        };
        let index_entry = fixed_stage0.get(&canonical_key).map(|e| TreeBlobEntry {
            mode: e.mode,
            oid: e.blob_oid.clone(),
        });

        if head_entry != index_entry {
            let (chunk, is_lfs) = build_fixed_pair_diff(
                runner,
                binding,
                &valid_target.raw_bytes,
                head_entry.as_ref(),
                index_entry.as_ref(),
                cancel,
            )
            .await?;
            raw_bytes.extend_from_slice(&chunk);
            detected_lfs_pointer |= is_lfs;
        } else if let Some(idx_blob) = index_entry.as_ref() {
            if idx_blob.mode != 0o160000 {
                if let Some(head_peek) =
                    read_git_blob_prefix_if_small(runner, binding, &idx_blob.oid, cancel).await?
                {
                    detected_lfs_pointer |=
                        contains_subslice(&head_peek, LFS_POINTER_VERSION_PREFIX);
                }
            }
        }
    } else {
        let head_tree = match fixed.head_oid.as_deref() {
            Some(head_oid) => {
                read_head_tree_entries(runner, binding, head_oid, None, cancel).await?
            }
            None => BTreeMap::new(),
        };

        let mut all_paths: BTreeSet<String> = head_tree.keys().cloned().collect();
        for key in fixed_stage0.keys() {
            all_paths.insert(key.clone());
        }

        for path_key in all_paths {
            check_cancelled(cancel, "Fixed snapshot staged diff cancelled")?;
            // 跳过原固定快照中处于未合并冲突态且无 stage 0 的路径，避免误生成虚假删除 diff
            if conflicted_paths.contains(&path_key) && !fixed_stage0.contains_key(&path_key) {
                continue;
            }
            let head_entry = head_tree.get(&path_key);
            let index_entry = fixed_stage0.get(&path_key).map(|e| TreeBlobEntry {
                mode: e.mode,
                oid: e.blob_oid.clone(),
            });
            if head_entry == index_entry.as_ref() {
                continue;
            }
            let raw_path_bytes = decode_repo_path_bytes(&path_key)?;
            let (chunk, is_lfs) = build_fixed_pair_diff(
                runner,
                binding,
                &raw_path_bytes,
                head_entry,
                index_entry.as_ref(),
                cancel,
            )
            .await?;
            raw_bytes.extend_from_slice(&chunk);
            detected_lfs_pointer |= is_lfs;
        }
    }

    if !detected_lfs_pointer && contains_subslice(&raw_bytes, LFS_POINTER_VERSION_PREFIX) {
        detected_lfs_pointer = true;
    }

    Ok(RawDiffOutput {
        basis: RawDiffBasis::Staged,
        repo_path: repo_path.map(ToString::to_string),
        raw_bytes,
        fallback: RawDiffFallback {
            used_filter_fallback: false,
            detected_lfs_pointer,
            detected_attributes_filters: Vec::new(),
            reason: None,
        },
    })
}

/// 外部改写 Index 后，单路径 Unstaged Diff 基于固定快照 `fixed.entries` 中的 `blob_oid` 与当前工作区文件只读对比
pub(super) async fn reconstruct_fixed_single_unstaged_diff(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    fixed: &FixedIndexSnapshot,
    repo_path: &str,
    valid_target: &ValidatedRepoPath,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot unstaged diff cancelled")?;

    let canonical_key = encode_repo_path_bytes(&valid_target.raw_bytes);
    let stage0_entry = fixed
        .entries
        .iter()
        .find(|e| e.stage == 0 && e.repo_path == canonical_key);
    let has_conflict_stage = fixed
        .entries
        .iter()
        .any(|e| e.stage != 0 && e.repo_path == canonical_key);

    if stage0_entry.is_none() && has_conflict_stage {
        return Err(AppError::stale_state(
            format!(
                "Path '{canonical_key}' was unmerged in fixed snapshot '{}' and index has changed",
                fixed.snapshot_id
            ),
            None,
            None,
            None,
        ));
    }

    // 若原固定快照中该路径未在 Index 中跟踪，则走安全未跟踪文件只读 Diff
    let Some(entry) = stage0_entry else {
        return read_untracked_file_raw_diff(
            runner,
            paths,
            binding,
            repo_path,
            valid_target,
            cancel,
        )
        .await;
    };

    if entry.mode == 0o160000 {
        return Err(AppError::stale_state(
            format!(
                "Gitlink path '{canonical_key}' cannot be diffed against worktree after index mutation in fixed snapshot '{}'",
                fixed.snapshot_id
            ),
            None,
            None,
            None,
        ));
    }

    let left_bytes =
        read_git_blob_by_oid_for_fixed_snapshot(runner, binding, &entry.blob_oid, cancel).await?;

    let wt_root_owned = binding.worktree_root.clone();
    let rel_owned = valid_target.rel_path.clone();
    let cancel_owned = cancel.cloned();
    let wt_state = tokio::task::spawn_blocking(move || {
        read_worktree_file_for_diff(&wt_root_owned, &rel_owned, cancel_owned.as_ref())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining worktree file read task: {err}"))
    })??;

    let display_path = format_git_diff_path(&valid_target.raw_bytes);
    let left_short = short_oid(&entry.blob_oid);

    let (raw_bytes, detected_lfs_pointer) = match wt_state {
        WorktreeFileForDiff::Missing => {
            let diff = build_deleted_bytes_diff(&display_path, entry.mode, left_short, &left_bytes);
            let lfs = contains_subslice(&diff, LFS_POINTER_VERSION_PREFIX);
            (diff, lfs)
        }
        WorktreeFileForDiff::Regular { mode, bytes } => {
            let lfs_in_wt = contains_subslice(
                &bytes[..bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            );
            let diff = if left_bytes == bytes {
                if entry.mode == mode {
                    Vec::new()
                } else {
                    format!(
                        "diff --git a/{display_path} b/{display_path}\nold mode {:06o}\nnew mode {:06o}\n",
                        entry.mode, mode
                    )
                    .into_bytes()
                }
            } else {
                diff_two_byte_slices_with_git_no_index(
                    runner,
                    &display_path,
                    entry.mode,
                    left_short,
                    &left_bytes,
                    mode,
                    "0000000",
                    &bytes,
                    cancel,
                )
                .await?
            };
            let lfs = lfs_in_wt || contains_subslice(&diff, LFS_POINTER_VERSION_PREFIX);
            (diff, lfs)
        }
    };

    Ok(RawDiffOutput {
        basis: RawDiffBasis::Unstaged,
        repo_path: Some(repo_path.to_string()),
        raw_bytes,
        fallback: RawDiffFallback {
            used_filter_fallback: false,
            detected_lfs_pointer,
            detected_attributes_filters: Vec::new(),
            reason: None,
        },
    })
}
