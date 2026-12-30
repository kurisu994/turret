//! 已追踪图片双侧读取与模式判断。

use super::{
    read_git_blob_image_source_required, read_head_tree_entries, read_worktree_image_source,
    validate_repo_path_syntax, FixedIndexSnapshot, GitRepoBinding, RawDiffBasis, RawImageSource,
    TrackedRawDiffEntry, ValidatedRepoPath,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::AppError;
use crate::ipc::FileChangeStatus;
use crate::ipc::FileStatusEntry;
use crate::ipc::HeadKind;
use crate::ipc::RepoSnapshot;

/// 读取已跟踪图片双侧来源所需的上下文参数（P1-10 / P1-R4-08：携带无损 `--raw -z` 记录与取消令牌）
pub(super) struct TrackedImageReadCtx<'a> {
    pub(super) runner: &'a ProcessRunner,
    pub(super) binding: &'a GitRepoBinding,
    pub(super) snapshot: &'a RepoSnapshot,
    pub(super) fixed: &'a FixedIndexSnapshot,
    pub(super) validated: &'a ValidatedRepoPath,
    pub(super) canonical_repo_path: &'a str,
    pub(super) snapshot_entry: Option<&'a FileStatusEntry>,
    pub(super) raw_entry: Option<&'a TrackedRawDiffEntry>,
    pub(super) basis: RawDiffBasis,
    pub(super) cancel: Option<&'a CancellationToken>,
}

pub(super) fn is_regular_git_mode_str(mode: Option<&str>) -> bool {
    matches!(mode.map(str::trim), Some("100644" | "100755"))
}

/// 按当前基准（Staged: HEAD→Index；Unstaged: Index→Working Tree）纯只读加载双侧图片数据：
/// - P1-10：全链路使用无损 `canonical_repo_path` 与 `--raw -z` 原始 OID/字节路径；
/// - P1-11：严格区分树条目不存在（`Ok(None)`）与已知对象读取失败（返回明确 `AppError::git_error`）。
pub(super) async fn read_tracked_image_sides(
    ctx: &TrackedImageReadCtx<'_>,
) -> Result<(Option<RawImageSource>, Option<RawImageSource>), AppError> {
    let index_stage0 = ctx
        .fixed
        .entries
        .iter()
        .find(|entry| entry.stage == 0 && entry.repo_path == ctx.canonical_repo_path);

    match ctx.basis {
        RawDiffBasis::Staged => {
            let old_source = if ctx.snapshot.head_kind == HeadKind::Unborn {
                None
            } else if let Some(raw_entry) = ctx.raw_entry {
                if raw_entry.status_code == b'A' {
                    None
                } else if let Some(old_oid) = raw_entry.old_oid.as_deref() {
                    if is_regular_git_mode_str(raw_entry.old_mode.as_deref()) {
                        Some(
                            read_git_blob_image_source_required(
                                ctx.runner,
                                ctx.binding,
                                old_oid,
                                "old",
                                ctx.cancel,
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else if let Some(head_oid) = ctx.snapshot.head_oid.as_deref() {
                let old_encoded_path = ctx
                    .snapshot_entry
                    .filter(|e| {
                        matches!(
                            e.index_status,
                            FileChangeStatus::Renamed | FileChangeStatus::Copied
                        )
                    })
                    .and_then(|e| e.old_path.as_deref())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| ctx.canonical_repo_path.to_string());

                let old_path_spec = validate_repo_path_syntax(&old_encoded_path)
                    .ok()
                    .map(|(_, rel)| rel.into_os_string())
                    .unwrap_or_else(|| ctx.validated.os_path_spec.clone());

                let tree_entries = read_head_tree_entries(
                    ctx.runner,
                    ctx.binding,
                    head_oid,
                    Some(old_path_spec.as_os_str()),
                    ctx.cancel,
                )
                .await?;
                if let Some(entry) = tree_entries.get(&old_encoded_path) {
                    if matches!(entry.mode, 0o100644 | 0o100755) {
                        Some(
                            read_git_blob_image_source_required(
                                ctx.runner,
                                ctx.binding,
                                &entry.oid,
                                "old",
                                ctx.cancel,
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let new_source = if let Some(raw_entry) = ctx.raw_entry {
                if raw_entry.status_code == b'D' {
                    None
                } else if let Some(new_oid) = raw_entry.new_oid.as_deref() {
                    if is_regular_git_mode_str(raw_entry.new_mode.as_deref()) {
                        Some(
                            read_git_blob_image_source_required(
                                ctx.runner,
                                ctx.binding,
                                new_oid,
                                "new",
                                ctx.cancel,
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                match index_stage0 {
                    Some(entry) if matches!(entry.mode, 0o100644 | 0o100755) => Some(
                        read_git_blob_image_source_required(
                            ctx.runner,
                            ctx.binding,
                            &entry.blob_oid,
                            "new",
                            ctx.cancel,
                        )
                        .await?,
                    ),
                    _ => None,
                }
            };

            Ok((old_source, new_source))
        }
        RawDiffBasis::Unstaged => {
            let old_source = match index_stage0 {
                Some(entry) if matches!(entry.mode, 0o100644 | 0o100755) => Some(
                    read_git_blob_image_source_required(
                        ctx.runner,
                        ctx.binding,
                        &entry.blob_oid,
                        "old",
                        ctx.cancel,
                    )
                    .await?,
                ),
                _ => match ctx.raw_entry {
                    Some(raw_entry)
                        if raw_entry.status_code != b'A'
                            && is_regular_git_mode_str(raw_entry.old_mode.as_deref()) =>
                    {
                        if let Some(old_oid) = raw_entry.old_oid.as_deref() {
                            Some(
                                read_git_blob_image_source_required(
                                    ctx.runner,
                                    ctx.binding,
                                    old_oid,
                                    "old",
                                    ctx.cancel,
                                )
                                .await?,
                            )
                        } else {
                            None
                        }
                    }
                    _ => None,
                },
            };

            let wt_owned = ctx.binding.worktree_root.clone();
            let rel_owned = ctx.validated.rel_path.clone();
            let cancel_owned = ctx.cancel.cloned();
            let wt_source = tokio::task::spawn_blocking(move || {
                read_worktree_image_source(&wt_owned, &rel_owned, cancel_owned.as_ref())
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining worktree image read task: {err}"))
            })??;
            let new_source = wt_source.map(|(_, src)| src);

            Ok((old_source, new_source))
        }
    }
}

// ============================================================================
// 11A.2：只读引用树、稳定游标提交历史、提交详情、Commit Diff 与 Amend 基线
// ============================================================================
