//! History Reset 串行写引擎（Soft / Mixed / Hard）：
//! - 入口第一时间冻结队列验收时对应的已发布 HEAD（类型/分支/OID）与 Index 指纹，严禁在耗时校验后重新采集为合法基线（W3A-R2-P0-03）；
//! - Hard 模式全面覆盖所有已跟踪文件（含树间未变化文件）与目标新增路径，单次读取完成字节校验与指纹构建并拒绝不可验证指纹（W3A-R2-P0-04）；
//! - 保护现有 gitlink、已初始化子模块与嵌套仓库不被类型转换覆盖，并显式传入 `-c submodule.recurse=false` + `--no-recurse-submodules`（W3A-R2-P0-09）；
//! - 全程复用冻结物理目录节点身份（`FileIdentity`）防同路径替换物理仓库（W3A-R2-P0-10）；
//! - 区分启动前/启动后取消语义（W3A-R2-P1-14），写后重扫失败保留精确结论（W3A-R2-P1-06）。

use super::history_ops::verify_commit_and_read_parents_in_write_lock;
use super::history_reset_guard::{
    verify_and_capture_hard_reset_baselines, verify_hard_reset_baselines_before_spawn_sync,
    HardResetPreSpawnBaselines,
};
#[cfg(test)]
use super::history_revert::HistoryBeforeSpawnHook;
use super::ignored_worktree::{
    collect_active_git_operation_markers, ensure_no_pull_integration_locks,
};
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error, collect_protected_worktree_paths,
    enrich_post_write_rescan_failure_with_status, enrich_spawned_abnormal_output_error,
    enrich_spawned_process_failure_error, ensure_active_wave3a_session,
    ensure_wave3a_session_before_delivery, find_tree_conflicts_with_protected_paths,
    is_abnormal_spawned_write_output, probe_disk_head_exact_sync,
    verify_handle_live_identity_async, verify_handle_live_identity_sync, WriteCompletionStatus,
};
use super::write_errors::classify_git_write_error_with_common_dir;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    probe_state_async_cancellable, verify_request_repo_id,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader;
use crate::ipc::{
    validate_reset_commit_request, AppError, HeadKind, RepoOperationKind, ResetCommitRequest,
    ResetCommitResponse, ResetMode,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};

/// 测试专用 Reset 多阶段竞态与重扫失败钩子（允许在真实漏洞窗口精确注入外部变动）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ResetTestHooks {
    /// 位于入口冻结已发布基线之后、目标提交耗时校验期间/之后（覆盖 W3A-R2-P0-03 切换同 OID 分支漏洞窗口）
    pub(crate) during_target_verify: Option<HistoryBeforeSpawnHook>,
    /// 位于所有工作区与保护预检完成之后、临写前 `pre_spawn_check` 之前（覆盖 W3A-R2-P0-04 / P0-10 最后窗口）
    pub(crate) before_spawn: Option<HistoryBeforeSpawnHook>,
    /// 位于写后重扫完成后、发布前（覆盖 W3A-R2-P1-06 真实重扫失败）
    pub(crate) post_rescan: Option<HistoryBeforeSpawnHook>,
}

/// 在不可变仓库会话令牌约束下按 Soft / Mixed / Hard 模式重置当前分支至 `targetCommitOid`
pub async fn reset_commit_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ResetCommitRequest,
    cancel: Option<&CancellationToken>,
) -> Result<ResetCommitResponse, AppError> {
    reset_commit_internal(handle, session_token, request, cancel, None).await
}

#[cfg(test)]
pub(super) async fn reset_commit_with_before_spawn_hook(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ResetCommitRequest,
    cancel: Option<&CancellationToken>,
    before_spawn_hook: Option<HistoryBeforeSpawnHook>,
) -> Result<ResetCommitResponse, AppError> {
    let hooks = before_spawn_hook.map(|h| ResetTestHooks {
        before_spawn: Some(h),
        ..Default::default()
    });
    reset_commit_internal(handle, session_token, request, cancel, hooks).await
}

#[cfg(test)]
pub(crate) async fn reset_commit_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ResetCommitRequest,
    cancel: Option<&CancellationToken>,
    hooks: ResetTestHooks,
) -> Result<ResetCommitResponse, AppError> {
    reset_commit_internal(handle, session_token, request, cancel, Some(hooks)).await
}

async fn reset_commit_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ResetCommitRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] hooks: Option<ResetTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<ResetCommitResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_reset_commit_request(&request)?;
    let operation_id = request.operation_id.clone();
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &operation_id,
        "提交 Reset",
    )?;

    #[cfg(test)]
    let (during_target_verify_hook, before_spawn_hook, post_rescan_hook) = match hooks {
        Some(h) => (h.during_target_verify, h.before_spawn, h.post_rescan),
        None => (None, None, None),
    };

    let target_oid_lower = request.target_commit_oid.to_ascii_lowercase();
    let expected_head_lower = request.expected_head_oid.to_ascii_lowercase();
    let mode = request.mode;
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone()).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let write_closure = move |ctx: WriteContext| async move {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "git reset 操作已取消",
        )?;
        ensure_active_wave3a_session(
            handle_ref,
            session_token,
            &ctx.repo_id,
            &ctx.operation_id,
            "提交 Reset",
        )?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
        // W3A-R2-P0-10：复用冻结物理节点身份（FileIdentity）复核
        verify_handle_live_identity_async(handle_ref, &ctx).await?;

        // W3A-R2-P0-03：入口第一时间冻结队列接受请求时对应的已发布快照 HEAD（类型/分支/OID）与 Index 指纹！
        // 后续任何耗时验证前后及最终 spawn 前，一律与这组原始确认基线比对，绝不重新采集外部变化后的状态作为合法基线！
        let confirmed_snapshot = handle_ref.latest_snapshot();
        let confirmed_index_fp = handle_ref.latest_index_fingerprint();
        let confirmed_head_kind = confirmed_snapshot.head_kind;
        let confirmed_head_branch = confirmed_snapshot.head_branch.clone();

        if confirmed_snapshot.operation_kind != RepoOperationKind::None
            || confirmed_snapshot.conflict_count > 0
            || !collect_active_git_operation_markers(&ctx.git_dir).is_empty()
        {
            return Err(AppError::repo_conflict(
                format!(
                    "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再执行 Reset",
                    confirmed_snapshot.operation_kind, confirmed_snapshot.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        if confirmed_head_kind == HeadKind::Unborn || confirmed_snapshot.head_oid.is_none() {
            return Err(AppError::invalid_input(
                "当前仓库处于未出生（Unborn）状态且尚无提交，无法执行 Reset",
            ));
        }
        let previous_head_oid = confirmed_snapshot.head_oid.clone().unwrap_or_default();
        if previous_head_oid != expected_head_lower {
            return Err(AppError::stale_state(
                format!(
                    "当前 HEAD 已发生变化（预期 {expected_head_lower}，实际 {previous_head_oid}），已拒绝执行 Reset，请刷新后重新确认"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());

        // 执行耗时目标提交对象校验
        let _parents = verify_commit_and_read_parents_in_write_lock(
            &runner,
            &ctx,
            &target_oid_lower,
            &extra_envs,
        )
        .await?;

        // 真实漏洞窗口测试钩子：位于耗时目标提交校验期间/之后，绝不放在重采基线之后（W3A-R2-P0-03）
        #[cfg(test)]
        if let Some(hook) = during_target_verify_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Reset 目标校验期测试钩子失败: {err}"))
            })?;
        }

        // 耗时校验完成后立即对照原始冻结基线复核（绝不覆盖 confirmed_head_branch / confirmed_index_fp！）
        let probe = probe_state_async_cancellable(
            &ctx.worktree_root,
            &ctx.env_state,
            &ctx.git_env_overrides,
            ctx.cancel.as_ref(),
            &ctx.operation_id,
        )
        .await?;
        let active_markers = collect_active_git_operation_markers(&ctx.git_dir);
        if probe.operation_kind != RepoOperationKind::None
            || probe.conflict_count > 0
            || !active_markers.is_empty()
        {
            return Err(AppError::repo_conflict(
                format!(
                    "仓库在 Reset 预检期间进入 {:?} 状态（{} 个未解决冲突），已中止执行",
                    probe.operation_kind, probe.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        if probe.head_kind != confirmed_head_kind
            || probe.head_branch != confirmed_head_branch
            || probe.head_oid.as_deref() != Some(previous_head_oid.as_str())
        {
            return Err(AppError::stale_state(
                "Reset 预检期间检测到 HEAD 类型、当前分支或提交发生外部漂移，已拒绝执行以防重置错误分支，请刷新后重试",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        let mid_index_fp = reader::compute_index_fingerprint(&ctx.git_dir)?;
        if !mid_index_fp.content_equals(&confirmed_index_fp) {
            return Err(AppError::stale_state(
                "Reset 预检期间检测到暂存区发生外部变动，已拒绝执行，请刷新后重试",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        // W3A-R2-P0-04 / W3A-R2-P0-09 / W3A-R4-P1-02：Hard 模式下全面保护未跟踪/被忽略文件、子模块 gitlink 类型转换及所有工作区字节，
        // 同时为合法“已跟踪非目录→目录”转换登记可替换祖先，避免存在无关未跟踪/被忽略文件时全树扫描因 ENOTDIR 误拒
        let hard_baselines = if mode == ResetMode::Hard {
            let mut protected =
                collect_protected_worktree_paths(&runner, &ctx, true, true, &extra_envs).await?;
            if !protected.is_empty() {
                protected
                    .populate_replaceable_tracked_non_dirs_from_index(&runner, &ctx, &extra_envs)
                    .await?;
                let conflicts = find_tree_conflicts_with_protected_paths(
                    &runner,
                    &ctx,
                    &target_oid_lower,
                    &protected,
                    &extra_envs,
                )
                .await?;
                if !conflicts.is_empty() {
                    let blocking: Vec<String> = conflicts.into_iter().collect();
                    let preview = blocking
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(AppError::repo_conflict(
                        format!(
                            "执行 Hard Reset 将覆盖工作区中的未跟踪或被忽略本地文件/目录（{preview}），已拒绝执行以保护本地内容"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "hard_reset_would_overwrite_untracked_or_ignored",
                        "conflictingPaths": blocking,
                    })));
                }
            }

            verify_and_capture_hard_reset_baselines(
                handle_ref,
                &confirmed_snapshot,
                &runner,
                &ctx,
                &previous_head_oid,
                &target_oid_lower,
                &extra_envs,
            )
            .await?
        } else {
            HardResetPreSpawnBaselines::default()
        };

        // d04 撤销支持：Reset 写前捕获原 HEAD、Index 及 Hard 模式下被清空的未暂存 tracked 改动
        let undo_pre = crate::undo_stack::capture_reset_pre_state(
            handle_ref,
            &ctx,
            mode,
            &target_oid_lower,
            ctx.cancel.as_ref(),
        )
        .await?;

        #[cfg(test)]
        if let Some(hook) = before_spawn_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Reset 临写前竞态测试钩子失败: {err}"))
            })?;
        }

        let mode_flag = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        let commit_expr = format!("{target_oid_lower}^{{commit}}");
        // 双重显式关闭子模块递归（`-c submodule.recurse=false` + `--no-recurse-submodules`）
        let args = [
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("submodule.recurse=false"),
            OsString::from("reset"),
            OsString::from("--no-recurse-submodules"),
            OsString::from(mode_flag),
            OsString::from(&commit_expr),
        ];

        let cmd = build_write_git_command_with_auth_and_envs(
            &runner,
            &ctx,
            &args,
            true,
            AuthMode::BackgroundNonInteractive,
            &extra_envs,
        )?;
        let spawned_flag = AtomicBool::new(false);
        let output = match runner
            .run_command_tracking_spawn_with_post_spawn(
                cmd,
                ctx.cancel.as_ref(),
                Some(WRITE_GIT_TIMEOUT),
                Some(&spawned_flag),
                || {
                    check_cancelled(
                        ctx.cancel.as_ref(),
                        &ctx.operation_id,
                        &format!("git reset {mode_flag} 操作已取消"),
                    )?;
                    // W3A-R2-P0-10：校验冻结物理目录节点身份（FileIdentity）防同路径目录替换
                    verify_handle_live_identity_sync(handle_ref, &ctx)?;
                    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                    ensure_no_pull_integration_locks(
                        &ctx.git_dir,
                        &ctx.common_dir,
                        confirmed_head_branch.as_deref(),
                        &ctx.operation_id,
                    )?;
                    if !collect_active_git_operation_markers(&ctx.git_dir).is_empty() {
                        return Err(AppError::repo_conflict(
                            "启动 Reset 前检测到仓库进入进行中操作，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    // W3A-R2-P0-03：始终对照最初确认冻结的 HEAD 类型/分支/OID 与 Index 指纹
                    let (live_kind, live_branch, live_oid) =
                        probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir)?;
                    if live_kind != confirmed_head_kind
                        || live_branch != confirmed_head_branch
                        || live_oid.as_deref() != Some(previous_head_oid.as_str())
                    {
                        return Err(AppError::stale_state(
                            "启动 Reset 前检测到 HEAD 分支或提交已发生外部漂移，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let live_idx = reader::compute_index_fingerprint(&ctx.git_dir)?;
                    if !live_idx.content_equals(&confirmed_index_fp) {
                        return Err(AppError::stale_state(
                            "启动 Reset 前检测到暂存区已发生外部变动，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    if mode == ResetMode::Hard {
                        verify_hard_reset_baselines_before_spawn_sync(&ctx, &hard_baselines)?;
                    }
                    acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "提交 Reset")
                },
                || {},
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                return Err(enrich_spawned_process_failure_error(
                    err,
                    &ctx.operation_id,
                    &format!("git reset {mode_flag}"),
                    "reset_commit",
                    spawned_flag.load(Ordering::Acquire),
                    None,
                ));
            }
        };
        if output.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                &format!("git reset {mode_flag}"),
                spawned_flag.load(Ordering::Acquire),
            ));
        }
        if is_abnormal_spawned_write_output(&output) {
            return Err(enrich_spawned_abnormal_output_error(
                &output,
                &ctx.operation_id,
                &format!("git reset {mode_flag}"),
                &format!("提交 Reset（{mode_flag}）"),
                "reset_commit",
                spawned_flag.load(Ordering::Acquire),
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
                &format!("git reset {mode_flag}"),
            ));
        }

        let finalize_res =
            crate::undo_stack::finalize_reset_undo_record(handle_ref, &ctx, undo_pre).await;
        let undo_outcome =
            crate::undo_stack::capture::flatten_finalize_outcome("提交 Reset", finalize_res);
        Ok((previous_head_oid, target_oid_lower, undo_outcome))
    };

    let post_closure =
        move |(previous_head_oid, new_head_oid, undo_outcome): (
            String,
            String,
            Result<Option<crate::undo_stack::types::UndoRecord>, String>,
        ),
              snapshot,
              rescan_err: Option<AppError>| async move {
            let known_outcome = serde_json::json!({
                "previousHeadOid": previous_head_oid,
                "newHeadOid": new_head_oid,
                "mode": mode,
            });
            // W3A-R3-P1-05：最终交付响应前零 await 复核不可变会话令牌，严禁向已关闭/换代会话交付过期快照
            if let Err(session_err) = ensure_wave3a_session_before_delivery(
                handle_ref,
                session_token,
                &op_id_for_post,
                "reset_commit",
                "提交 Reset",
                WriteCompletionStatus::Succeeded,
                known_outcome.clone(),
                rescan_err.as_ref(),
                None,
            ) {
                // R2-13：Reset 已生效但会话交付检查失败，先使旧撤销栈失效
                crate::undo_stack::capture::commit_captured_undo_outcome(
                    handle_ref,
                    Err("提交 Reset 已生效但仓库会话已关闭，已清理过期撤销栈顶".to_string()),
                );
                return Err(session_err);
            }
            if let Some(err) = rescan_err {
                // R2-13：Reset 已生效但写后重扫失败，必须立即使旧撤销栈失效，防止展示或重放陈旧栈顶
                crate::undo_stack::capture::commit_captured_undo_outcome(
                    handle_ref,
                    Err("提交 Reset 已生效但写后重扫失败，已跳过撤销记录并清理过期撤销栈顶"
                        .to_string()),
                );
                return Err(enrich_post_write_rescan_failure_with_status(
                    err,
                    &op_id_for_post,
                    &snapshot,
                    "reset_commit",
                    WriteCompletionStatus::Succeeded,
                    known_outcome,
                    None,
                ));
            }
            crate::undo_stack::capture::commit_captured_undo_outcome(handle_ref, undo_outcome);
            let resp = ResetCommitResponse {
                operation_id: op_id_for_post,
                snapshot: snapshot.clone(),
                previous_head_oid,
                new_head_oid,
                mode,
            };
            Ok((resp, snapshot))
        };

    #[cfg(test)]
    let outcome = if post_rescan_hook.is_some() {
        handle
            .execute_write_for_session_with_post_publish_and_rescan_hook_for_test(
                write_req,
                session_token,
                cancel,
                write_closure,
                post_closure,
                post_rescan_hook,
            )
            .await?
    } else {
        handle
            .execute_write_for_session_with_post_publish(
                write_req,
                session_token,
                cancel,
                write_closure,
                post_closure,
            )
            .await?
    };

    #[cfg(not(test))]
    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            write_closure,
            post_closure,
        )
        .await?;

    Ok(outcome.value)
}
