//! 仓库操作推进/退出状态机：基于当前 HEAD 建分支及 Merge/Rebase/CherryPick/Revert 的继续或中止。

use super::branch_validate::validate_branch_name_lexical;
use super::commit::map_operation_exit_command;
use super::write_errors::{classify_git_write_error, classify_operation_exit_error};
use super::write_support::{
    build_readonly_aux_git_command, build_write_git_command_with_auth_and_envs, check_cancelled,
    ensure_no_external_index_lock, probe_state_async, verify_write_context_identity_async,
};
use super::{
    CreateBranchAtHeadRequest, CreateBranchOutcome, OperationExitRequest, AUX_GIT_TIMEOUT,
    WRITE_GIT_TIMEOUT,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::git::state::{OperationExitAction, StateAction};
use crate::ipc::{AppError, RepoSnapshot};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;

/// 在单仓串行写队列内基于当前 HEAD 创建分支（不切走 HEAD，分离头保持 Detached）
pub async fn create_branch_at_head(
    handle: &RepoHandle,
    request: CreateBranchAtHeadRequest,
    cancel: Option<&CancellationToken>,
) -> Result<CreateBranchOutcome, AppError> {
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    validate_branch_name_lexical(&request.branch_name)?;
    let branch_name = request.branch_name.clone();

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        request.expected_state_version,
        request.expected_index_version,
    );
    let extra_envs = handle.git_env_overrides();

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git branch cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe =
                probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                    .await?;
            state::validate_state_action(&probe, StateAction::CreateBranchAtHead)?;

            let head_oid = probe.head_oid.clone().ok_or_else(|| {
                AppError::invalid_input("Cannot create a branch at an unborn HEAD with no commits")
            })?;

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());

            // 调用原生 `git check-ref-format --branch <name>` 严格校验分支名合法性
            let check_args = [
                OsString::from("--no-optional-locks"),
                OsString::from("check-ref-format"),
                OsString::from("--branch"),
                OsString::from(&branch_name),
            ];
            let check_cmd = build_readonly_aux_git_command(&runner, &ctx, &check_args, &extra_envs)?;
            let check_out = runner
                .run_command(check_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
                .await?;
            if check_out.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "Branch name validation cancelled",
                    None,
                    None,
                ));
            }
            if !check_out.success {
                let detail = check_out.sanitized_stderr();
                let msg = if detail.trim().is_empty() {
                    format!("Invalid branch name '{branch_name}'")
                } else {
                    format!("Invalid branch name '{branch_name}': {}", detail.trim())
                };
                return Err(AppError::invalid_input(msg));
            }

            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            // 执行 `git branch -- <name> <head_oid>` 创建指向当前 HEAD OID 的分支且绝不切换 HEAD
            let branch_args = [
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("branch"),
                OsString::from("--"),
                OsString::from(&branch_name),
                OsString::from(&head_oid),
            ];
            let branch_cmd = build_write_git_command_with_auth_and_envs(
                &runner,
                &ctx,
                &branch_args,
                false,
                AuthMode::BackgroundNonInteractive,
                &extra_envs,
            )?;
            let branch_out = runner
                .run_command(branch_cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                .await?;

            if branch_out.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "git branch cancelled",
                    None,
                    None,
                ));
            }
            if !branch_out.success {
                return Err(classify_git_write_error(
                    &branch_out,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    "git branch",
                ));
            }

            Ok(head_oid)
        })
        .await?;

    Ok(CreateBranchOutcome {
        branch_name: request.branch_name,
        target_oid: outcome.value,
        snapshot: outcome.snapshot,
    })
}

/// 在单仓串行写队列内推进或中止进行中的仓库操作（Merge / Rebase / CherryPick / Revert），Merge 绝不伪造 Skip
pub async fn execute_operation_exit(
    handle: &RepoHandle,
    request: OperationExitRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let action = request.action;
    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        request.expected_state_version,
        request.expected_index_version,
    );
    let extra_envs = handle.git_env_overrides();

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "Repository operation exit cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe =
                probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                    .await?;
            state::validate_state_action(&probe, StateAction::Operation(action))?;

            let (subcommand, flag, non_interactive_editor) =
                map_operation_exit_command(probe.operation_kind, action)?;

            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            let mut args = vec![
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
            ];
            if non_interactive_editor {
                args.push(OsString::from("-c"));
                args.push(OsString::from("core.editor=true"));
            }
            args.push(OsString::from(subcommand));
            args.push(OsString::from(flag));

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());
            let cmd = build_write_git_command_with_auth_and_envs(
                &runner,
                &ctx,
                &args,
                non_interactive_editor,
                AuthMode::ForegroundInteractive,
                &extra_envs,
            )?;
            let output = runner
                .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                .await?;

            if output.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    format!("git {subcommand} {flag} cancelled"),
                    None,
                    None,
                ));
            }
            if !output.success {
                // 检查多步 Rebase/CherryPick/Revert 在 --continue/--skip 后是否触发新冲突
                let post_conflict = if matches!(
                    action,
                    OperationExitAction::Continue | OperationExitAction::Skip
                ) {
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await
                        .is_ok_and(|p| p.conflict_count > 0)
                } else {
                    false
                };
                return Err(classify_operation_exit_error(
                    &output,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    subcommand,
                    flag,
                    post_conflict,
                ));
            }

            Ok(())
        })
        .await?;

    Ok(outcome.snapshot)
}
