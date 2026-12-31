//! M1.2（Wave 3A）History 右键菜单后端串行写引擎公开门面：Revert（发起 / 继续 / 中止）与 Reset（Soft / Mixed / Hard）
//!
//! 严格遵守产品拍板边界：严禁在本模块实现任何发起 Cherry-pick 的命令或入口（已延后至 M2 20B.1）。
//! 实现按单一职责拆分为 `history_revert.rs` 与 `history_reset.rs`。

use super::history_reset;
use super::history_revert;
use super::wave3a_support::is_valid_hex_oid;
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::{
    AppError, ResetCommitRequest, ResetCommitResponse, RevertAbortRequest, RevertCommitRequest,
    RevertCommitResponse, RevertContinueRequest,
};
use crate::repo_manager::{RepoHandle, WriteContext};
use std::ffi::OsString;

pub use super::history_reset::reset_commit_for_session;
#[cfg(test)]
pub(super) use super::history_reset::{
    reset_commit_with_before_spawn_hook, reset_commit_with_hooks, ResetTestHooks,
};
pub use super::history_revert::{
    revert_abort_for_session, revert_commit_for_session, revert_continue_for_session,
};
#[cfg(test)]
pub(super) use super::history_revert::{
    revert_abort_with_hooks, revert_commit_with_before_spawn_hook, revert_commit_with_hooks,
    revert_continue_with_hooks, RevertTestHooks,
};

/// 在写锁内纯只读核验目标 OID 确为仓库内的有效提交对象，并返回其全部父提交 OID 列表
pub(super) async fn verify_commit_and_read_parents_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    target_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let commit_spec = format!("{target_oid_lower}^{{commit}}");
    let verify_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from(&commit_spec),
    ];
    let verify_cmd = build_readonly_aux_git_command(runner, ctx, &verify_args, extra_envs)?;
    let verify_out = runner
        .run_command(verify_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if verify_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "校验目标提交存在性已取消",
            None,
            None,
        ));
    }
    if !verify_out.success {
        return Err(AppError::invalid_input(format!(
            "目标提交 '{target_oid_lower}' 不存在或不是有效的提交对象"
        )));
    }
    let resolved = verify_out.stdout_lossy().trim().to_ascii_lowercase();
    if resolved != target_oid_lower {
        return Err(AppError::invalid_input(format!(
            "目标提交 '{target_oid_lower}' 解析结果不一致（实际 '{resolved}'），已拒绝执行"
        )));
    }

    let parent_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=%P"),
        OsString::from(&commit_spec),
        OsString::from("--"),
    ];
    let parent_cmd = build_readonly_aux_git_command(runner, ctx, &parent_args, extra_envs)?;
    let parent_out = runner
        .run_command(parent_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if parent_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取目标提交父节点信息已取消",
            None,
            None,
        ));
    }
    if !parent_out.success {
        return Err(classify_git_write_error(
            &parent_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git log --format=%P",
        ));
    }

    let parents = parent_out
        .stdout_lossy()
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|tok| is_valid_hex_oid(tok))
        .collect();
    Ok(parents)
}

/// 在单仓串行写队列内执行历史提交 Revert（默认使用当前活跃会话令牌）
pub async fn revert_commit(
    handle: &RepoHandle,
    request: RevertCommitRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RevertCommitResponse, AppError> {
    let session_token = handle.session_token();
    history_revert::revert_commit_for_session(handle, &session_token, request, cancel).await
}

/// 在单仓串行写队列内继续进行中的 Revert（默认使用当前活跃会话令牌）
pub async fn revert_continue(
    handle: &RepoHandle,
    request: RevertContinueRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RevertCommitResponse, AppError> {
    let session_token = handle.session_token();
    history_revert::revert_continue_for_session(handle, &session_token, request, cancel).await
}

/// 在单仓串行写队列内中止进行中的 Revert（默认使用当前活跃会话令牌）
pub async fn revert_abort(
    handle: &RepoHandle,
    request: RevertAbortRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RevertCommitResponse, AppError> {
    let session_token = handle.session_token();
    history_revert::revert_abort_for_session(handle, &session_token, request, cancel).await
}

/// 在单仓串行写队列内按 Soft / Mixed / Hard 模式重置当前分支到目标提交（默认使用当前活跃会话令牌）
pub async fn reset_commit(
    handle: &RepoHandle,
    request: ResetCommitRequest,
    cancel: Option<&CancellationToken>,
) -> Result<ResetCommitResponse, AppError> {
    let session_token = handle.session_token();
    history_reset::reset_commit_for_session(handle, &session_token, request, cancel).await
}
