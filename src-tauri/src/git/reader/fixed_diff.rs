//! 固定快照原始 Diff 读取与一致性校验。

use super::{
    canonicalize_path, check_cancelled, compute_index_fingerprint, probe_head_state_readonly,
    read_raw_diff_resolved, reconstruct_fixed_single_unstaged_diff, reconstruct_fixed_staged_diff,
    resolve_stale_versions_for_repo_hint, validate_and_resolve_repo_path,
    verify_live_binding_matches_async, FixedIndexSnapshot, GitRepoBinding, RawDiffBasis,
    RawDiffOutput,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::AppError;

/// 未跟踪文件与固定快照 blob 只读 Diff 的单文件内存全量读取上限（16 MiB）
pub(super) const MAX_READONLY_DIFF_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// 测试钩子类型：允许在最后一次异步读取完成与最终身份复核之间注入确定性并发变更
pub(super) type PostReadHook = Box<dyn FnOnce() + Send>;

#[allow(clippy::too_many_arguments)]
pub(super) async fn read_raw_diff_for_fixed_snapshot_internal(
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
    expected_override: Option<GitRepoBinding>,
    after_read_hook: Option<PostReadHook>,
) -> Result<RawDiffOutput, AppError> {
    read_raw_diff_for_fixed_snapshot_with_envs_internal(
        fixed,
        basis,
        repo_path,
        env_state,
        &[],
        cancel,
        expected_override,
        after_read_hook,
    )
    .await
}

/// 带受控 Git 隔离环境变量覆盖的固定快照原始 Diff 内部实现（供 `RepoHandle` 入口透传 `git_env_overrides`）
#[allow(clippy::too_many_arguments)]
pub(super) async fn read_raw_diff_for_fixed_snapshot_with_envs_internal(
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    extra_envs: &[(std::ffi::OsString, std::ffi::OsString)],
    cancel: Option<&CancellationToken>,
    expected_override: Option<GitRepoBinding>,
    mut after_read_hook: Option<PostReadHook>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot raw diff cancelled")?;

    // P1-01：始终以打开/捕获快照时冻结的规范 `(worktree_root, git_dir, common_dir, is_linked_worktree)` 为预期值，
    // 绝不再次对预期路径执行 `fs::canonicalize` 以防目录/符号链接整体切换造成双漂移漏检。
    let expected_binding = expected_override.unwrap_or_else(|| fixed.frozen_repo_binding());
    let worktree_path = expected_binding.worktree_root.clone();

    let wt_owned = worktree_path.clone();
    let snapshot_id_owned = fixed.snapshot_id.clone();
    let repo_id_for_check = fixed.repo_id.clone();
    let fixed_index_version = fixed.index_version;
    let (paths, binding, current_index_fp) = tokio::task::spawn_blocking(move || {
        let (latest_state, latest_index) = resolve_stale_versions_for_repo_hint(
            Some(&repo_id_for_check),
            Some(fixed_index_version),
        );
        let make_drift =
            |detail: String| AppError::stale_state(detail, None, latest_state, latest_index);
        let paths = state::resolve_git_paths(&wt_owned).map_err(|err| {
            make_drift(format!(
                "Repository identity drifted or became unavailable for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root").map_err(|err| {
            make_drift(format!(
                "Worktree root identity drifted for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        let canon_git = canonicalize_path(&paths.git_dir, "git_dir").map_err(|err| {
            make_drift(format!(
                "Git dir identity drifted for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        let canon_common = canonicalize_path(&paths.common_dir, "common_dir").map_err(|err| {
            make_drift(format!(
                "Git common_dir identity drifted for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        if canon_wt != expected_binding.worktree_root
            || canon_git != expected_binding.git_dir
            || canon_common != expected_binding.common_dir
            || paths.is_linked_worktree != expected_binding.is_linked_worktree
        {
            return Err(make_drift(format!(
                "Repository identity drifted from fixed snapshot '{snapshot_id_owned}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                expected_binding.worktree_root.display(),
                expected_binding.git_dir.display(),
                expected_binding.common_dir.display(),
                expected_binding.is_linked_worktree,
                canon_wt.display(),
                canon_git.display(),
                canon_common.display(),
                paths.is_linked_worktree,
            )));
        }
        let current_fp = compute_index_fingerprint(&expected_binding.git_dir)?;
        Ok::<_, AppError>((paths, expected_binding, current_fp))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining fixed snapshot repository check: {err}"
        ))
    })??;

    let validated = match repo_path {
        Some(path_str) => Some(validate_and_resolve_repo_path(
            &binding.worktree_root,
            path_str,
        )?),
        None => None,
    };

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());
    let index_unchanged = current_index_fp.content_equals(&fixed.index_fingerprint);

    match basis {
        RawDiffBasis::Staged => {
            let (cur_head_kind, _cur_branch, cur_head_oid) =
                match probe_head_state_readonly(&runner, &paths, &binding, cancel).await {
                    Ok(head) => head,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };
            let head_unchanged = cur_head_kind == fixed.head_kind && cur_head_oid == fixed.head_oid;

            if index_unchanged && head_unchanged {
                let output = match read_raw_diff_resolved(
                    &runner,
                    &paths,
                    &binding,
                    RawDiffBasis::Staged,
                    repo_path,
                    validated.as_ref(),
                    fixed.head_kind,
                    cancel,
                )
                .await
                {
                    Ok(out) => out,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };

                // 先完成全部后置异步一致性读取（Index 指纹与 HEAD 探针），若期间被改写则转入固定不可变对象重构
                let git_dir_after = binding.git_dir.clone();
                let after_fp = match tokio::task::spawn_blocking(move || {
                    compute_index_fingerprint(&git_dir_after)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining post-diff index fingerprint: {err}"
                    ))
                })? {
                    Ok(fp) => fp,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };
                let (after_head_kind, _after_branch, after_head_oid) =
                    match probe_head_state_readonly(&runner, &paths, &binding, cancel).await {
                        Ok(head) => head,
                        Err(err) => {
                            verify_live_binding_matches_async(
                                &worktree_path,
                                &binding,
                                Some(&fixed.repo_id),
                                Some(fixed.index_version),
                            )
                            .await?;
                            return Err(err);
                        }
                    };

                if after_fp.content_equals(&fixed.index_fingerprint)
                    && after_head_kind == fixed.head_kind
                    && after_head_oid == fixed.head_oid
                {
                    if let Some(hook) = after_read_hook.take() {
                        tokio::task::spawn_blocking(hook).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining fixed snapshot post-read test hook: {err}"
                            ))
                        })?;
                    }

                    // P1-01：在最后一次异步读取（含 Index 指纹与 HEAD 复核）全部完成后执行实时规范身份复核
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;

                    return Ok(output);
                }
            }

            // Index 或 HEAD 已被外部改写：严格基于不可变 `fixed.head_oid` 与 `fixed.entries` 重构原快照 Staged Diff
            let output = match reconstruct_fixed_staged_diff(
                &runner,
                &binding,
                fixed,
                repo_path,
                validated.as_ref(),
                cancel,
            )
            .await
            {
                Ok(out) => out,
                Err(err) => {
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;
                    return Err(err);
                }
            };

            if let Some(hook) = after_read_hook.take() {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining fixed snapshot post-read test hook: {err}"
                    ))
                })?;
            }

            // P1-01：固定快照重构及全部异步读取完成后执行最终实时规范身份复核
            verify_live_binding_matches_async(
                &worktree_path,
                &binding,
                Some(&fixed.repo_id),
                Some(fixed.index_version),
            )
            .await?;

            Ok(output)
        }
        RawDiffBasis::Unstaged => {
            if index_unchanged {
                let output = match read_raw_diff_resolved(
                    &runner,
                    &paths,
                    &binding,
                    RawDiffBasis::Unstaged,
                    repo_path,
                    validated.as_ref(),
                    fixed.head_kind,
                    cancel,
                )
                .await
                {
                    Ok(out) => out,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };

                // 先完成最后一次异步读取（Index 指纹复核），确认未变更后再执行最终实时规范身份复核
                let git_dir_after = binding.git_dir.clone();
                let after_fp = match tokio::task::spawn_blocking(move || {
                    compute_index_fingerprint(&git_dir_after)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining post-diff index fingerprint: {err}"
                    ))
                })? {
                    Ok(fp) => fp,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };
                if after_fp.content_equals(&fixed.index_fingerprint) {
                    if let Some(hook) = after_read_hook.take() {
                        tokio::task::spawn_blocking(hook).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining fixed snapshot post-read test hook: {err}"
                            ))
                        })?;
                    }

                    // P1-01：在最后一次异步读取全部完成后执行实时规范身份复核
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;

                    return Ok(output);
                }
            }

            // 外部已改写 Index：全仓无法保证一致性返回 StaleState；单路径基于固定 blob_oid 与工作区只读对比
            let Some(valid_target) = validated.as_ref() else {
                let (latest_state, latest_index) = resolve_stale_versions_for_repo_hint(
                    Some(&fixed.repo_id),
                    Some(fixed.index_version),
                );
                return Err(AppError::stale_state(
                    format!(
                        "Git index changed after fixed snapshot '{}' was captured; whole-repo unstaged diff cannot be served consistently",
                        fixed.snapshot_id
                    ),
                    None,
                    latest_state,
                    latest_index,
                ));
            };

            let output = match reconstruct_fixed_single_unstaged_diff(
                &runner,
                &paths,
                &binding,
                fixed,
                repo_path.expect("validated implies repo_path is Some"),
                valid_target,
                cancel,
            )
            .await
            {
                Ok(out) => out,
                Err(err) => {
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;
                    return Err(err);
                }
            };

            if let Some(hook) = after_read_hook.take() {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining fixed snapshot post-read test hook: {err}"
                    ))
                })?;
            }

            // P1-01：固定快照单路径读取及全部异步读取完成后执行最终实时规范身份复核
            verify_live_binding_matches_async(
                &worktree_path,
                &binding,
                Some(&fixed.repo_id),
                Some(fixed.index_version),
            )
            .await?;

            Ok(output)
        }
    }
}
