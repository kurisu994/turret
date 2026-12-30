//! 暂存与撤暂存公共入口：串联路径校验、索引/HEAD 状态读取与 `git update-index` 写入流程。

use super::stage_classify::{
    classify_stage_paths_async, collect_verified_staged_rename_pairs,
    expand_unstage_paths_with_rename_pairs, validate_unstage_paths_async,
};
use super::stage_paths_guard::{
    run_update_index_force_remove, validate_write_repo_paths_async, write_nul_paths_temp_file_async,
};
use super::stage_state::{
    read_authoritative_head_tree_state, read_authoritative_index_state,
    read_authoritative_staged_rename_pairs, StageConflictContext,
};
use super::write_errors::classify_git_write_error;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, probe_state_async, verify_request_repo_id,
    verify_write_context_identity_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::git::state::StateAction;
use crate::ipc::{
    AppError, FileChangeStatus, HeadKind, RepoSnapshot, StagePathsRequest, UnstagePathsRequest,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;

/// 在单仓串行写队列内暂存指定相对路径列表（覆盖新增、修改、已删除跟踪文件、未跟踪文件与已解决冲突文件）
pub async fn stage_paths(
    handle: &RepoHandle,
    request: StagePathsRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let validated_paths =
        validate_write_repo_paths_async(handle.worktree_root(), &request.paths).await?;

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let extra_envs = handle.git_env_overrides();

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git add cancelled")?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe =
                probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                    .await?;
            state::validate_state_action(&probe, StateAction::Stage)?;

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());
            let is_unborn = probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none();
            // 在写队列内按当前权威 Index、HEAD 树与工作区状态复核每个请求路径：
            // - 拒绝普通目录与未选中的双向文件-目录祖先冲突，杜绝 `git add` 递归暂存或隐式删掉未选暂存项；
            // - 已追踪删除文件（含被同名目录取代的场景）改走精确 `update-index --force-remove -z --stdin`
            let index_state = read_authoritative_index_state(&runner, &ctx, &extra_envs).await?;
            let head_state = match probe.head_oid.as_deref() {
                Some(head_oid) if !is_unborn => Some(
                    read_authoritative_head_tree_state(&runner, &ctx, head_oid, &extra_envs)
                        .await?,
                ),
                _ => None,
            };
            let conflict_ctx = StageConflictContext {
                operation_id: ctx.operation_id.clone(),
                base_state_version: ctx.base_state_version,
                base_index_version: ctx.base_index_version,
            };
            let plan = classify_stage_paths_async(
                &ctx.worktree_root,
                validated_paths,
                index_state,
                head_state,
                conflict_ctx,
            )
            .await?;

            if !plan.force_remove_paths.is_empty() {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git add cancelled")?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                run_update_index_force_remove(
                    &ctx,
                    plan.force_remove_paths,
                    "git update-index --force-remove",
                    &extra_envs,
                )
                .await?;
            }

            if !plan.add_paths.is_empty() {
                let pathspec_guard =
                    write_nul_paths_temp_file_async("turret-stage-paths", plan.add_paths).await?;

                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git add cancelled")?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                let mut pathspec_flag = OsString::from("--pathspec-from-file=");
                pathspec_flag.push(path_for_git_env(pathspec_guard.file_path()));
                let args = vec![
                    OsString::from("--literal-pathspecs"),
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("add"),
                    pathspec_flag,
                    OsString::from("--pathspec-file-nul"),
                ];

                let cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    false,
                    AuthMode::BackgroundNonInteractive,
                    &extra_envs,
                )?;
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                    .await?;
                drop(pathspec_guard);

                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git add cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    return Err(classify_git_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git add",
                    ));
                }
            }

            Ok(())
        })
        .await?;

    Ok(outcome.snapshot)
}

/// 在单仓串行写队列内取消暂存指定相对路径列表（区分有 HEAD 与 Unborn 空仓，绝不改工作区字节）
pub async fn unstage_paths(
    handle: &RepoHandle,
    request: UnstagePathsRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let validated_paths =
        validate_write_repo_paths_async(handle.worktree_root(), &request.paths).await?;

    // 提前采集当前快照中已识别的重命名对（`index_status == Renamed` 且携带 `old_path`），
    // 与写队列内权威 Index/HEAD 探测结果合并校验，对单路径重命名撤销做后端成对兜底
    let snapshot_rename_hints: Vec<(String, String)> = handle
        .latest_snapshot()
        .files
        .into_iter()
        .filter(|entry| entry.index_status == FileChangeStatus::Renamed)
        .filter_map(|entry| entry.old_path.map(|old_path| (old_path, entry.repo_path)))
        .collect();

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let extra_envs = handle.git_env_overrides();

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git unstage cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe =
                probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                    .await?;
            state::validate_state_action(&probe, StateAction::Unstage)?;

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());
            let is_unborn = probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none();

            // 在写队列内按当前权威 Index、HEAD 树与工作区复核全部待撤销路径：
            // 接受重命名新旧双路径（旧路径仅存于 HEAD、新路径存于 Index/工作区），同时禁止目录递归展开
            let index_state = read_authoritative_index_state(&runner, &ctx, &extra_envs).await?;
            let head_state = match probe.head_oid.as_deref() {
                Some(head_oid) if !is_unborn => Some(
                    read_authoritative_head_tree_state(&runner, &ctx, head_oid, &extra_envs)
                        .await?,
                ),
                _ => None,
            };
            // 识别当前仍在 Index 中保持配对删除/新增状态的已暂存重命名对，单侧传入时自动补全 `[old_path, new_path]`
            let verified_rename_pairs = if let (Some(head_oid), Some(head_ref)) = (
                probe.head_oid.as_deref().filter(|_| !is_unborn),
                head_state.as_ref(),
            ) {
                let live_rename_pairs =
                    read_authoritative_staged_rename_pairs(&runner, &ctx, head_oid, &extra_envs)
                        .await?;
                collect_verified_staged_rename_pairs(
                    live_rename_pairs,
                    &snapshot_rename_hints,
                    &index_state,
                    head_ref,
                )
            } else {
                Vec::new()
            };
            let raw_paths = validate_unstage_paths_async(
                &ctx.worktree_root,
                validated_paths,
                index_state,
                head_state,
            )
            .await?;
            let raw_paths =
                expand_unstage_paths_with_rename_pairs(raw_paths, &verified_rename_pairs);

            if is_unborn {
                // 空仓无 HEAD 时使用 `git update-index --force-remove -z --stdin`：
                // 支持半选文件撤销暂存（Index 同时不同于工作区与空 HEAD），绝不触碰工作区且永不目录递归
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git unstage cancelled",
                )?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                run_update_index_force_remove(
                    &ctx,
                    raw_paths,
                    "git update-index --force-remove",
                    &extra_envs,
                )
                .await?;
            } else {
                // 有 HEAD 时使用 `git reset -q --pathspec-from-file=<tmp> --pathspec-file-nul HEAD`：
                // 原子重置重命名新旧双路径与大批量路径，仅恢复 Index 至 HEAD、不改工作区
                let pathspec_guard =
                    write_nul_paths_temp_file_async("turret-unstage-paths", raw_paths).await?;

                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git unstage cancelled",
                )?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                let mut pathspec_flag = OsString::from("--pathspec-from-file=");
                pathspec_flag.push(path_for_git_env(pathspec_guard.file_path()));
                let args = vec![
                    OsString::from("--literal-pathspecs"),
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("reset"),
                    OsString::from("-q"),
                    pathspec_flag,
                    OsString::from("--pathspec-file-nul"),
                    OsString::from("HEAD"),
                ];

                let cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    false,
                    AuthMode::BackgroundNonInteractive,
                    &extra_envs,
                )?;
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                    .await?;
                drop(pathspec_guard);

                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git reset HEAD cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    return Err(classify_git_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git reset HEAD",
                    ));
                }
            }

            Ok(())
        })
        .await?;

    Ok(outcome.snapshot)
}
