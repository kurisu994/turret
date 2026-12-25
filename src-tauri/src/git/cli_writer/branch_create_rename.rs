//! 本地分支创建与重命名：支持 HEAD/指定起点、可选检出与写前版本复核。

use super::branch_errors::{assemble_branch_response_in_write_lock, classify_branch_write_error};
use super::branch_ref_check::{
    classify_post_checkout_hook_failure_if_applicable, create_branch_trace2_path,
    resolve_commit_oid_cancellable,
};
use super::branch_validate::{
    capture_active_branch_session, exact_ref_exists, list_local_branch_ref_names,
    normalize_local_branch_name, validate_branch_create_request, validate_branch_rename_request,
    verify_branch_name_with_git,
};
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, probe_state_async, verify_request_repo_id,
    verify_write_context_identity_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::{
    AppError, BranchCreateRequest, BranchOperationResponse, BranchRenameRequest, RepoOperationKind,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;

/// 在单仓串行写队列内创建本地分支（支持可选完整/短 `start_point` 与 `checkout_after_create`；
/// 冻结解析后的起点提交 OID、启用 `--no-overwrite-ignore` 防覆盖忽略文件，主动检出保留前台认证交互并准确分类 `post-checkout` Hook 失败）
pub async fn branch_create(
    handle: &RepoHandle,
    request: BranchCreateRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    validate_branch_create_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "创建分支")?;

    let branch_name = request.name;
    let start_point = request.start_point;
    let checkout_after_create = request.checkout_after_create;
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let op_id_for_post = operation_id;

    let outcome = Box::pin(handle.execute_write_for_session_with_post_publish(
            write_req,
            &session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git branch create cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if checkout_after_create
                    && (probe.operation_kind != RepoOperationKind::None || probe.conflict_count > 0)
                {
                    return Err(AppError::repo_conflict(
                        format!(
                            "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再创建并检出分支",
                            probe.operation_kind, probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                verify_branch_name_with_git(&runner, &ctx, "name", &branch_name, &extra_envs)
                    .await?;

                let full_new_ref = state::full_local_branch_ref(&branch_name)?;
                let existing_heads =
                    list_local_branch_ref_names(&runner, &ctx, &extra_envs).await?;
                if existing_heads.contains(&full_new_ref) {
                    return Err(AppError::invalid_input(format!(
                        "本地分支 '{branch_name}' 已存在，拒绝覆盖"
                    )));
                }

                // 当起点为完整引用（refs/...）时先精确核验引用存在性，随后冻结目标提交 OID 传给写命令，消除同名标签歧义与确认后漂移
                let resolved_start_oid = match start_point {
                    Some(sp) => {
                        if sp.starts_with("refs/")
                            && !exact_ref_exists(&runner, &ctx, &sp, &extra_envs).await?
                        {
                            return Err(AppError::invalid_input(format!(
                                "起点引用 '{sp}' 不存在"
                            )));
                        }
                        resolve_commit_oid_cancellable(&runner, &ctx, &sp, &extra_envs)
                            .await?
                            .ok_or_else(|| {
                                AppError::invalid_input(format!(
                                    "起点引用 '{sp}' 不存在或无法解析为有效提交"
                                ))
                            })?
                    }
                    None => probe.head_oid.clone().ok_or_else(|| {
                        AppError::invalid_input(
                            "当前仓库处于未出生（Unborn）状态且尚无提交，无法基于 HEAD 创建分支",
                        )
                    })?,
                };

                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                if checkout_after_create {
                    // 使用 `--no-overwrite-ignore` 禁止覆盖被忽略文件；使用 ForegroundInteractive 保留主动检出的 LFS/filter/Askpass 交互，仅禁用编辑器
                    let args = [
                        OsString::from("-c"),
                        OsString::from("color.ui=false"),
                        OsString::from("-c"),
                        OsString::from("core.quotePath=false"),
                        OsString::from("-c"),
                        OsString::from("core.editor=true"),
                        OsString::from("checkout"),
                        OsString::from("--no-overwrite-ignore"),
                        OsString::from("-b"),
                        OsString::from(&branch_name),
                        OsString::from(&resolved_start_oid),
                        OsString::from("--"),
                    ];
                    let (_trace2_guard, trace2_path) =
                        create_branch_trace2_path("turret-branch-create-trace2").await?;
                    let mut cmd = build_write_git_command_with_auth_and_envs(
                        &runner,
                        &ctx,
                        &args,
                        true,
                        AuthMode::ForegroundInteractive,
                        &extra_envs,
                    );
                    cmd.env("GIT_TRACE2_EVENT", path_for_git_env(&trace2_path));

                    let output = runner
                        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                        .await?;
                    if output.cancelled {
                        return Err(AppError::cancelled(
                            Some(ctx.operation_id),
                            "git checkout -b cancelled",
                            None,
                            None,
                        ));
                    }
                    if !output.success {
                        if let Some(hook_err) = classify_post_checkout_hook_failure_if_applicable(
                            &ctx,
                            &output,
                            &trace2_path,
                            "git checkout -b",
                            probe.head_kind,
                            probe.head_branch.as_deref(),
                            probe.head_oid.as_deref(),
                            Some(branch_name.as_str()),
                            &resolved_start_oid,
                        )
                        .await
                        {
                            return Err(hook_err);
                        }
                        return Err(classify_branch_write_error(
                            &output,
                            &ctx.git_dir,
                            &ctx.operation_id,
                            "git checkout -b",
                            None,
                        ));
                    }
                } else {
                    let args = [
                        OsString::from("-c"),
                        OsString::from("color.ui=false"),
                        OsString::from("-c"),
                        OsString::from("core.quotePath=false"),
                        OsString::from("branch"),
                        OsString::from("--"),
                        OsString::from(&branch_name),
                        OsString::from(&resolved_start_oid),
                    ];
                    let cmd = build_write_git_command_with_auth_and_envs(
                        &runner,
                        &ctx,
                        &args,
                        false,
                        AuthMode::BackgroundNonInteractive,
                        &extra_envs,
                    );
                    let output = runner
                        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                        .await?;
                    if output.cancelled {
                        return Err(AppError::cancelled(
                            Some(ctx.operation_id),
                            "git branch cancelled",
                            None,
                            None,
                        ));
                    }
                    if !output.success {
                        return Err(classify_branch_write_error(
                            &output,
                            &ctx.git_dir,
                            &ctx.operation_id,
                            "git branch",
                            None,
                        ));
                    }
                }
                Ok::<(), AppError>(())
            },
            move |(), snapshot, rescan_err| async move {
                assemble_branch_response_in_write_lock(
                    handle,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                )
                .await
            },
        ))
        .await?;

    Ok(outcome.value)
}

/// 在单仓串行写队列内安全重命名本地分支（支持 `old_name` 传入短名或 `refs/heads/<short>`；仅使用 `git branch -m --`，绝不使用 `-M` 覆盖已有分支）
pub async fn branch_rename(
    handle: &RepoHandle,
    request: BranchRenameRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    validate_branch_rename_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "重命名分支")?;

    let old_name = normalize_local_branch_name("oldName", &request.old_name)?;
    let new_name = request.new_name;
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let op_id_for_post = operation_id;

    let outcome = Box::pin(handle.execute_write_for_session_with_post_publish(
        write_req,
        &session_token,
        cancel,
        move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git branch rename cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());
            verify_branch_name_with_git(&runner, &ctx, "oldName", &old_name, &extra_envs).await?;
            verify_branch_name_with_git(&runner, &ctx, "newName", &new_name, &extra_envs).await?;

            let full_old_ref = state::full_local_branch_ref(&old_name)?;
            let full_new_ref = state::full_local_branch_ref(&new_name)?;
            let existing_heads = list_local_branch_ref_names(&runner, &ctx, &extra_envs).await?;
            if !existing_heads.contains(&full_old_ref) {
                return Err(AppError::invalid_input(format!(
                    "待重命名的本地分支 '{old_name}' 不存在"
                )));
            }
            if existing_heads.contains(&full_new_ref) {
                return Err(AppError::invalid_input(format!(
                    "目标分支 '{new_name}' 已存在，禁止覆盖重命名"
                )));
            }

            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            let args = [
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("branch"),
                OsString::from("-m"),
                OsString::from("--"),
                OsString::from(&old_name),
                OsString::from(&new_name),
            ];
            let cmd = build_write_git_command_with_auth_and_envs(
                &runner,
                &ctx,
                &args,
                false,
                AuthMode::BackgroundNonInteractive,
                &extra_envs,
            );
            let output = runner
                .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                .await?;
            if output.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "git branch -m cancelled",
                    None,
                    None,
                ));
            }
            if !output.success {
                return Err(classify_branch_write_error(
                    &output,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    "git branch -m",
                    None,
                ));
            }
            Ok::<(), AppError>(())
        },
        move |(), snapshot, rescan_err| async move {
            assemble_branch_response_in_write_lock(handle, op_id_for_post, snapshot, rescan_err)
                .await
        },
    ))
    .await?;

    Ok(outcome.value)
}
