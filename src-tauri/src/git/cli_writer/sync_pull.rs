//! Pull 公共入口、带环境变量执行及 Pull 专用 Hook/集成流程。

use super::branch_ref_check::resolve_commit_oid_cancellable;
use super::clone_crypto::run_blocking_hook_propagating_panic;
use super::ignored_tree_check::{
    verify_ignored_worktree_safe_for_operation, IgnoredProtectionMode,
};
use super::ignored_worktree::{
    collect_active_git_operation_markers, collect_ignored_untracked_worktree_paths,
    detect_effective_rebase_merges_for_sync, ensure_no_pull_integration_locks,
    read_git_index_sha256_async,
};
use super::sync_command::build_sync_git_command;
use super::sync_error::{assemble_sync_diagnostic_output, classify_sync_error};
use super::sync_exec::run_sync_git_command;
use super::sync_progress::SyncFrameEmitter;
use super::sync_ref_guard::{
    normalize_and_validate_pure_fetch_source_ref, parse_single_for_merge_fetch_head_oid,
    verify_remote_fetch_refspecs_do_not_target_local_heads,
};
use super::sync_registry::{CancelBridgeGuard, SyncSessionRegistrationGuard, SyncTerminalOutcome};
use super::sync_remote::{
    read_git_config_value_for_sync, resolve_pull_remote_for_sync, validate_sync_remote_name_final,
};
use super::sync_response::{assemble_sync_response_in_write_lock, finalize_sync_error};
use super::write_support::{
    check_cancelled, ensure_no_external_index_lock, merge_git_env_overrides, probe_state_async,
    verify_request_repo_id, verify_write_context_identity_async,
};
use super::SYNC_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::{
    validate_pull_request, AppError, PullRequest, PullStrategy, RepoOperationKind,
    SyncOperationResponse, SyncStreamFrame,
};
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;
use std::sync::Arc;

/// Pull 写队列内部执行结果（保留冲突态与诊断信息，交由上层重扫与 StatusBanner 接管）
struct PullExecOutcome {
    pub(super) has_conflicts: bool,
    pub(super) diagnostic_output: String,
}

/// 在单仓串行写队列内执行远端 Pull（支持 `PullStrategy::Merge` 与 `PullStrategy::Rebase`；
/// 遇到冲突时绝不暗中清理用户改动，同写锁内重扫快照与引用并返回 `has_conflicts: true` 交由 StatusBanner 接管）
pub async fn pull_remote<F>(
    handle: &RepoHandle,
    request: PullRequest,
    on_frame: F,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    pull_remote_with_env(handle, request, on_frame, &[], None).await
}

/// 支持注入受控测试环境变量与外部取消令牌的远端 Pull 入口
pub async fn pull_remote_with_env<F>(
    handle: &RepoHandle,
    request: PullRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    Box::pin(pull_remote_with_env_and_hooks(
        handle, request, on_frame, extra_envs, cancel, None, None,
    ))
    .await
}

#[cfg(test)]
pub(super) async fn pull_remote_with_env_and_hook<F>(
    handle: &RepoHandle,
    request: PullRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    after_fetch_before_integrate_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    Box::pin(pull_remote_with_env_and_hooks(
        handle,
        request,
        on_frame,
        extra_envs,
        cancel,
        after_fetch_before_integrate_hook,
        None,
    ))
    .await
}

pub(super) async fn pull_remote_with_env_and_hooks<F>(
    handle: &RepoHandle,
    request: PullRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    after_fetch_before_integrate_hook: Option<Box<dyn FnOnce() + Send>>,
    before_integrate_dispatch_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    validate_pull_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let session_token = handle.session_token();
    if !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库 '{}' 的会话已关闭或过期，拒绝执行远程 Pull",
                request.repo_id
            ),
            Some(request.operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let operation_id = request.operation_id.trim().to_string();
    let repo_id = request.repo_id.clone();
    let remote_name = request.remote_name.clone();
    let branch_name = request.branch_name.clone();
    let strategy = request.strategy;
    let auth_mode = request.auth_mode;
    let expected_state_version = request.expected_state_version;
    let extra_envs_owned = merge_git_env_overrides(handle.git_env_overrides(), extra_envs);

    let (mut session_guard, reg_cancel, pre_cancelled) = SyncSessionRegistrationGuard::register(
        &operation_id,
        &repo_id,
        session_token.session_generation(),
        cancel,
    )?;
    let mut bridge_guard = CancelBridgeGuard::link(
        cancel,
        Some(&session_token),
        &reg_cancel,
        session_guard.bridge_disarmed_flag(),
    );
    let emitter = Arc::new(SyncFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || reg_cancel.is_cancelled() {
        let (cur_state, cur_index) = handle.current_versions();
        let err = AppError::cancelled(
            Some(operation_id),
            "git pull cancelled before execution",
            Some(cur_state),
            Some(cur_index),
        );
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    let initial_msg = match strategy {
        PullStrategy::Merge => "Pulling remote changes (merge)",
        PullStrategy::Rebase => "Pulling remote changes (rebase)",
    };
    emitter.emit_progress("Pulling", None, Some(initial_msg.to_string()));

    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), None);
    let emitter_for_write = Arc::clone(&emitter);
    let emitter_for_post = Arc::clone(&emitter);
    let reg_cancel_for_write = reg_cancel.clone();
    let finalizer_for_write = session_guard.finalizer();
    let finalizer_for_post = session_guard.finalizer();
    let op_id_for_post = operation_id.clone();
    let session_token_for_post = Arc::clone(&session_token);

    let write_res = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            &session_token,
            Some(&reg_cancel),
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git pull cancelled")?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let pre_probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                let pre_markers = collect_active_git_operation_markers(&ctx.git_dir);
                if pre_probe.operation_kind != RepoOperationKind::None
                    || pre_probe.conflict_count > 0
                    || !pre_markers.is_empty()
                {
                    return Err(AppError::repo_conflict(
                        format!(
                            "Cannot pull while repository is in {:?} state ({} conflicts); resolve or abort the active operation first",
                            pre_probe.operation_kind, pre_probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "pull_blocked_by_active_operation_state",
                        "activeMarkers": pre_markers,
                    })));
                }
                ensure_no_pull_integration_locks(
                    &ctx.git_dir,
                    &ctx.common_dir,
                    pre_probe.head_branch.as_deref(),
                    &ctx.operation_id,
                )?;
                let pre_index_sha256 =
                    read_git_index_sha256_async(&ctx.git_dir, &ctx.operation_id).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());

                // RES-R1-P0-02 / P1-08 / P1-09：统一走两阶段受控 Pull（绝不按 Fetch 前是否存在忽略文件分叉语义）：
                // 1) 严格解析并验证唯一合法远端与纯来源分支引用（拒绝 `:` 映射、`+` 强推、通配符与缺失上游）；
                // 2) 执行纯来源 `git fetch --progress -- <remote> <refs/heads/...>`；
                // 3) 过滤 `not-for-merge` 冻结唯一 `FETCH_HEAD` OID；
                // 4) Fetch 完成后、工作树写入前重新采样被忽略本地文件并执行冲突保护；
                // 5) 按原生 `pull.ff` / `merge.ff` / `pull.rebase` 选项执行精确 OID 合并或变基。
                let (fetch_remote, pure_source_ref) = match (&remote_name, &branch_name) {
                    (Some(r), Some(b)) => {
                        let valid_remote = validate_sync_remote_name_final(r)?;
                        let pure_ref = normalize_and_validate_pure_fetch_source_ref(
                            &runner,
                            &ctx,
                            b,
                            &extra_envs_owned,
                        )
                        .await?;
                        (valid_remote, pure_ref)
                    }
                    (None, Some(b)) => {
                        let valid_remote = resolve_pull_remote_for_sync(
                            &runner,
                            &ctx,
                            pre_probe.head_branch.as_deref(),
                            &extra_envs_owned,
                        )
                        .await?;
                        let pure_ref = normalize_and_validate_pure_fetch_source_ref(
                            &runner,
                            &ctx,
                            b,
                            &extra_envs_owned,
                        )
                        .await?;
                        (valid_remote, pure_ref)
                    }
                    (explicit_remote_opt, None) => {
                        let Some(head_b) = pre_probe.head_branch.as_deref() else {
                            return Err(AppError::invalid_input(
                                "当前处于分离头指针（Detached HEAD）且未指定拉取分支，已拒绝 Pull",
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "detached_head_pull_without_branch",
                            })));
                        };
                        let configured_remote = read_git_config_value_for_sync(
                            &runner,
                            &ctx,
                            &format!("branch.{head_b}.remote"),
                            &extra_envs_owned,
                        )
                        .await?;
                        let configured_merge = read_git_config_value_for_sync(
                            &runner,
                            &ctx,
                            &format!("branch.{head_b}.merge"),
                            &extra_envs_owned,
                        )
                        .await?;
                        let Some(cfg_remote) = configured_remote else {
                            return Err(AppError::invalid_input(format!(
                                "当前分支 '{head_b}' 未配置上游远端（branch.{head_b}.remote），请先设置上游或显式指定远端与分支"
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "missing_pull_upstream",
                                "branch": head_b,
                            })));
                        };
                        if cfg_remote == "." {
                            return Err(AppError::invalid_input(
                                "当前分支的上游远端配置为本地仓库 '.'（跟踪本地分支），拒绝静默降级拉取 origin；请显式指定拉取远端",
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "local_dot_pull_remote",
                                "configSource": "branch.<name>.remote",
                            })));
                        }
                        let valid_remote = validate_sync_remote_name_final(&cfg_remote)?;
                        if let Some(exp_remote) = explicit_remote_opt {
                            let exp_valid = validate_sync_remote_name_final(exp_remote)?;
                            if exp_valid != valid_remote {
                                return Err(AppError::invalid_input(format!(
                                    "显式远端 '{exp_valid}' 与当前分支上游远端 '{valid_remote}' 不一致且未指定分支名，拉取来源不明确"
                                ))
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "ambiguous_pull_remote_without_branch",
                                    "explicitRemote": exp_valid,
                                    "upstreamRemote": valid_remote,
                                })));
                            }
                        }
                        let Some(cfg_merge) = configured_merge else {
                            return Err(AppError::invalid_input(format!(
                                "当前分支 '{head_b}' 未配置上游合并分支（branch.{head_b}.merge），请先设置上游或显式指定远端与分支"
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "missing_pull_upstream",
                                "branch": head_b,
                            })));
                        };
                        let pure_ref = normalize_and_validate_pure_fetch_source_ref(
                            &runner,
                            &ctx,
                            &cfg_merge,
                            &extra_envs_owned,
                        )
                        .await?;
                        (valid_remote, pure_ref)
                    }
                };

                verify_remote_fetch_refspecs_do_not_target_local_heads(
                    &runner,
                    &ctx,
                    &fetch_remote,
                    &extra_envs_owned,
                )
                .await?;

                let fetch_args = vec![
                    OsString::from("fetch"),
                    OsString::from("--progress"),
                    OsString::from("--"),
                    OsString::from(&fetch_remote),
                    OsString::from(&pure_source_ref),
                ];
                let fetch_cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &fetch_args,
                    auth_mode,
                    true,
                    &extra_envs_owned,
                )?;
                let fetch_exec = run_sync_git_command(
                    &ctx.env_state,
                    fetch_cmd,
                    Arc::clone(&emitter_for_write),
                    auth_mode,
                    &reg_cancel_for_write,
                    SYNC_GIT_TIMEOUT,
                )
                .await?;
                if fetch_exec.cleanup_outcome.is_unconfirmed()
                    || fetch_exec.output.cancelled
                    || fetch_exec.output.timed_out
                    || !fetch_exec.output.success
                {
                    return Err(classify_sync_error(
                        &fetch_exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git pull (fetch)",
                    ));
                }

                // 冻结唯一合法 `for-merge` 提交 OID（严格过滤 `not-for-merge`）
                let raw_merge_oid = parse_single_for_merge_fetch_head_oid(&ctx.git_dir)?;
                let fetch_head_oid = resolve_commit_oid_cancellable(
                    &runner,
                    &ctx,
                    &raw_merge_oid,
                    &extra_envs_owned,
                )
                .await?
                .ok_or_else(|| {
                    AppError::invalid_input(
                        "FETCH_HEAD 中的唯一候选提交无法解析为有效提交对象，已拒绝合并/变基",
                    )
                })?;

                if let Some(hook) = after_fetch_before_integrate_hook {
                    run_blocking_hook_propagating_panic(
                        hook,
                        "pull after_fetch_before_integrate_hook",
                    )
                    .await?;
                }

                // RES-R2-P0-02：Fetch 完成后、实际整合（Merge / Rebase）前必须重新核验仓库身份、HEAD、分支、
                // Index 原始字节、操作状态及相关锁；任一漂移立即中止，绝不用 Fetch 前旧 HEAD 跳过保护检查
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git pull cancelled")?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                ensure_no_pull_integration_locks(
                    &ctx.git_dir,
                    &ctx.common_dir,
                    pre_probe.head_branch.as_deref(),
                    &ctx.operation_id,
                )?;
                let mid_probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                let mid_markers = collect_active_git_operation_markers(&ctx.git_dir);
                if mid_probe.operation_kind != RepoOperationKind::None
                    || mid_probe.conflict_count > 0
                    || !mid_markers.is_empty()
                {
                    return Err(AppError::repo_conflict(
                        format!(
                            "Fetch 期间仓库进入进行中操作或冲突状态（{:?}, {} conflicts），已中止 Pull 整合阶段",
                            mid_probe.operation_kind, mid_probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "pull_operation_state_drifted_during_fetch",
                        "activeMarkers": mid_markers,
                    })));
                }
                let mid_index_sha256 =
                    read_git_index_sha256_async(&ctx.git_dir, &ctx.operation_id).await?;
                if mid_probe.head_kind != pre_probe.head_kind
                    || mid_probe.head_branch != pre_probe.head_branch
                    || mid_probe.head_oid != pre_probe.head_oid
                    || mid_index_sha256 != pre_index_sha256
                {
                    return Err(AppError::stale_state(
                        "Fetch 期间仓库 HEAD、当前分支或 Index 发生外部变更，已中止 Pull 整合以防基于过期状态写入",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "pull_state_drifted_during_fetch",
                        "preHeadBranch": pre_probe.head_branch,
                        "midHeadBranch": mid_probe.head_branch,
                        "preHeadOid": pre_probe.head_oid,
                        "midHeadOid": mid_probe.head_oid,
                        "indexDrifted": mid_index_sha256 != pre_index_sha256,
                    }))
                    .sanitize());
                }

                // 预先读取原生 `pull.ff` / `merge.ff` / `pull.rebase` / `rebase.rebaseMerges` 策略，供保护检查与实际执行严格共用
                let (local_args, protection_mode) = match strategy {
                    PullStrategy::Merge => {
                        let pull_ff = read_git_config_value_for_sync(
                            &runner,
                            &ctx,
                            "pull.ff",
                            &extra_envs_owned,
                        )
                        .await?;
                        let effective_ff = match pull_ff {
                            Some(val) => Some(val),
                            None => {
                                read_git_config_value_for_sync(
                                    &runner,
                                    &ctx,
                                    "merge.ff",
                                    &extra_envs_owned,
                                )
                                .await?
                            }
                        };
                        let mut allow_fast_forward = true;
                        let mut args = vec![
                            OsString::from("-c"),
                            OsString::from("core.editor=true"),
                            OsString::from("merge"),
                            OsString::from("--no-overwrite-ignore"),
                            OsString::from("--no-edit"),
                        ];
                        if let Some(ff_val) = effective_ff.as_deref() {
                            match ff_val.trim().to_ascii_lowercase().as_str() {
                                "only" => args.push(OsString::from("--ff-only")),
                                "false" | "no" | "0" | "off" => {
                                    allow_fast_forward = false;
                                    args.push(OsString::from("--no-ff"));
                                }
                                "true" | "yes" | "1" | "on" => args.push(OsString::from("--ff")),
                                _ => {}
                            }
                        }
                        args.push(OsString::from("--"));
                        args.push(OsString::from(&fetch_head_oid));
                        (
                            args,
                            IgnoredProtectionMode::Merge {
                                head_oid: mid_probe.head_oid.clone(),
                                allow_fast_forward,
                            },
                        )
                    }
                    PullStrategy::Rebase => {
                        let pull_rebase = read_git_config_value_for_sync(
                            &runner,
                            &ctx,
                            "pull.rebase",
                            &extra_envs_owned,
                        )
                        .await?;
                        let rebase_merges = detect_effective_rebase_merges_for_sync(
                            &runner,
                            &ctx,
                            pull_rebase.as_deref(),
                            &extra_envs_owned,
                        )
                        .await?;
                        let mut args = vec![
                            OsString::from("-c"),
                            OsString::from("core.editor=true"),
                            OsString::from("rebase"),
                            OsString::from("--no-autostash"),
                        ];
                        if rebase_merges {
                            args.push(OsString::from("--rebase-merges"));
                        } else {
                            args.push(OsString::from("--no-rebase-merges"));
                        }
                        args.push(OsString::from("--"));
                        args.push(OsString::from(&fetch_head_oid));
                        (
                            args,
                            IgnoredProtectionMode::Rebase {
                                head_oid: mid_probe.head_oid.clone(),
                                rebase_merges,
                            },
                        )
                    }
                };

                // RES-R1-P0-02 / RES-R2-P0-02 / NARROW-P0-03：不再依赖过期采样跳过保护；
                // 先采样被忽略本地文件并完成保护推演，随后在实际派发整合命令前再做最终身份/HEAD/分支/Index/操作状态/忽略文件复核。
                let op_label = match strategy {
                    PullStrategy::Merge => "git pull --no-rebase",
                    PullStrategy::Rebase => "git pull --rebase",
                };
                let ignored_paths =
                    collect_ignored_untracked_worktree_paths(&runner, &ctx, &extra_envs_owned)
                        .await?;
                verify_ignored_worktree_safe_for_operation(
                    &runner,
                    &ctx,
                    &ignored_paths,
                    &fetch_head_oid,
                    &protection_mode,
                    op_label,
                    &extra_envs_owned,
                )
                .await?;

                if let Some(hook) = before_integrate_dispatch_hook {
                    run_blocking_hook_propagating_panic(
                        hook,
                        "pull before_integrate_dispatch_hook",
                    )
                    .await?;
                }

                // NARROW-P0-03：紧邻实际 Merge/Rebase 命令派发前执行最终一致性复核，彻底关闭 Fetch 重验与整合派发间的漂移窗口
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git pull cancelled")?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                ensure_no_pull_integration_locks(
                    &ctx.git_dir,
                    &ctx.common_dir,
                    pre_probe.head_branch.as_deref(),
                    &ctx.operation_id,
                )?;
                let final_probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                let final_markers = collect_active_git_operation_markers(&ctx.git_dir);
                if final_probe.operation_kind != RepoOperationKind::None
                    || final_probe.conflict_count > 0
                    || !final_markers.is_empty()
                {
                    return Err(AppError::repo_conflict(
                        format!(
                            "整合派发前仓库进入进行中操作或冲突状态（{:?}, {} conflicts），已中止 Pull 整合阶段",
                            final_probe.operation_kind, final_probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "pull_operation_state_drifted_before_integrate",
                        "activeMarkers": final_markers,
                    })));
                }
                let final_index_sha256 =
                    read_git_index_sha256_async(&ctx.git_dir, &ctx.operation_id).await?;
                if final_probe.head_kind != pre_probe.head_kind
                    || final_probe.head_branch != pre_probe.head_branch
                    || final_probe.head_oid != pre_probe.head_oid
                    || final_index_sha256 != pre_index_sha256
                {
                    return Err(AppError::stale_state(
                        "Fetch 重验后至实际整合派发前仓库 HEAD、当前分支或 Index 发生外部变更，已中止 Pull 整合以防基于过期采样写入",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "pull_state_drifted_before_integrate",
                        "preHeadBranch": pre_probe.head_branch,
                        "finalHeadBranch": final_probe.head_branch,
                        "preHeadOid": pre_probe.head_oid,
                        "finalHeadOid": final_probe.head_oid,
                        "indexDrifted": final_index_sha256 != pre_index_sha256,
                    }))
                    .sanitize());
                }
                let final_ignored_paths =
                    collect_ignored_untracked_worktree_paths(&runner, &ctx, &extra_envs_owned)
                        .await?;
                if final_ignored_paths != ignored_paths {
                    verify_ignored_worktree_safe_for_operation(
                        &runner,
                        &ctx,
                        &final_ignored_paths,
                        &fetch_head_oid,
                        &protection_mode,
                        op_label,
                        &extra_envs_owned,
                    )
                    .await?;
                }
                let local_cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &local_args,
                    auth_mode,
                    true,
                    &extra_envs_owned,
                )?;
                let exec = run_sync_git_command(
                    &ctx.env_state,
                    local_cmd,
                    emitter_for_write,
                    auth_mode,
                    &reg_cancel_for_write,
                    SYNC_GIT_TIMEOUT,
                )
                .await?;

                let raw_stderr = exec.output.stderr_lossy();
                let raw_stdout = exec.output.stdout_lossy();
                let diagnostic_output = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);

                if exec.cleanup_outcome.is_unconfirmed()
                    || exec.output.cancelled
                    || exec.output.timed_out
                {
                    return Err(classify_sync_error(
                        &exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git pull",
                    ));
                }

                if !exec.output.success {
                    // 冲突场景绝不暗中清理用户改动：通过权威状态探针确认 Merge/Rebase 冲突态后交由 StatusBanner 接管
                    let post_probe = probe_state_async(
                        &ctx.worktree_root,
                        &ctx.env_state,
                        &ctx.git_env_overrides,
                    )
                    .await?;
                    let entered_conflict_state = post_probe.conflict_count > 0
                        || matches!(
                            post_probe.operation_kind,
                            RepoOperationKind::Merging | RepoOperationKind::Rebasing
                        );
                    if entered_conflict_state {
                        finalizer_for_write.mark_finalizing();
                        return Ok(PullExecOutcome {
                            has_conflicts: true,
                            diagnostic_output,
                        });
                    }
                    return Err(classify_sync_error(
                        &exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git pull",
                    ));
                }

                finalizer_for_write.mark_finalizing();
                Ok(PullExecOutcome {
                    has_conflicts: false,
                    diagnostic_output,
                })
            },
            move |pull_exec, snapshot, rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                let assembled = assemble_sync_response_in_write_lock(
                    handle,
                    &session_token_for_post,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                    false,
                    pull_exec.has_conflicts,
                    pull_exec.diagnostic_output,
                    &emitter_for_post,
                )
                .await?;
                Ok(assembled)
            },
        )
        .await;

    bridge_guard.disarm();
    match write_res {
        Ok(outcome) => {
            session_guard.finish(SyncTerminalOutcome::Completed);
            Ok(outcome.value)
        }
        Err(err) => Err(finalize_sync_error(err, &emitter, &mut session_guard)),
    }
}
