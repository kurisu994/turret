//! F1 远端跟踪分支顶层协调：简写消歧、写前解析冻结与防漂移复核（refspec 与配置回滚委托子模块）。

use super::branch_ref_check::{
    probe_local_branch_ref_state, resolve_commit_oid_cancellable, LocalBranchRefState,
};
pub(super) use super::branch_remote_config::{
    configure_and_verify_tracked_branch, ensure_no_preexisting_branch_tracking_config,
};
#[cfg(test)]
pub(super) use super::branch_remote_config::{
    evaluate_post_write_tracking_verification, parse_git_config_get_all_null_output,
    TrackedConfigStepHook,
};
pub(super) use super::branch_remote_refspec::{
    parse_remote_fetch_refspecs_from_config_null, resolve_unique_fetch_mapping,
};
pub(super) use super::branch_remote_rollback::finalize_tracked_branch_create_cancellation;
#[cfg(test)]
pub(super) use super::branch_remote_rollback::{
    classify_final_tracking_failure, classify_tracked_create_cancellation, FinalProbeState,
};
use super::branch_validate::validate_track_upstream_start_point_lexical;
use super::write_errors::classify_git_write_error_with_common_dir;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::repo_manager::WriteContext;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;

/// 经写前严格解析与唯一 Fetch refspec 核验后的远端跟踪目标（冻结提交 OID 与上游映射）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedTrackableRemoteRef {
    /// 规范完整远端跟踪引用（例如 `refs/remotes/origin/feature/login`）
    pub full_remote_ref: String,
    /// 唯一匹配该引用的已配置远端名（例如 `origin` 或 `team/upstream`）
    pub remote_name: String,
    /// 远端分支规范引用名（例如 `refs/heads/feature/login`）
    pub merge_ref: String,
    /// 预核验时冻结的目标提交完整 OID（40/64 位小写十六进制）
    pub target_oid: String,
}

/// 纯只读读取当前仓库已配置的全部远端名
async fn list_configured_remotes_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("remote"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git remote cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error_with_common_dir(
            &output,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git remote",
        ));
    }
    let mut remotes: Vec<String> = output
        .stdout_lossy()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect();
    remotes.sort();
    remotes.dedup();
    Ok(remotes)
}

/// 纯只读读取当前仓库生效的全部 `remote.<name>.fetch` refspec 配置
async fn read_effective_remote_fetch_refspecs(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashMap<String, Vec<String>>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git config --list cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error_with_common_dir(
            &output,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git config --list",
        ));
    }
    Ok(parse_remote_fetch_refspecs_from_config_null(&output.stdout))
}

/// 只读探测顶级非 `refs/` 候选引用（`<raw>`）是否存在于当前仓库的 gitdir/commondir 或符号引用中
async fn root_level_ref_candidate_exists(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_name: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    // 1. 先检查 `git symbolic-ref -q -- <raw>`（精确查顶级符号引用，不会展开简写）
    let sym_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("--"),
        OsString::from(raw_name),
    ];
    let sym_cmd = build_readonly_aux_git_command(runner, ctx, &sym_args, extra_envs)?;
    let sym_out = runner
        .run_command(sym_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if sym_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git symbolic-ref cancelled",
            None,
            None,
        ));
    }
    if sym_out.success {
        return Ok(true);
    }
    if sym_out.status_code != Some(1) {
        return Err(classify_git_write_error_with_common_dir(
            &sym_out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git symbolic-ref",
        ));
    }

    // 2. 检查 `$GIT_DIR/<raw>` 与 `$GIT_COMMON_DIR/<raw>` 是否存在松散根级引用文件
    let git_dir = ctx.git_dir.clone();
    let common_dir = ctx.common_dir.clone();
    let rel_name = raw_name.to_string();
    let loose_root_exists = tokio::task::spawn_blocking(move || {
        let mut candidates = vec![git_dir.join(&rel_name)];
        if common_dir != git_dir {
            candidates.push(common_dir.join(&rel_name));
        }
        candidates.into_iter().any(|p| {
            fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() || m.file_type().is_symlink())
        })
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining root-level ref ambiguity check: {err}"
        ))
    })?;

    Ok(loose_root_exists)
}

/// 按 Git `gitrevisions(7)` 6 条规则核对简写远端引用（不含 `refs/remotes/` 前缀）是否与任何竞争候选冲突：
/// 覆盖 `<raw>`、`refs/<raw>`、`refs/tags/<raw>`、`refs/heads/<raw>` 与 `refs/remotes/<raw>/HEAD`。
async fn ensure_shorthand_remote_ref_unambiguous(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_shorthand: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    if root_level_ref_candidate_exists(runner, ctx, raw_shorthand, extra_envs).await? {
        return Err(AppError::invalid_input(format!(
            "远端引用简写 '{raw_shorthand}' 与顶级引用 '{raw_shorthand}' 存在歧义，请使用完整远端引用名 'refs/remotes/{raw_shorthand}'"
        )));
    }

    let competing_candidates = [
        format!("refs/{raw_shorthand}"),
        format!("refs/tags/{raw_shorthand}"),
        format!("refs/heads/{raw_shorthand}"),
        format!("refs/remotes/{raw_shorthand}/HEAD"),
    ];
    for candidate in &competing_candidates {
        let state = probe_local_branch_ref_state(runner, ctx, candidate, extra_envs).await?;
        if state != LocalBranchRefState::Missing {
            return Err(AppError::invalid_input(format!(
                "远端引用简写 '{raw_shorthand}' 与引用 '{candidate}' 存在歧义，请使用完整远端引用名 'refs/remotes/{raw_shorthand}'"
            )));
        }
    }

    Ok(())
}

/// 在写锁内严格解析并核验可跟踪的远端分支引用：
/// - 接受完整远端引用 `refs/remotes/<remote>/<branch>` 或按 `gitrevisions` 证明无歧义的 `<remote>/<branch>`；
/// - 核对所有已配置远端的有效 `remote.<name>.fetch` refspec，仅当唯一双向映射到 `(remote, refs/heads/<branch>)` 时放行；
/// - 拒绝符号引用（如 `refs/remotes/origin/HEAD`、自定义符号引用）、无映射/多映射重叠远端、不存在或未指向有效提交的引用；
/// - 返回冻结的 `ResolvedTrackableRemoteRef`（含目标提交 OID 与唯一上游配置）。
pub(super) async fn resolve_trackable_remote_branch_ref(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_start_point: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<ResolvedTrackableRemoteRef, AppError> {
    validate_track_upstream_start_point_lexical(raw_start_point)?;

    let full_remote_ref = if raw_start_point.starts_with("refs/remotes/") {
        raw_start_point.to_string()
    } else {
        ensure_shorthand_remote_ref_unambiguous(runner, ctx, raw_start_point, extra_envs).await?;
        format!("refs/remotes/{raw_start_point}")
    };

    if !full_remote_ref.starts_with("refs/remotes/") {
        return Err(AppError::invalid_input(format!(
            "远端跟踪分支必须位于 refs/remotes/ 命名空间下（收到 '{full_remote_ref}'）"
        )));
    }

    let configured_remotes = list_configured_remotes_in_write_lock(runner, ctx, extra_envs).await?;
    let fetch_refspecs = read_effective_remote_fetch_refspecs(runner, ctx, extra_envs).await?;
    let (remote_name, merge_ref) =
        resolve_unique_fetch_mapping(&full_remote_ref, &configured_remotes, &fetch_refspecs)?;

    match probe_local_branch_ref_state(runner, ctx, &full_remote_ref, extra_envs).await? {
        LocalBranchRefState::Symbolic(target) => {
            return Err(AppError::invalid_input(format!(
                "不允许基于远端符号引用 '{full_remote_ref}'（指向 '{target}'）创建本地跟踪分支，请选择具体的远端分支"
            )));
        }
        LocalBranchRefState::Missing => {
            return Err(AppError::invalid_input(format!(
                "远端跟踪分支 '{full_remote_ref}' 不存在"
            )));
        }
        LocalBranchRefState::Direct(_) => {}
    }

    let target_oid = resolve_commit_oid_cancellable(runner, ctx, &full_remote_ref, extra_envs)
        .await?
        .ok_or_else(|| {
            AppError::invalid_input(format!("远端跟踪分支 '{full_remote_ref}' 未指向有效提交"))
        })?;

    Ok(ResolvedTrackableRemoteRef {
        full_remote_ref,
        remote_name,
        merge_ref,
        target_oid,
    })
}

/// 写前复核：确认远端跟踪分支在校验后与实际写入前未被外部 Git 进程改写或替换为符号引用，防止静默漂移（P1-02）
pub(super) async fn verify_remote_ref_unchanged_before_write(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    resolved: &ResolvedTrackableRemoteRef,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    match probe_local_branch_ref_state(runner, ctx, &resolved.full_remote_ref, extra_envs).await? {
        LocalBranchRefState::Symbolic(target) => {
            return Err(AppError::stale_state(
                format!(
                    "远端跟踪分支 '{}' 在写前复核时已变为符号引用（指向 '{}'），已中止创建本地跟踪分支，请刷新后重试",
                    resolved.full_remote_ref, target
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "remote_ref_became_symbolic",
                "remoteRef": resolved.full_remote_ref,
                "expectedOid": resolved.target_oid,
                "symbolicTarget": target,
            })));
        }
        LocalBranchRefState::Missing => {
            return Err(AppError::stale_state(
                format!(
                    "远端跟踪分支 '{}' 在写前复核时已不存在，已中止创建本地跟踪分支，请刷新后重试",
                    resolved.full_remote_ref
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "remote_ref_missing_before_write",
                "remoteRef": resolved.full_remote_ref,
                "expectedOid": resolved.target_oid,
            })));
        }
        LocalBranchRefState::Direct(_) => {}
    }

    let current_oid =
        resolve_commit_oid_cancellable(runner, ctx, &resolved.full_remote_ref, extra_envs).await?;
    if current_oid.as_deref() != Some(resolved.target_oid.as_str()) {
        return Err(AppError::stale_state(
            format!(
                "远端跟踪分支 '{}' 在写前复核时指向的提交已变化（预期 {}，实际 {}），已中止创建以防止分支漂移，请刷新后重试",
                resolved.full_remote_ref,
                resolved.target_oid,
                current_oid.as_deref().unwrap_or("<none>")
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_ref_oid_drifted",
            "remoteRef": resolved.full_remote_ref,
            "expectedOid": resolved.target_oid,
            "actualOid": current_oid,
        })));
    }

    Ok(())
}
