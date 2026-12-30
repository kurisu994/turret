//! 仓库只读状态探测与允许动作校验。

use super::{
    canonicalize_repo_identity, probe_head_state_with_env_overrides_and_cancel,
    probe_operation_state, resolve_git_paths, run_readonly_porcelain_status,
    sample_repo_state_fingerprint, OperationExitAction, RepoGitPaths, RepoStateProbe, StateAction,
    MAX_STATE_PROBE_RETRIES,
};
use crate::env_fix::{CancellationToken, EnvFixState};
use crate::ipc::AllowedActions;
use crate::ipc::AppError;
use crate::ipc::RepoOperationKind;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// 纯只读探测本地 Git 仓库的 HEAD、进行中操作、冲突文件、暂存/工作区状态及允许动作（复用全局共享 EnvFixState）
pub fn probe_repo_state(repo_path: &Path) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_env(repo_path, EnvFixState::shared())
}

/// 使用指定 `EnvFixState` 纯只读探测本地 Git 仓库状态，并在前后状态指纹不一致时自动丢弃重试
pub fn probe_repo_state_with_env(
    repo_path: &Path,
    env_state: &EnvFixState,
) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_env_and_overrides(repo_path, env_state, &[])
}

/// 使用指定 `EnvFixState` 与受控隔离环境变量覆盖纯只读探测本地 Git 仓库状态（绝不泄露读取宿主配置）
pub fn probe_repo_state_with_env_and_overrides(
    repo_path: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_hook_overrides_and_cancel(
        repo_path,
        env_state,
        extra_envs,
        None,
        |_attempt, _paths| {},
    )
}

/// 使用指定 `EnvFixState`、受控隔离环境变量与取消令牌纯只读探测本地 Git 仓库状态（支持操作前状态探测中途取消，P1-R5-07）
pub fn probe_repo_state_with_env_overrides_and_cancel(
    repo_path: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_hook_overrides_and_cancel(
        repo_path,
        env_state,
        extra_envs,
        cancel,
        |_attempt, _paths| {},
    )
}

#[cfg(test)]
pub(super) fn probe_repo_state_with_hook<F>(
    repo_path: &Path,
    env_state: &EnvFixState,
    after_probe_hook: F,
) -> Result<RepoStateProbe, AppError>
where
    F: FnMut(usize, &RepoGitPaths),
{
    probe_repo_state_with_hook_overrides_and_cancel(
        repo_path,
        env_state,
        &[],
        None,
        after_probe_hook,
    )
}

pub(super) fn probe_repo_state_with_hook_overrides_and_cancel<F>(
    repo_path: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    mut after_probe_hook: F,
) -> Result<RepoStateProbe, AppError>
where
    F: FnMut(usize, &RepoGitPaths),
{
    for attempt in 0..=MAX_STATE_PROBE_RETRIES {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("Repository state probe cancelled for {}", repo_path.display()),
                None,
                None,
            ));
        }
        let paths = resolve_git_paths(repo_path)?;
        let before_identity = canonicalize_repo_identity(&paths)?;
        let before_fp = sample_repo_state_fingerprint(&paths)?;

        let head_res =
            probe_head_state_with_env_overrides_and_cancel(&paths, env_state, extra_envs, cancel);
        let op_res = probe_operation_state(&paths.git_dir);
        let status_res = match (&head_res, &op_res) {
            (Ok(_), Ok(_)) => Some(run_readonly_porcelain_status(
                &paths, env_state, extra_envs, cancel,
            )),
            _ => None,
        };

        // P1-R6-12 / P1-R7-07：若底层 HEAD CLI 回退或 git status 已返回错误（含取消确认退出或进程树退出未确认 IoError），
        // 必须优先原样返回底层错误，绝不用外层 cancel.is_cancelled() 掩盖进程树终止失败诊断！
        // （无取消时的普通瞬态文件读错误保留给下方 before_fp != after_fp 重试机制处理。）
        if let Err(ref err) = head_res {
            if err.code == crate::ipc::AppErrorCode::Cancelled
                || err
                    .message
                    .contains("process-tree termination was incomplete")
                || cancel.is_some_and(CancellationToken::is_cancelled)
            {
                return Err(head_res.expect_err("head_res checked Err"));
            }
        }
        if let Some(Err(err)) = status_res {
            return Err(err);
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("Repository state probe cancelled for {}", repo_path.display()),
                None,
                None,
            ));
        }

        after_probe_hook(attempt, &paths);

        let after_paths = resolve_git_paths(repo_path)?;
        let after_identity = canonicalize_repo_identity(&after_paths)?;
        if after_paths != paths || after_identity != before_identity {
            if attempt < MAX_STATE_PROBE_RETRIES {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Err(AppError::cancelled(
                        None,
                        format!("Repository state probe cancelled for {}", repo_path.display()),
                        None,
                        None,
                    ));
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return Err(AppError::stale_state(
                format!(
                    "Repository identity drifted while probing {} after {} retries",
                    repo_path.display(),
                    MAX_STATE_PROBE_RETRIES
                ),
                None,
                None,
                None,
            ));
        }

        let after_fp = sample_repo_state_fingerprint(&after_paths)?;
        if before_fp != after_fp {
            if attempt < MAX_STATE_PROBE_RETRIES {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Err(AppError::cancelled(
                        None,
                        format!("Repository state probe cancelled for {}", repo_path.display()),
                        None,
                        None,
                    ));
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return Err(AppError::stale_state(
                format!(
                    "Repository state changed concurrently while probing {} after {} retries",
                    repo_path.display(),
                    MAX_STATE_PROBE_RETRIES
                ),
                None,
                None,
                None,
            ));
        }

        let (head_kind, head_branch, head_oid) = head_res?;
        let (operation_kind, operation_step, operation_total) = op_res?;
        let status = status_res.expect("status probed when head and operation succeed")?;

        let conflict_count = u32::try_from(status.conflict_raw_paths.len()).unwrap_or(u32::MAX);
        let allowed_actions = compute_allowed_actions(
            head_oid.as_deref(),
            operation_kind,
            conflict_count,
            status.has_staged_changes,
            status.has_unstaged_changes,
        );

        return Ok(RepoStateProbe {
            paths: after_paths,
            head_kind,
            head_branch,
            head_oid,
            operation_kind,
            operation_step,
            operation_total,
            conflicted_paths: status.conflicted_paths,
            conflict_raw_paths: status.conflict_raw_paths,
            conflict_count,
            has_staged_changes: status.has_staged_changes,
            has_unstaged_changes: status.has_unstaged_changes,
            allowed_actions,
        });
    }

    Err(AppError::stale_state(
        format!(
            "Repository state remained unstable while probing {}",
            repo_path.display()
        ),
        None,
        None,
        None,
    ))
}

/// 根据仓库状态矩阵与工作区变更摘要计算各操作按钮的精确启用权限
pub fn compute_allowed_actions(
    head_oid: Option<&str>,
    operation_kind: RepoOperationKind,
    conflict_count: u32,
    has_staged_changes: bool,
    has_unstaged_changes: bool,
) -> AllowedActions {
    let in_operation = operation_kind != RepoOperationKind::None;

    AllowedActions {
        has_staged_changes,
        can_commit: conflict_count == 0
            && (has_staged_changes || operation_kind == RepoOperationKind::Merging),
        can_stage: has_unstaged_changes || conflict_count > 0,
        can_unstage: has_staged_changes,
        can_continue_operation: in_operation && conflict_count == 0,
        can_skip_operation: matches!(
            operation_kind,
            RepoOperationKind::Rebasing
                | RepoOperationKind::CherryPicking
                | RepoOperationKind::Reverting
        ),
        can_abort_operation: in_operation,
        can_create_branch_at_head: head_oid.is_some(),
    }
}

/// 校验当前探测快照是否允许执行指定的仓库状态动作，非法或冲突阻塞时返回结构化错误
pub fn validate_state_action(probe: &RepoStateProbe, action: StateAction) -> Result<(), AppError> {
    match action {
        StateAction::Commit => {
            if probe.conflict_count > 0 {
                return Err(AppError::repo_conflict(
                    "Cannot commit while unresolved conflicts exist in the working copy",
                    None,
                    None,
                    None,
                ));
            }
            if !probe.allowed_actions.can_commit {
                return Err(AppError::invalid_input(
                    "Cannot commit without staged changes unless concluding a clean merge",
                ));
            }
            Ok(())
        }
        StateAction::Stage => {
            if !probe.allowed_actions.can_stage {
                return Err(AppError::invalid_input(
                    "No unstaged or conflicted files are available to stage",
                ));
            }
            Ok(())
        }
        StateAction::Unstage => {
            if !probe.allowed_actions.can_unstage {
                return Err(AppError::invalid_input(
                    "No staged changes are available to unstage",
                ));
            }
            Ok(())
        }
        StateAction::CreateBranchAtHead => {
            if !probe.allowed_actions.can_create_branch_at_head {
                return Err(AppError::invalid_input(
                    "Cannot create a branch at an unborn HEAD with no commits",
                ));
            }
            Ok(())
        }
        StateAction::Operation(exit_action) => {
            if probe.operation_kind == RepoOperationKind::None {
                return Err(AppError::invalid_input(
                    "No repository operation (merge/rebase/cherry-pick/revert) is active",
                ));
            }
            match exit_action {
                OperationExitAction::Abort => Ok(()),
                OperationExitAction::Continue => {
                    if probe.conflict_count > 0 {
                        return Err(AppError::repo_conflict(
                            "Cannot continue operation while unresolved conflicts remain",
                            None,
                            None,
                            None,
                        ));
                    }
                    Ok(())
                }
                OperationExitAction::Skip => {
                    if !probe.allowed_actions.can_skip_operation {
                        return Err(AppError::invalid_input(
                            "Current repository operation does not support skipping; resolve conflicts or abort",
                        ));
                    }
                    Ok(())
                }
            }
        }
    }
}
