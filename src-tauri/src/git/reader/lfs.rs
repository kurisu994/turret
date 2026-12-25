//! Git LFS 指针探测与文本字节辅助。

use super::{
    parse_ls_files_stage_z, read_git_blob_prefix_if_small, read_regular_file_bounded_within_root,
    run_readonly_git, GitRepoBinding, RawDiffBasis, ValidatedRepoPath, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use std::ffi::OsString;

/// Git LFS 指针规范第一行魔数标识与规范最大体积（1024 字节）
pub(super) const LFS_POINTER_VERSION_PREFIX: &[u8] = b"version https://git-lfs.github.com/spec/v1";

pub(super) const MAX_LFS_POINTER_BYTES: u64 = 1_024;

pub(super) const LFS_HEAD_PEEK_BYTES: usize = 512;

/// 按 Staged / Unstaged 严格分离的 LFS 指针检测：
/// - Staged：仅检查 diff 字节与 Index blob 内容（绝不读取工作区文件头！）
/// - Unstaged：检查 diff 字节与受边界保护的工作区普通文件头
pub(super) async fn detect_lfs_pointer_for_basis(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    basis: RawDiffBasis,
    diff_bytes: &[u8],
    validated: Option<&ValidatedRepoPath>,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    if contains_subslice(diff_bytes, LFS_POINTER_VERSION_PREFIX) {
        return Ok(true);
    }

    let Some(target) = validated else {
        return Ok(false);
    };

    match basis {
        RawDiffBasis::Staged => {
            // Staged 严禁碰工作区：仅通过 Index 条目读取对应 blob 头部（<= 1024 字节）
            let ls_args = [
                OsString::from("ls-files"),
                OsString::from("-s"),
                OsString::from("-z"),
                OsString::from("--"),
                target.os_path_spec.clone(),
            ];
            let ls_out =
                run_readonly_git(runner, binding, &[], &ls_args, cancel, READONLY_GIT_TIMEOUT)
                    .await?;
            if ls_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "Staged LFS pointer check cancelled",
                    None,
                    None,
                ));
            }
            if !ls_out.success {
                return Ok(false);
            }
            let entries = parse_ls_files_stage_z(&ls_out.stdout)?;
            let Some(stage0) = entries.into_iter().find(|e| e.stage == 0) else {
                return Ok(false);
            };
            if stage0.mode == 0o160000 {
                return Ok(false);
            }
            let Some(blob_head) =
                read_git_blob_prefix_if_small(runner, binding, &stage0.blob_oid, cancel).await?
            else {
                return Ok(false);
            };
            let peek_len = blob_head.len().min(LFS_HEAD_PEEK_BYTES);
            Ok(contains_subslice(
                &blob_head[..peek_len],
                LFS_POINTER_VERSION_PREFIX,
            ))
        }
        RawDiffBasis::Unstaged => {
            let wt_root = binding.worktree_root.clone();
            let rel = target.rel_path.clone();
            tokio::task::spawn_blocking(move || {
                let candidate = wt_root.join(&rel);
                let Some(head_bytes) = read_regular_file_bounded_within_root(
                    &candidate,
                    &wt_root,
                    MAX_LFS_POINTER_BYTES,
                ) else {
                    return false;
                };
                let peek_len = head_bytes.len().min(LFS_HEAD_PEEK_BYTES * 2);
                contains_subslice(&head_bytes[..peek_len], LFS_POINTER_VERSION_PREFIX)
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining worktree LFS check: {err}"))
            })
        }
    }
}

pub(super) fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub(super) fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}
