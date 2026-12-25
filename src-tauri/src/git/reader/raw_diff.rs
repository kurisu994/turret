//! 只读原始 Diff 入口与解析调度。

use super::{
    build_raw_diff_args, canonicalize_path, check_cancelled, detect_lfs_pointer_for_basis,
    discover_attributes_filters, is_path_tracked_in_index, make_stale_state_error,
    read_raw_diff_for_fixed_snapshot_internal, read_raw_diff_for_fixed_snapshot_with_envs_internal,
    read_untracked_file_raw_diff, run_readonly_git_with_filter_recovery, select_empty_tree_oid,
    validate_and_resolve_repo_path, verify_live_binding_matches_async, FixedIndexSnapshot,
    GitRepoBinding, RawDiffBasis, RawDiffFallback, RawDiffOutput, ValidatedRepoPath,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::repo_manager::RepoHandle;
use std::path::Path;

/// 读取 Staged（HEAD -> Index，Unborn 时 EMPTY_TREE_OID -> Index）或 Unstaged（Index -> Worktree，含未跟踪文件）原始差异
pub async fn read_raw_diff(
    worktree_path: &Path,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    head_kind: HeadKind,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Raw diff read cancelled")?;

    let wt_owned = worktree_path.to_path_buf();
    let (paths, binding) = tokio::task::spawn_blocking(move || {
        let paths = state::resolve_git_paths(&wt_owned)?;
        let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;
        let canon_git = canonicalize_path(&paths.git_dir, "git_dir")?;
        let canon_common = canonicalize_path(&paths.common_dir, "common_dir")?;
        let binding = GitRepoBinding {
            worktree_root: canon_wt,
            git_dir: canon_git,
            common_dir: canon_common,
            is_linked_worktree: paths.is_linked_worktree,
        };
        Ok::<_, AppError>((paths, binding))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining git path resolution: {err}"))
    })??;

    let validated = match repo_path {
        Some(path_str) => Some(validate_and_resolve_repo_path(
            &binding.worktree_root,
            path_str,
        )?),
        None => None,
    };

    let runner = ProcessRunner::new(env_state.clone());

    let output = read_raw_diff_resolved(
        &runner,
        &paths,
        &binding,
        basis,
        repo_path,
        validated.as_ref(),
        head_kind,
        cancel,
    )
    .await?;

    // 读取完成后复核工作区 `.git` 解析出的规范仓库身份未发生漂移
    verify_live_binding_matches_async(worktree_path, &binding, None, None).await?;

    Ok(output)
}

/// 基于不可变 `FixedIndexSnapshot` 读取精确原快照原始差异（使用冻结的规范 `(worktree_root, git_dir, common_dir)` 身份，外部改写 Index 时重构原对象差异，仓库身份漂移时明确返回 `StaleState`）
pub async fn read_raw_diff_for_fixed_snapshot(
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    read_raw_diff_for_fixed_snapshot_internal(
        fixed, basis, repo_path, env_state, cancel, None, None,
    )
    .await
}

/// 绑定 `RepoHandle` 打开时冻结的规范 `(worktree_root, git_dir, common_dir)` 身份读取固定快照原始差异
pub async fn read_raw_diff_for_handle_fixed_snapshot(
    handle: &RepoHandle,
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    if fixed.repo_id != handle.repo_id() {
        return Err(make_stale_state_error(
            handle,
            format!(
                "FixedIndexSnapshot repo_id '{}' does not match RepoHandle '{}'",
                fixed.repo_id,
                handle.repo_id()
            ),
        ));
    }
    let handle_binding = GitRepoBinding::from_handle(handle);
    let fixed_binding = fixed.frozen_repo_binding();
    if fixed_binding != handle_binding {
        return Err(make_stale_state_error(
            handle,
            format!(
                "FixedIndexSnapshot '{}' canonical identity does not match RepoHandle '{}'",
                fixed.snapshot_id,
                handle.repo_id()
            ),
        ));
    }
    let extra_envs = handle.git_env_overrides();
    read_raw_diff_for_fixed_snapshot_with_envs_internal(
        fixed,
        basis,
        repo_path,
        env_state,
        &extra_envs,
        cancel,
        Some(handle_binding),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn read_raw_diff_resolved(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    validated: Option<&ValidatedRepoPath>,
    head_kind: HeadKind,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    let path_spec_os = validated.map(|v| v.os_path_spec.as_os_str());

    // 未跟踪单文件 Unstaged Diff：走安全只读的空侧 `/dev/null` 到工作区文件统一差异路径
    if basis == RawDiffBasis::Unstaged {
        if let Some(valid_target) = validated {
            let is_tracked =
                is_path_tracked_in_index(runner, binding, &valid_target.os_path_spec, cancel)
                    .await?;
            if !is_tracked {
                return read_untracked_file_raw_diff(
                    runner,
                    paths,
                    binding,
                    repo_path.expect("validated implies repo_path is Some"),
                    valid_target,
                    cancel,
                )
                .await;
            }
        }
    }

    // 先按 Staged/Unstaged 分离语义发现属性过滤驱动（绝不修改工作区或 Index）
    let mut detected_filters =
        discover_attributes_filters(runner, paths, binding, basis, path_spec_os, cancel).await?;

    let empty_tree_oid = select_empty_tree_oid(&paths.git_dir, &paths.common_dir);
    let diff_args = build_raw_diff_args(basis, head_kind, empty_tree_oid, path_spec_os);

    let recovered = run_readonly_git_with_filter_recovery(
        runner,
        paths,
        binding,
        &diff_args,
        &detected_filters,
        path_spec_os,
        basis,
        cancel,
        READONLY_GIT_TIMEOUT,
        "git diff",
    )
    .await?;

    if detected_filters.is_empty() && !recovered.overridden_filters.is_empty() {
        detected_filters = recovered.overridden_filters.iter().cloned().collect();
    }

    let detected_lfs_pointer = detect_lfs_pointer_for_basis(
        runner,
        binding,
        basis,
        &recovered.output.stdout,
        validated,
        cancel,
    )
    .await?;

    Ok(RawDiffOutput {
        basis,
        repo_path: repo_path.map(ToString::to_string),
        raw_bytes: recovered.output.stdout,
        fallback: RawDiffFallback {
            used_filter_fallback: recovered.used_fallback,
            detected_lfs_pointer,
            detected_attributes_filters: detected_filters,
            reason: recovered.reason,
        },
    })
}
