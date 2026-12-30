//! 实时 Diff 源锚点与暂存条目一致性探测。

use super::{
    compute_index_fingerprint, lookup_diff_verified_worktree_target_fp,
    lookup_scan_worktree_target_fp, make_stale_state_error, parse_ls_files_stage_z,
    probe_head_state_readonly, probe_worktree_target_fingerprint_cancellable,
    run_readonly_git_checked, verify_live_repo_paths_match_handle_async,
    verify_live_repo_paths_match_handle_sync, FixedIndexSnapshot, GitRepoBinding,
    LiveDiffSourceAnchor, LiveDiffTargetAnchor, PostReadHook, RawDiffBasis, StagedIndexEntrySig,
    ValidatedRepoPath, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::AppError;
use crate::ipc::RepoSnapshot;
use crate::repo_manager::RepoHandle;
use std::ffi::OsStr;
use std::ffi::OsString;

pub(super) fn expected_staged_index_entries(
    fixed: &FixedIndexSnapshot,
    canonical_repo_path: &str,
) -> Vec<StagedIndexEntrySig> {
    let mut sigs: Vec<StagedIndexEntrySig> = fixed
        .entries
        .iter()
        .filter(|entry| entry.repo_path == canonical_repo_path)
        .map(|entry| StagedIndexEntrySig {
            stage: entry.stage,
            mode: entry.mode,
            blob_oid: entry.blob_oid.clone(),
        })
        .collect();
    sigs.sort();
    sigs
}

/// 纯只读读取指定路径在实时 `.git/index` 中的规范条目签名（stage、mode 与 blob OID，贯穿取消令牌）
pub(super) async fn probe_live_staged_index_entries(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    path_spec: &OsStr,
    canonical_repo_path: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<StagedIndexEntrySig>, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("-s"),
        OsString::from("-z"),
        OsString::from("--"),
        path_spec.to_os_string(),
    ];
    let output = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "Staged index blob OID verification cancelled",
    )
    .await?;
    if !output.success {
        return Err(output.to_git_error(
            &format!(
                "git ls-files -s -z failed while verifying staged target in {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    let parsed = parse_ls_files_stage_z(&output.stdout)?;
    let mut sigs: Vec<StagedIndexEntrySig> = parsed
        .into_iter()
        .filter(|entry| entry.repo_path == canonical_repo_path)
        .map(|entry| StagedIndexEntrySig {
            stage: entry.stage,
            mode: entry.mode,
            blob_oid: entry.blob_oid,
        })
        .collect();
    sigs.sort();
    Ok(sigs)
}

/// 实时来源一致性探针上下文
pub(super) struct LiveAnchorProbeCtx<'a> {
    pub(super) handle: &'a RepoHandle,
    pub(super) runner: &'a ProcessRunner,
    pub(super) snapshot: &'a RepoSnapshot,
    pub(super) fixed: &'a FixedIndexSnapshot,
    pub(super) validated: &'a ValidatedRepoPath,
    pub(super) canonical_repo_path: &'a str,
    pub(super) basis: RawDiffBasis,
    pub(super) cancel: Option<&'a CancellationToken>,
}

/// 实时重验规范 git_dir、HEAD 指向、`.git/index` 指纹及目标文件来源（Unstaged 工作区 mtime+len+内容摘要 / Staged Index blob OID）
pub(super) async fn probe_and_verify_live_source_anchor(
    ctx: &LiveAnchorProbeCtx<'_>,
) -> Result<(state::RepoGitPaths, LiveDiffSourceAnchor), AppError> {
    probe_and_verify_live_source_anchor_internal(ctx, None).await
}

pub(super) async fn probe_and_verify_live_source_anchor_internal(
    ctx: &LiveAnchorProbeCtx<'_>,
    after_async_reads_hook: Option<PostReadHook>,
) -> Result<(state::RepoGitPaths, LiveDiffSourceAnchor), AppError> {
    let expected_wt = ctx.handle.worktree_root().to_path_buf();
    let expected_git = ctx.handle.git_dir().to_path_buf();
    let expected_common = ctx.handle.common_dir().to_path_buf();
    let expected_linked = ctx.handle.is_linked_worktree();
    let repo_id = ctx.snapshot.repo_id.clone();
    let versions = ctx.handle.current_versions();
    let rel_for_wt = ctx.validated.rel_path.clone();
    let is_unstaged = ctx.basis == RawDiffBasis::Unstaged;
    let cancel_owned = ctx.cancel.cloned();

    let (live_paths, canon_wt, canon_git, canon_common, live_index_fp, live_wt_fp) =
        tokio::task::spawn_blocking(move || {
            let (paths, canon_wt, canon_git, canon_common) =
                verify_live_repo_paths_match_handle_sync(
                    &expected_wt,
                    &expected_git,
                    &expected_common,
                    expected_linked,
                    &repo_id,
                    versions,
                )?;
            let index_fp = compute_index_fingerprint(&canon_git).map_err(|err| {
                AppError::stale_state(
                    format!(
                        "Git index became unreadable while reading diff for '{}': {}",
                        repo_id, err.message
                    ),
                    None,
                    None,
                    None,
                )
                .with_latest_versions(Some(versions.0), Some(versions.1))
            })?;
            let wt_fp = if is_unstaged {
                Some(probe_worktree_target_fingerprint_cancellable(
                    &canon_wt,
                    &rel_for_wt,
                    cancel_owned.as_ref(),
                )?)
            } else {
                None
            };
            Ok::<_, AppError>((paths, canon_wt, canon_git, canon_common, index_fp, wt_fp))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining live diff source consistency probe: {err}"
            ))
        })??;

    // 构造已核验的实时规范仓库绑定，确保后续只读 Git 子进程显式锁定 GIT_DIR / GIT_WORK_TREE
    let live_binding = GitRepoBinding {
        worktree_root: canon_wt.clone(),
        git_dir: canon_git.clone(),
        common_dir: canon_common.clone(),
        is_linked_worktree: live_paths.is_linked_worktree,
    };

    // 校验实时 `.git/index` 内容指纹是否仍与当前快照固定 Index 一致
    if !live_index_fp.content_equals(&ctx.fixed.index_fingerprint) {
        return Err(make_stale_state_error(
            ctx.handle,
            format!(
                "Git index changed externally while reading diff for '{}'; refresh repository snapshot before retrying",
                ctx.canonical_repo_path
            ),
        ));
    }

    // 校验实时 HEAD 指向（kind / branch / oid）是否仍与当前快照一致
    let (live_head_kind, live_head_branch, live_head_oid) =
        match probe_head_state_readonly(ctx.runner, &live_paths, &live_binding, ctx.cancel).await {
            Ok(head) => head,
            Err(err) if err.code == crate::ipc::AppErrorCode::Cancelled => return Err(err),
            Err(err) => {
                return Err(make_stale_state_error(
                    ctx.handle,
                    format!(
                    "Repository HEAD became unreadable or drifted while reading diff for '{}': {}",
                    ctx.canonical_repo_path, err.message
                ),
                ));
            }
        };
    if live_head_kind != ctx.snapshot.head_kind
        || live_head_branch != ctx.snapshot.head_branch
        || live_head_oid != ctx.snapshot.head_oid
    {
        return Err(make_stale_state_error(
            ctx.handle,
            format!(
                "Repository HEAD changed externally while reading diff for '{}'; refresh repository snapshot before retrying",
                ctx.canonical_repo_path
            ),
        ));
    }

    let target = match ctx.basis {
        RawDiffBasis::Staged => {
            let expected_sigs = expected_staged_index_entries(ctx.fixed, ctx.canonical_repo_path);
            let live_sigs = match probe_live_staged_index_entries(
                ctx.runner,
                &live_binding,
                &ctx.validated.os_path_spec,
                ctx.canonical_repo_path,
                ctx.cancel,
            )
            .await
            {
                Ok(sigs) => sigs,
                Err(err) => {
                    if err.code == crate::ipc::AppErrorCode::Cancelled {
                        return Err(err);
                    }
                    verify_live_repo_paths_match_handle_async(ctx.handle, &ctx.snapshot.repo_id)
                        .await?;
                    return Err(err);
                }
            };
            if live_sigs != expected_sigs {
                return Err(make_stale_state_error(
                    ctx.handle,
                    format!(
                        "Staged index blob OID changed externally for '{}'; refresh repository snapshot before retrying",
                        ctx.canonical_repo_path
                    ),
                ));
            }
            LiveDiffTargetAnchor::Staged(live_sigs)
        }
        RawDiffBasis::Unstaged => {
            let wt_fp = live_wt_fp.expect("Unstaged probe always populates worktree fingerprint");
            let known_baseline_fp = lookup_scan_worktree_target_fp(
                ctx.snapshot,
                ctx.fixed,
                &canon_wt,
                &canon_git,
                ctx.canonical_repo_path,
            )
            .or_else(|| {
                lookup_diff_verified_worktree_target_fp(
                    ctx.snapshot,
                    ctx.fixed,
                    ctx.handle.session_generation(),
                    &canon_wt,
                    &canon_git,
                    ctx.canonical_repo_path,
                )
            });
            if let Some(scan_wt_fp) = known_baseline_fp {
                if wt_fp != scan_wt_fp {
                    return Err(make_stale_state_error(
                        ctx.handle,
                        format!(
                            "Worktree file '{}' changed externally since snapshot was captured; refresh repository snapshot before retrying",
                            ctx.canonical_repo_path
                        ),
                    ));
                }
            }
            LiveDiffTargetAnchor::Unstaged(wt_fp)
        }
    };

    if let Some(hook) = after_async_reads_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("Failed joining post-anchor-read test hook: {err}"))
        })?;
    }

    // P1-01：在全部异步读取（HEAD 探针与 Staged Index 条目读取）完成后，再次按冻结的 RepoHandle 规范身份执行实时复核
    verify_live_repo_paths_match_handle_async(ctx.handle, &ctx.snapshot.repo_id).await?;

    let anchor = LiveDiffSourceAnchor {
        canonical_worktree_root: canon_wt,
        canonical_git_dir: canon_git,
        canonical_common_dir: canon_common,
        is_linked_worktree: live_paths.is_linked_worktree,
        head_kind: live_head_kind,
        head_branch: live_head_branch,
        head_oid: live_head_oid,
        index_exists: live_index_fp.exists,
        index_byte_len: live_index_fp.byte_len,
        index_content_hash: live_index_fp.content_hash,
        target,
    };

    Ok((live_paths, anchor))
}
