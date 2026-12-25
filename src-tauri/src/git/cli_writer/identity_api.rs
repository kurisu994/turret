//! 仓库身份读取/更新对外 API 入口与中止剩余字段错误辅助。

use super::identity_core::{
    validate_identity_repo_id, verify_handle_live_identity_async, IdentityAfterFieldHook,
    IdentityGitTarget, IdentityWriteTestHooks,
};
use super::identity_read::read_repo_identity_snapshot;
use super::identity_update::set_repo_identity_with_test_hooks;
use super::write_support::verify_request_repo_id;
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    AppError, RepoIdentityGitConfigKey, RepoIdentityRequest, RepoIdentitySnapshot,
    RepoIdentityUpdateRequest, RepoIdentityUpdateResponse,
};
use crate::repo_manager::{RepoHandle, WriteContext};

/// 纯只读查询指定仓库的身份配置快照（`user.name`、`user.email`、`commit.gpgSign` 的 `--local` 覆盖、实际生效值、来源与 `configVersion`），
/// 绝不获取写锁、绝不写入任何文件，并识别 linked worktree 共享 `common_dir` 状态
pub async fn get_repo_identity(
    handle: &RepoHandle,
    request: RepoIdentityRequest,
) -> Result<RepoIdentitySnapshot, AppError> {
    validate_identity_repo_id(&request.repo_id)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    if handle.is_closed() {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!("仓库 '{}' 会话已关闭，无法读取身份配置", request.repo_id),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    verify_handle_live_identity_async(handle).await?;

    let extra_envs = handle.git_env_overrides();
    let runner = ProcessRunner::new(handle.env_state().clone()).with_extra_envs(extra_envs.clone());
    let target = IdentityGitTarget {
        worktree_root: handle.worktree_root(),
        git_dir: handle.git_dir(),
        common_dir: handle.common_dir(),
        extra_envs: &extra_envs,
    };

    read_repo_identity_snapshot(&runner, handle.repo_id(), &target).await
}

/// 在单仓串行写队列内按严格白名单局部更新 `user.name`、`user.email`、`commit.gpgSign` 的 `--local` 配置：
/// - 写前校验 `expectedCommonGitDirPath` 与 `expectedConfigVersion`，任一不匹配返回 `StaleState` 且零写入；
/// - 仅通过系统 `git config --local` 独立 argv 读写/清除三项标准键，绝不触碰 `--global`/`--system` 或直接改写 `.git/config`；
/// - 单项失败时如实记录逐项明细并继续尝试其余非 `keep` 项，最后回读最新 `RepoIdentitySnapshot` 返回。
pub async fn set_repo_identity(
    handle: &RepoHandle,
    request: RepoIdentityUpdateRequest,
) -> Result<RepoIdentityUpdateResponse, AppError> {
    set_repo_identity_internal(handle, request, None).await
}

pub(super) async fn set_repo_identity_internal(
    handle: &RepoHandle,
    request: RepoIdentityUpdateRequest,
    after_field_hook: Option<IdentityAfterFieldHook>,
) -> Result<RepoIdentityUpdateResponse, AppError> {
    set_repo_identity_with_test_hooks(
        handle,
        request,
        IdentityWriteTestHooks {
            after_field_hook,
            ..Default::default()
        },
    )
    .await
}

pub(super) fn make_aborted_remaining_field_error(
    ctx: &WriteContext,
    key: RepoIdentityGitConfigKey,
) -> AppError {
    AppError::stale_state(
        format!(
            "前序配置写入出现安全归属异常或会话失效，已中止后续配置键 '{}' 的写入",
            key.as_str()
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "aborted_after_previous_field_safety_or_session_failure",
        "gitConfigKey": key.as_str(),
    }))
    .sanitize()
}
