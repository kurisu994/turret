//! History Revert 串行写引擎（发起 / 继续 / 中止）：
//! - 入口第一时间冻结队列接受请求时对应的已发布 HEAD（类型/分支/OID）、Index 指纹与（Continue/Abort 时的）原 Revert sequencer 身份，
//!   绝不在耗时校验后重新采集外部变动作为合法基线（W3A-R2-P0-03）；
//! - 全程复用冻结物理目录节点身份（`FileIdentity`）防同路径物理仓库替换（W3A-R2-P0-10）；
//! - 精准分类取消（区分启动前/启动后，W3A-R2-P1-14）、超时、外部锁、trace2 Hook 失败、结构化致命错误与真实冲突（W3A-R2-P1-05）；
//! - 主命令完成后保留摘要证据 OID 与回退 HEAD OID 区别，回退路径经写后权威快照复核一致才确认（W3A-R2-P1-07）；
//! - 主写入成功后探针或重扫失败保留精确完成态与最后已知快照元信息，绝不把旧快照 HEAD 冒充当前 HEAD（W3A-R2-P1-06）。

use super::branch_errors::classify_branch_write_error_with_common_dir;
use super::commit_oid::{
    assemble_sanitized_hook_failure_detail, parse_trace2_sequencer_hook_failure_evidence,
    read_commit_object_parents, resolve_created_commit_oid, HookFailureEvidence,
};
use super::history_ops::verify_commit_and_read_parents_in_write_lock;
use super::history_revert_continue_guard::ensure_revert_continue_does_not_overwrite_untracked_or_ignored;
use super::history_revert_guard::{
    capture_revert_sequencer_identity_sync, ensure_clean_index_and_tracked_worktree_for_revert,
    ensure_revert_abort_does_not_overwrite_untracked_or_ignored,
    ensure_revert_does_not_overwrite_untracked_or_ignored,
};
use super::ignored_worktree::{
    collect_active_git_operation_markers, ensure_no_pull_integration_locks,
};
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error,
    detect_fatal_or_secondary_failure_reason, enrich_post_write_rescan_failure_with_status,
    enrich_spawned_abnormal_output_error, enrich_spawned_process_failure_error,
    ensure_active_wave3a_session, ensure_wave3a_session_before_delivery,
    is_abnormal_spawned_write_output, merge_sanitized_error_details, probe_disk_head_exact_sync,
    verify_frozen_path_presences_sync, verify_handle_live_identity_async,
    verify_handle_live_identity_sync, PostWriteConflictState, WriteCompletionStatus,
};
use super::write_errors::{
    classify_git_write_error_with_common_dir, detect_external_lock_considering_conflicts,
};
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, probe_state_async_cancellable, verify_request_repo_id,
};
use super::{COMMIT_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader;
use crate::ipc::{
    validate_revert_abort_request, validate_revert_commit_request,
    validate_revert_continue_request, AppError, HeadKind, RepoOperationKind, RepoSnapshot,
    RevertAbortRequest, RevertCommitRequest, RevertCommitResponse, RevertContinueRequest,
};
use crate::platform::{AuthMode, ExclusiveTempDir};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};

/// Revert 写队列内部执行结论（严格区分三态冲突探测、摘要确认 OID、回退观测 HEAD OID 与 Abort 预期恢复目标 OID，保留写后探针错误）
struct RevertExecOutcome {
    conflict_state: PostWriteConflictState,
    expects_created_commit: bool,
    verified_created_commit_oid: Option<String>,
    fallback_head_oid: Option<String>,
    expected_abort_target_oid: Option<String>,
    diagnostic_output: Option<String>,
    post_probe_error: Option<String>,
}

/// 测试专用：在耗时校验期间、临写前、写后探针前、OID 解析后与重扫发布前注入确定性屏障
#[cfg(test)]
pub(super) type HistoryBeforeSpawnHook = Box<dyn FnOnce() + Send + 'static>;

#[cfg(test)]
#[derive(Default)]
pub(super) struct RevertTestHooks {
    /// 位于干净工作区检查通过后、受保护路径检查之前（覆盖 W3A-R2-P0-03 原 400->410 行暂存漏洞窗口）
    pub(super) after_clean_check_before_protected: Option<HistoryBeforeSpawnHook>,
    /// 位于临写前零 await `pre_spawn_check` 之前
    pub(super) before_spawn: Option<HistoryBeforeSpawnHook>,
    /// 位于主写命令成功返回之后、写后探针/重扫之前（用于验证 W3A-R2-P1-06 / P1-07 / W3A-R3-P1-04）
    pub(super) after_exec_before_post_probe: Option<HistoryBeforeSpawnHook>,
    /// 仅在传给 `resolve_created_commit_oid` 的 stdout 处受控置空，保证真实 `git revert` 走入 fallback HEAD 采集路径（W3A-R3-P1-09）
    pub(super) suppress_commit_summary_stdout: bool,
    /// 位于 `resolve_created_commit_oid`（及 continue 冲突探针）返回后、进入 `handle_write_core` 权威重扫之前（W3A-R3-P1-09 / W3A-R3-P1-04）
    pub(super) after_oid_resolve_before_rescan: Option<HistoryBeforeSpawnHook>,
    /// 位于写后重扫完成后、发布之前（用于注入真实强制重扫失败或交付前关仓，W3A-R2-P1-06 / W3A-R3-P1-05）
    pub(super) post_rescan: Option<HistoryBeforeSpawnHook>,
}

fn append_note(existing: Option<String>, note: String) -> Option<String> {
    match existing {
        Some(prev) if !prev.trim().is_empty() => Some(format!("{prev}\n{note}")),
        _ => Some(note),
    }
}

/// 在写后重扫结束后统一结算 Revert 冲突态、新建提交 OID 与交付前会话复核（W3A-R2-P1-07 / W3A-R3-P1-04 / W3A-R3-P1-05）：
/// - 重扫失败时：按三态冲突结果输出精确完成状态（`Unknown` 走 `OutcomeUnknown` 且 `hasConflicts = null`），并先执行交付前零 await 会话复核；
/// - 重扫成功时：优先采用权威 `snapshot.conflict_count > 0` 作为最终 `has_conflicts`（并保留探针失败诊断）；
/// - 摘要解析并经父链校验的 `verified_created_commit_oid` 直接确认；
/// - 回退路径 `fallback_head_oid` 仅在与写后权威 `snapshot.head_oid` 严格一致时确认，
///   不一致时绝不声明已确认，返回 `created_commit_oid = None` 并附明确未确认诊断；
/// - 交付成功响应前零 await 复核不可变会话令牌，若会话已关闭则拒绝交付过期快照但完整保留确定写入结论。
#[allow(clippy::too_many_arguments)]
fn finalize_revert_response_after_rescan(
    session_guard: Option<(&RepoHandle, &RepoSessionToken)>,
    op_id: String,
    action_name: &str,
    op_label: &str,
    exec_outcome: RevertExecOutcome,
    snapshot: RepoSnapshot,
    rescan_err: Option<AppError>,
) -> Result<(RevertCommitResponse, RepoSnapshot), AppError> {
    let merged_probe_error = exec_outcome
        .post_probe_error
        .as_deref()
        .or_else(|| exec_outcome.conflict_state.probe_error());

    if let Some(err) = rescan_err {
        let completion_status = match &exec_outcome.conflict_state {
            PostWriteConflictState::Clean => WriteCompletionStatus::Succeeded,
            PostWriteConflictState::Conflicts => WriteCompletionStatus::PartialWithConflicts,
            PostWriteConflictState::Unknown { .. } => WriteCompletionStatus::OutcomeUnknown,
        };
        let commit_confirmed = exec_outcome.verified_created_commit_oid.is_some();
        let known_outcome = serde_json::json!({
            "hasConflicts": exec_outcome.conflict_state.known_bool(),
            "conflictState": exec_outcome.conflict_state.as_str(),
            "createdCommitOid": exec_outcome.verified_created_commit_oid,
            "commitIdentityConfirmed": commit_confirmed,
            "unconfirmedFallbackHeadOid": if commit_confirmed { None } else { exec_outcome.fallback_head_oid },
            "aborted": action_name == "revert_abort",
            "expectedAbortTargetOid": exec_outcome.expected_abort_target_oid,
            "diagnosticOutput": exec_outcome.diagnostic_output,
        });
        if let Some((handle, token)) = session_guard {
            ensure_wave3a_session_before_delivery(
                handle,
                token,
                &op_id,
                action_name,
                op_label,
                completion_status,
                known_outcome.clone(),
                Some(&err),
                merged_probe_error,
            )?;
        }
        return Err(enrich_post_write_rescan_failure_with_status(
            err,
            &op_id,
            &snapshot,
            action_name,
            completion_status,
            known_outcome,
            merged_probe_error,
        ));
    }

    // 权威重扫已成功：优先以权威快照的未合并计数作为最终 `has_conflicts`
    let final_has_conflicts = snapshot.conflict_count > 0;
    let mut diag = exec_outcome.diagnostic_output;
    if let Some(probe_err) = exec_outcome.conflict_state.probe_error() {
        let already_included = diag.as_deref().is_some_and(|d| d.contains(probe_err));
        if !already_included {
            diag = append_note(
                diag,
                format!(
                    "{op_label}写后状态探针失败（{probe_err}），已改由写后权威重扫结果裁定当前冲突状态"
                ),
            );
        }
    }

    let resolved_expects_commit = if final_has_conflicts {
        false
    } else if exec_outcome.expects_created_commit {
        true
    } else {
        matches!(
            exec_outcome.conflict_state,
            PostWriteConflictState::Unknown { .. }
        ) && action_name == "revert_continue"
            && snapshot.operation_kind == RepoOperationKind::None
    };

    let created_commit_oid = if !resolved_expects_commit || final_has_conflicts {
        None
    } else if let Some(verified) = exec_outcome.verified_created_commit_oid {
        Some(verified)
    } else if let Some(fb) = exec_outcome.fallback_head_oid {
        if snapshot.head_oid.as_deref() == Some(fb.as_str()) {
            Some(fb)
        } else {
            diag = append_note(
                diag,
                "提示：Revert 提交已创建，但摘要未解析且命令结束瞬间读取的 HEAD 与写后权威重扫结果不一致，提交身份未确认，请查看最新历史核实"
                    .to_string(),
            );
            None
        }
    } else {
        diag = append_note(
            diag,
            "提示：Revert 提交已完成，但未能从输出或写后状态可靠确认新建提交 OID，请查看最新历史核实"
                .to_string(),
        );
        None
    };

    // W3A-R7-P1-01：Revert Abort 写后必须对照解析出的恢复目标 OID 与权威快照 HEAD，绝不把未实际回退的结果当作成功交付
    if action_name == "revert_abort" {
        if let Some(ref expected_target) = exec_outcome.expected_abort_target_oid {
            let actual_head = snapshot.head_oid.as_deref();
            let head_rewound = actual_head
                .is_some_and(|head| head.eq_ignore_ascii_case(expected_target.as_str()));
            let op_cleared =
                snapshot.operation_kind == RepoOperationKind::None && !final_has_conflicts;
            if !head_rewound || !op_cleared {
                let reason = if !head_rewound {
                    "revert_abort_did_not_rewind_head"
                } else {
                    "revert_abort_incomplete_cleanup"
                };
                if let Some((handle, token)) = session_guard {
                    let known_outcome = serde_json::json!({
                        "hasConflicts": final_has_conflicts,
                        "conflictState": if final_has_conflicts { "conflicts" } else { "clean" },
                        "aborted": false,
                        "headRewoundToTarget": head_rewound,
                        "expectedAbortTargetOid": expected_target,
                        "actualHeadOid": actual_head,
                        "operationKind": snapshot.operation_kind,
                        "diagnosticOutput": diag,
                    });
                    ensure_wave3a_session_before_delivery(
                        handle,
                        token,
                        &op_id,
                        action_name,
                        op_label,
                        WriteCompletionStatus::OutcomeUnknown,
                        known_outcome,
                        None,
                        merged_probe_error,
                    )?;
                }
                let msg = if !head_rewound {
                    format!(
                        "git revert --abort 返回成功，但写后权威快照确认 HEAD（{}）未回退到预期恢复目标（{expected_target}），中止未完成回退，请核实仓库历史与工作区状态",
                        actual_head.unwrap_or("<none>")
                    )
                } else {
                    format!(
                        "git revert --abort 返回成功，但写后权威快照仍处于 {:?} 状态或存在未解决冲突（{} 个），中止未完全清理",
                        snapshot.operation_kind, snapshot.conflict_count
                    )
                };
                return Err(AppError::repo_conflict(
                    msg,
                    Some(op_id),
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": reason,
                    "headRewoundToTarget": head_rewound,
                    "expectedAbortTargetOid": expected_target,
                    "actualHeadOid": actual_head,
                    "operationKind": snapshot.operation_kind,
                    "hasConflicts": final_has_conflicts,
                    "diagnosticOutput": diag,
                })));
            }
        }
    }

    if let Some((handle, token)) = session_guard {
        let delivery_status = if final_has_conflicts {
            WriteCompletionStatus::PartialWithConflicts
        } else {
            WriteCompletionStatus::Succeeded
        };
        let known_outcome = serde_json::json!({
            "hasConflicts": final_has_conflicts,
            "conflictState": if final_has_conflicts { "conflicts" } else { "clean" },
            "createdCommitOid": created_commit_oid,
            "commitIdentityConfirmed": created_commit_oid.is_some(),
            "aborted": action_name == "revert_abort",
            "diagnosticOutput": diag,
        });
        ensure_wave3a_session_before_delivery(
            handle,
            token,
            &op_id,
            action_name,
            op_label,
            delivery_status,
            known_outcome,
            None,
            merged_probe_error,
        )?;
    }

    let resp = RevertCommitResponse {
        operation_id: op_id,
        snapshot: snapshot.clone(),
        has_conflicts: final_has_conflicts,
        created_commit_oid,
        diagnostic_output: diag,
    };
    Ok((resp, snapshot))
}

#[cfg(test)]
pub(super) fn finalize_revert_response_for_test(
    op_id: String,
    verified_created_commit_oid: Option<String>,
    fallback_head_oid: Option<String>,
    snapshot: RepoSnapshot,
) -> Result<(RevertCommitResponse, RepoSnapshot), AppError> {
    finalize_revert_response_after_rescan(
        None,
        op_id,
        "revert_commit",
        "提交 Revert",
        RevertExecOutcome {
            conflict_state: PostWriteConflictState::Clean,
            expects_created_commit: true,
            verified_created_commit_oid,
            fallback_head_oid,
            expected_abort_target_oid: None,
            diagnostic_output: None,
            post_probe_error: None,
        },
        snapshot,
        None,
    )
}

/// 在不可变仓库会话令牌约束下对指定历史提交执行 `git revert`
pub async fn revert_commit_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertCommitRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RevertCommitResponse, AppError> {
    revert_commit_internal(handle, session_token, request, cancel, None).await
}

#[cfg(test)]
pub(super) async fn revert_commit_with_before_spawn_hook(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertCommitRequest,
    cancel: Option<&CancellationToken>,
    before_spawn_hook: Option<HistoryBeforeSpawnHook>,
) -> Result<RevertCommitResponse, AppError> {
    let hooks = before_spawn_hook.map(|h| RevertTestHooks {
        before_spawn: Some(h),
        ..Default::default()
    });
    revert_commit_internal(handle, session_token, request, cancel, hooks).await
}

#[cfg(test)]
pub(super) async fn revert_commit_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertCommitRequest,
    cancel: Option<&CancellationToken>,
    hooks: RevertTestHooks,
) -> Result<RevertCommitResponse, AppError> {
    revert_commit_internal(handle, session_token, request, cancel, Some(hooks)).await
}

async fn revert_commit_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertCommitRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] hooks: Option<RevertTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<RevertCommitResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_revert_commit_request(&request)?;
    let operation_id = request.operation_id.clone();
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &operation_id,
        "提交 Revert",
    )?;

    #[cfg(test)]
    let (
        after_clean_hook,
        before_spawn_hook,
        after_exec_hook,
        suppress_commit_summary_stdout,
        after_oid_resolve_hook,
        post_rescan_hook,
    ) = match hooks {
        Some(h) => (
            h.after_clean_check_before_protected,
            h.before_spawn,
            h.after_exec_before_post_probe,
            h.suppress_commit_summary_stdout,
            h.after_oid_resolve_before_rescan,
            h.post_rescan,
        ),
        None => (None, None, None, false, None, None),
    };

    let target_oid_lower = request.target_commit_oid.to_ascii_lowercase();
    let expected_head_lower = request.expected_head_oid.to_ascii_lowercase();
    let mainline = request.mainline;
    let no_commit = request.no_commit;
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let write_closure = move |ctx: WriteContext| async move {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "git revert 操作已取消",
        )?;
        ensure_active_wave3a_session(
            handle_ref,
            session_token,
            &ctx.repo_id,
            &ctx.operation_id,
            "提交 Revert",
        )?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
        // W3A-R2-P0-10：复用冻结物理目录节点身份（FileIdentity）复核
        verify_handle_live_identity_async(handle_ref, &ctx).await?;

        // W3A-R2-P0-03：入口第一时间冻结队列接受请求时的已发布 HEAD（类型/分支/OID）与 Index 指纹，
        // 严禁在后续耗时预检之后重新采集外部变动覆盖本基线！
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
                    "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再执行 Revert",
                    confirmed_snapshot.operation_kind, confirmed_snapshot.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        if confirmed_head_kind == HeadKind::Unborn || confirmed_snapshot.head_oid.is_none() {
            return Err(AppError::invalid_input(
                "当前仓库处于未出生（Unborn）状态且尚无提交，无法执行 Revert",
            ));
        }
        if confirmed_snapshot.head_oid.as_deref() != Some(expected_head_lower.as_str()) {
            return Err(AppError::stale_state(
                format!(
                    "当前 HEAD 已发生变化（预期 {expected_head_lower}，实际 {}），已拒绝执行 Revert，请刷新后重新确认",
                    confirmed_snapshot.head_oid.as_deref().unwrap_or("<none>")
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        let pre_head_oid = expected_head_lower.clone();

        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());

        let parents = verify_commit_and_read_parents_in_write_lock(
            &runner,
            &ctx,
            &target_oid_lower,
            &extra_envs,
        )
        .await?;
        let parent_count = parents.len();
        let selected_parent_oid: Option<&str> = if parent_count >= 2 {
            let Some(m) = mainline else {
                return Err(AppError::invalid_input(format!(
                    "目标提交 '{target_oid_lower}' 是合并提交（包含 {parent_count} 个父提交），必须指定 mainline（1..={parent_count}）后才能执行 Revert"
                )));
            };
            let idx = usize::try_from(m).unwrap_or(usize::MAX);
            if idx == 0 || idx > parent_count {
                return Err(AppError::invalid_input(format!(
                    "指定的 mainline（{m}）超出合并提交的父提交数量（{parent_count}）"
                )));
            }
            Some(parents[idx - 1].as_str())
        } else if mainline.is_some() {
            return Err(AppError::invalid_input(
                "目标提交不是合并提交，不支持指定 mainline 参数",
            ));
        } else {
            parents.first().map(String::as_str)
        };

        let pre_head_parents =
            read_commit_object_parents(&runner, &ctx, &pre_head_oid, &extra_envs)
                .await
                .unwrap_or_default();

        // 严格拒绝脏 Index 或脏已跟踪工作区（包含 `noCommit=true`）
        ensure_clean_index_and_tracked_worktree_for_revert(&runner, &ctx, &extra_envs).await?;

        // W3A-R2-P0-03 真实漏洞窗口测试钩子：位于干净检查通过后、受保护路径扫描前
        #[cfg(test)]
        if let Some(hook) = after_clean_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Revert 预检期竞态测试钩子失败: {err}"))
            })?;
        }

        let frozen_revert_paths = ensure_revert_does_not_overwrite_untracked_or_ignored(
            &runner,
            &ctx,
            &pre_head_oid,
            &target_oid_lower,
            selected_parent_oid,
            &extra_envs,
        )
        .await?;

        // 耗时预检完成后对照原始冻结基线复核（绝不重新采集 pre_index_fp / pre_head_*！）
        let mid_idx = reader::compute_index_fingerprint(&ctx.git_dir)?;
        if !mid_idx.content_equals(&confirmed_index_fp) {
            return Err(AppError::stale_state(
                "Revert 预检期间检测到暂存区发生外部变动，已中止执行以保护未确认暂存内容，请刷新后重试",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        #[cfg(test)]
        if let Some(hook) = before_spawn_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Revert 临写前竞态测试钩子失败: {err}"))
            })?;
        }

        let commit_expr = format!("{target_oid_lower}^{{commit}}");
        let mut args = vec![
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("core.editor=true"),
            OsString::from("-c"),
            OsString::from("submodule.recurse=false"),
            OsString::from("revert"),
        ];
        if no_commit {
            args.push(OsString::from("--no-commit"));
        } else {
            args.push(OsString::from("--no-edit"));
        }
        if let Some(m) = mainline {
            args.push(OsString::from("-m"));
            args.push(OsString::from(m.to_string()));
        }
        args.push(OsString::from(&commit_expr));

        let mut cmd = build_write_git_command_with_auth_and_envs(
            &runner,
            &ctx,
            &args,
            true,
            AuthMode::ForegroundInteractive,
            &extra_envs,
        )?;
        let trace2_guard = tokio::task::spawn_blocking(|| {
            ExclusiveTempDir::new("turret-revert-trace2").ok()
        })
        .await
        .ok()
        .flatten();
        let trace2_path = trace2_guard
            .as_ref()
            .map(|dir| dir.path().join("trace2.jsonl"));
        if let Some(tp) = trace2_path.as_ref() {
            cmd.env("GIT_TRACE2_EVENT", path_for_git_env(tp));
        }

        let spawned_flag = AtomicBool::new(false);
        let output = match runner
            .run_command_tracking_spawn_with_post_spawn(
                cmd,
                ctx.cancel.as_ref(),
                Some(COMMIT_GIT_TIMEOUT),
                Some(&spawned_flag),
                || {
                    check_cancelled(
                        ctx.cancel.as_ref(),
                        &ctx.operation_id,
                        "git revert 操作已取消",
                    )?;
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
                            "启动 Revert 前检测到仓库进入进行中操作，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let (live_kind, live_branch, live_oid) =
                        probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir)?;
                    if live_kind != confirmed_head_kind
                        || live_branch != confirmed_head_branch
                        || live_oid.as_deref() != Some(pre_head_oid.as_str())
                    {
                        return Err(AppError::stale_state(
                            "启动 Revert 前检测到 HEAD 分支或提交已发生漂移，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let live_idx = reader::compute_index_fingerprint(&ctx.git_dir)?;
                    if !live_idx.content_equals(&confirmed_index_fp) {
                        return Err(AppError::stale_state(
                            "启动 Revert 前检测到暂存区已发生外部变动，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    // W3A-R3-P0-11：紧邻 spawn 前零 await 复核全部 Revert 落点及祖先磁盘存在性，防晚到未跟踪/忽略文件被覆盖
                    verify_frozen_path_presences_sync(
                        &ctx.worktree_root,
                        &frozen_revert_paths,
                        &ctx.operation_id,
                        ctx.base_state_version,
                        ctx.base_index_version,
                        "提交 Revert",
                    )?;
                    acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "提交 Revert")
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
                    "git revert",
                    "revert_commit",
                    spawned_flag.load(Ordering::Acquire),
                    None,
                ));
            }
        };

        // 优先级 1：取消（区分启动前/启动后，W3A-R2-P1-14）
        if output.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                "git revert",
                spawned_flag.load(Ordering::Acquire),
            ));
        }

        let raw_stderr = output.stderr_lossy();
        let raw_stdout = output.stdout_lossy();
        let diagnostic_output = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);

        // 优先级 2：超时、流排空超时或信号终止（绝不包装成冲突 Ok，同时补全已启动写入不确定性与写后探针诊断，W3A-R4-P1-01）
        if is_abnormal_spawned_write_output(&output) {
            let mut extra = serde_json::Map::new();
            match probe_state_async_cancellable(
                &ctx.worktree_root,
                &ctx.env_state,
                &ctx.git_env_overrides,
                None,
                &ctx.operation_id,
            )
            .await
            {
                Ok(p) => {
                    extra.insert(
                        "hasConflicts".to_string(),
                        serde_json::Value::Bool(p.conflict_count > 0),
                    );
                    extra.insert(
                        "conflictCount".to_string(),
                        serde_json::json!(p.conflict_count),
                    );
                    extra.insert(
                        "conflictedPaths".to_string(),
                        serde_json::json!(p.conflicted_paths),
                    );
                    extra.insert(
                        "operationKind".to_string(),
                        serde_json::json!(p.operation_kind),
                    );
                }
                Err(probe_err) => {
                    extra.insert(
                        "postProbeError".to_string(),
                        serde_json::Value::String(probe_err.message),
                    );
                }
            }
            return Err(enrich_spawned_abnormal_output_error(
                &output,
                &ctx.operation_id,
                "git revert",
                "提交 Revert",
                "revert_commit",
                spawned_flag.load(Ordering::Acquire),
                diagnostic_output,
                Some(extra),
            ));
        }

        if !output.success {
            // W3A-R3-P1-03 & P1-04：先执行写后状态探针再联合锁证据判定，绝不吞掉探针失败，也绝不让提交主题/冲突文件名中的锁关键词压过真实冲突
            let (post_probe, post_probe_err_msg) = match probe_state_async_cancellable(
                &ctx.worktree_root,
                &ctx.env_state,
                &ctx.git_env_overrides,
                None,
                &ctx.operation_id,
            )
            .await
            {
                Ok(p) => (Some(p), None),
                Err(err) => (None, Some(err.message)),
            };
            let has_unmerged = post_probe.as_ref().is_some_and(|p| p.conflict_count > 0);

            // 优先级 3：外部锁（联合真实未合并冲突态与磁盘/管理目录锁证据）
            if let Some(lock_path) = detect_external_lock_considering_conflicts(
                &raw_stderr,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                has_unmerged,
            ) {
                let mut err = AppError::external_lock(
                    "外部 Git 锁阻塞了 Revert 执行，原仓库状态未损坏",
                    lock_path,
                );
                err.operation_id = Some(ctx.operation_id.clone());
                if let Some(probe_err) = post_probe_err_msg {
                    let mut extra = serde_json::Map::new();
                    extra.insert(
                        "postProbeError".to_string(),
                        serde_json::Value::String(probe_err),
                    );
                    err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
                }
                return Err(err);
            }

            // 优先级 4：trace2 验证的阻塞型提交 Hook 失败
            if let Some(tp) = trace2_path.as_ref() {
                let raw_trace2 = tokio::fs::read(tp).await.unwrap_or_default();
                if let HookFailureEvidence::VerifiedTrace2 {
                    hook_name,
                    exit_code,
                } = parse_trace2_sequencer_hook_failure_evidence(&raw_trace2)
                {
                    let label = hook_name.as_deref().unwrap_or("commit");
                    let msg = match &diagnostic_output {
                        Some(d) => format!("本地 {label} Hook 拒绝了 Revert 提交：{d}"),
                        None => format!("本地 {label} Hook 拒绝了 Revert 提交"),
                    };
                    let mut err = AppError::hook_failed(
                        msg,
                        exit_code.or(output.status_code),
                        diagnostic_output,
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    );
                    let mut extra = serde_json::Map::new();
                    if let Some(ref p) = post_probe {
                        extra.insert(
                            "operationKind".to_string(),
                            serde_json::json!(p.operation_kind),
                        );
                        extra.insert(
                            "conflictCount".to_string(),
                            serde_json::json!(p.conflict_count),
                        );
                    }
                    if let Some(probe_err) = post_probe_err_msg {
                        extra.insert(
                            "postProbeError".to_string(),
                            serde_json::Value::String(probe_err),
                        );
                    }
                    if !extra.is_empty() {
                        err.details =
                            Some(merge_sanitized_error_details(err.details.take(), extra));
                    }
                    return Err(err);
                }
            }

            // 优先级 5：结构化逐行致命错误判定（绝不被含 `corrupt` 等词的普通冲突文件名误杀，W3A-R2-P1-05）
            if let Some(fatal_reason) = detect_fatal_or_secondary_failure_reason(&output, false) {
                let mut err = classify_branch_write_error_with_common_dir(
                    &output,
                    &ctx.git_dir,
                    Some(&ctx.common_dir),
                    &ctx.operation_id,
                    "git revert",
                    None,
                );
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "reason".to_string(),
                    serde_json::Value::String(fatal_reason.to_string()),
                );
                if let Some(ref p) = post_probe {
                    extra.insert(
                        "hasConflicts".to_string(),
                        serde_json::Value::Bool(p.conflict_count > 0),
                    );
                    extra.insert(
                        "conflictCount".to_string(),
                        serde_json::json!(p.conflict_count),
                    );
                    extra.insert(
                        "conflictedPaths".to_string(),
                        serde_json::json!(p.conflicted_paths),
                    );
                    extra.insert(
                        "operationKind".to_string(),
                        serde_json::json!(p.operation_kind),
                    );
                }
                if let Some(probe_err) = post_probe_err_msg {
                    extra.insert(
                        "postProbeError".to_string(),
                        serde_json::Value::String(probe_err),
                    );
                }
                err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
                return Err(err);
            }

            // 仅当正常退出码 1、无结构化致命错误且实测存在未合并 Index 条目时，返回结构化冲突响应
            if has_unmerged {
                return Ok(RevertExecOutcome {
                    conflict_state: PostWriteConflictState::Conflicts,
                    expects_created_commit: false,
                    verified_created_commit_oid: None,
                    fallback_head_oid: None,
                    expected_abort_target_oid: None,
                    diagnostic_output,
                    post_probe_error: None,
                });
            }

            let mut err = classify_branch_write_error_with_common_dir(
                &output,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                &ctx.operation_id,
                "git revert",
                None,
            );
            let mut extra = serde_json::Map::new();
            if let Some(ref p) = post_probe {
                extra.insert(
                    "operationKind".to_string(),
                    serde_json::json!(p.operation_kind),
                );
                extra.insert(
                    "conflictCount".to_string(),
                    serde_json::json!(p.conflict_count),
                );
            }
            if let Some(probe_err) = post_probe_err_msg {
                extra.insert(
                    "postProbeError".to_string(),
                    serde_json::Value::String(probe_err),
                );
            }
            if !extra.is_empty() {
                err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
            }
            return Err(err);
        }

        #[cfg(test)]
        if let Some(hook) = after_exec_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Revert 写后探针前测试钩子失败: {err}"))
            })?;
        }

        #[cfg(test)]
        let oid_probe_stdout = if suppress_commit_summary_stdout {
            ""
        } else {
            raw_stdout.as_str()
        };
        #[cfg(not(test))]
        let oid_probe_stdout = raw_stdout.as_str();

        // W3A-R2-P1-06 & P1-07：主命令已成功，独立保存摘要 OID 与回退 OID，探针失败绝不通过 `.await?` 丢掉主写入结论！
        let (verified_created_commit_oid, fallback_head_oid, post_probe_error, diag) =
            if no_commit {
                (None, None, None, diagnostic_output)
            } else {
                match resolve_created_commit_oid(
                    &runner,
                    &ctx,
                    oid_probe_stdout,
                    Some(&pre_head_oid),
                    &pre_head_parents,
                    false,
                    &extra_envs,
                )
                .await
                {
                    Ok((summary_oid, fb_oid)) => (summary_oid, fb_oid, None, diagnostic_output),
                    Err(probe_err) => {
                        let note = format!(
                            "Revert 提交已成功完成，但写后解析新提交 OID 探针失败（{}），请查看刷新后的最新历史确认提交身份",
                            probe_err.message
                        );
                        (
                            None,
                            None,
                            Some(probe_err.message),
                            append_note(diagnostic_output, note),
                        )
                    }
                }
            };

        #[cfg(test)]
        if let Some(hook) = after_oid_resolve_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "执行 Revert OID 解析后重扫前测试钩子失败: {err}"
                ))
            })?;
        }

        Ok(RevertExecOutcome {
            conflict_state: PostWriteConflictState::Clean,
            expects_created_commit: !no_commit,
            verified_created_commit_oid,
            fallback_head_oid,
            expected_abort_target_oid: None,
            diagnostic_output: diag,
            post_probe_error,
        })
    };

    let post_closure = move |exec_outcome: RevertExecOutcome, snapshot, rescan_err| async move {
        finalize_revert_response_after_rescan(
            Some((handle_ref, session_token)),
            op_id_for_post,
            "revert_commit",
            "提交 Revert",
            exec_outcome,
            snapshot,
            rescan_err,
        )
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

/// 在不可变仓库会话令牌约束下继续进行中的 Revert（非交互 `core.editor=true`，绑定原 sequencer 身份）
pub async fn revert_continue_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertContinueRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RevertCommitResponse, AppError> {
    revert_continue_internal(handle, session_token, request, cancel, None).await
}

#[cfg(test)]
pub(super) async fn revert_continue_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertContinueRequest,
    cancel: Option<&CancellationToken>,
    hooks: RevertTestHooks,
) -> Result<RevertCommitResponse, AppError> {
    revert_continue_internal(handle, session_token, request, cancel, Some(hooks)).await
}

async fn revert_continue_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertContinueRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] hooks: Option<RevertTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<RevertCommitResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_revert_continue_request(&request)?;
    let operation_id = request.operation_id.clone();
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &operation_id,
        "继续 Revert",
    )?;

    #[cfg(test)]
    let (
        before_spawn_hook,
        after_exec_hook,
        suppress_commit_summary_stdout,
        after_oid_resolve_hook,
        post_rescan_hook,
    ) = match hooks {
        Some(h) => (
            h.before_spawn,
            h.after_exec_before_post_probe,
            h.suppress_commit_summary_stdout,
            h.after_oid_resolve_before_rescan,
            h.post_rescan,
        ),
        None => (None, None, false, None, None),
    };

    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone()).with_expected_versions(
        Some(request.expected_state_version),
        request.expected_index_version,
    );
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let write_closure = move |ctx: WriteContext| async move {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "git revert --continue 操作已取消",
        )?;
        ensure_active_wave3a_session(
            handle_ref,
            session_token,
            &ctx.repo_id,
            &ctx.operation_id,
            "继续 Revert",
        )?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
        verify_handle_live_identity_async(handle_ref, &ctx).await?;

        // W3A-R2-P0-03：入口第一时间冻结已发布快照的 HEAD/Index 基线与原 Revert 操作标记及 sequencer 身份
        let confirmed_snapshot = handle_ref.latest_snapshot();
        let confirmed_index_fp = handle_ref.latest_index_fingerprint();
        let confirmed_head_kind = confirmed_snapshot.head_kind;
        let confirmed_head_branch = confirmed_snapshot.head_branch.clone();
        let confirmed_head_oid = confirmed_snapshot.head_oid.clone();

        if confirmed_snapshot.operation_kind != RepoOperationKind::Reverting {
            return Err(AppError::invalid_input(format!(
                "当前仓库未处于 Revert 进行中状态（当前状态：{:?}），无法执行 Revert 继续操作",
                confirmed_snapshot.operation_kind
            )));
        }
        if confirmed_snapshot.conflict_count > 0 {
            return Err(AppError::repo_conflict(
                format!(
                    "当前仍有 {} 个未解决冲突文件，请先解决并暂存所有冲突后再继续 Revert",
                    confirmed_snapshot.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        let confirmed_sequencer = capture_revert_sequencer_identity_sync(&ctx.git_dir)?;

        let probe = probe_state_async_cancellable(
            &ctx.worktree_root,
            &ctx.env_state,
            &ctx.git_env_overrides,
            ctx.cancel.as_ref(),
            &ctx.operation_id,
        )
        .await?;
        if probe.operation_kind != RepoOperationKind::Reverting {
            return Err(AppError::stale_state(
                format!(
                    "继续 Revert 前检测到仓库状态已变更为 {:?}，已中止执行，请刷新后重试",
                    probe.operation_kind
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        if probe.conflict_count > 0 {
            return Err(AppError::repo_conflict(
                format!(
                    "当前仍有 {} 个未解决冲突文件，请先解决并暂存所有冲突后再继续 Revert",
                    probe.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());
        let pre_head_parents = if let Some(ref oid) = confirmed_head_oid {
            read_commit_object_parents(&runner, &ctx, oid, &extra_envs)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        // W3A-R4-P0-03：多提交 Revert Continue 前识别后续待执行步骤并预演保护工作区未跟踪/被忽略文件，
        // 冻结全部后续落点供紧邻 spawn 前零 await 同步复核；无法可靠预演时 fail-closed 拒绝继续
        let frozen_continue_paths =
            ensure_revert_continue_does_not_overwrite_untracked_or_ignored(
                &runner,
                &ctx,
                &extra_envs,
            )
            .await?;

        #[cfg(test)]
        if let Some(hook) = before_spawn_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Revert Continue 测试钩子失败: {err}"))
            })?;
        }

        let args = [
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("core.editor=true"),
            OsString::from("-c"),
            OsString::from("submodule.recurse=false"),
            OsString::from("revert"),
            OsString::from("--continue"),
        ];
        let mut cmd = build_write_git_command_with_auth_and_envs(
            &runner,
            &ctx,
            &args,
            true,
            AuthMode::ForegroundInteractive,
            &extra_envs,
        )?;
        let trace2_guard = tokio::task::spawn_blocking(|| {
            ExclusiveTempDir::new("turret-revcont-trace2").ok()
        })
        .await
        .ok()
        .flatten();
        let trace2_path = trace2_guard
            .as_ref()
            .map(|dir| dir.path().join("trace2.jsonl"));
        if let Some(tp) = trace2_path.as_ref() {
            cmd.env("GIT_TRACE2_EVENT", path_for_git_env(tp));
        }

        let spawned_flag = AtomicBool::new(false);
        let output = match runner
            .run_command_tracking_spawn_with_post_spawn(
                cmd,
                ctx.cancel.as_ref(),
                Some(COMMIT_GIT_TIMEOUT),
                Some(&spawned_flag),
                || {
                    check_cancelled(
                        ctx.cancel.as_ref(),
                        &ctx.operation_id,
                        "git revert --continue 操作已取消",
                    )?;
                    verify_handle_live_identity_sync(handle_ref, &ctx)?;
                    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                    // W3A-R2-P0-03：启动前零 await 复核原 Revert 操作标记与 sequencer 身份一致
                    let live_seq = capture_revert_sequencer_identity_sync(&ctx.git_dir)?;
                    if live_seq != confirmed_sequencer {
                        return Err(AppError::stale_state(
                            "继续 Revert 前检测到原 Revert 操作标记或 sequencer 身份发生变化，已中止执行，请刷新后重试",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let (live_kind, live_branch, live_oid) =
                        probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir)?;
                    if live_kind != confirmed_head_kind
                        || live_branch != confirmed_head_branch
                        || live_oid != confirmed_head_oid
                    {
                        return Err(AppError::stale_state(
                            "继续 Revert 前检测到 HEAD 已发生外部漂移，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let live_idx = reader::compute_index_fingerprint(&ctx.git_dir)?;
                    if !live_idx.content_equals(&confirmed_index_fp) {
                        return Err(AppError::stale_state(
                            "继续 Revert 前检测到暂存区已发生外部变更，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    // W3A-R4-P0-03：紧邻 spawn 前零 await 复核多提交 Continue 后续步骤落点磁盘存在性
                    if !frozen_continue_paths.is_empty() {
                        verify_frozen_path_presences_sync(
                            &ctx.worktree_root,
                            &frozen_continue_paths,
                            &ctx.operation_id,
                            ctx.base_state_version,
                            ctx.base_index_version,
                            "继续 Revert",
                        )?;
                    }
                    acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "继续 Revert")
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
                    "git revert --continue",
                    "revert_continue",
                    spawned_flag.load(Ordering::Acquire),
                    None,
                ));
            }
        };

        if output.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                "git revert --continue",
                spawned_flag.load(Ordering::Acquire),
            ));
        }

        let raw_stderr = output.stderr_lossy();
        let raw_stdout = output.stdout_lossy();
        let diagnostic_output = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);

        if is_abnormal_spawned_write_output(&output) {
            let mut extra = serde_json::Map::new();
            match probe_state_async_cancellable(
                &ctx.worktree_root,
                &ctx.env_state,
                &ctx.git_env_overrides,
                None,
                &ctx.operation_id,
            )
            .await
            {
                Ok(p) => {
                    extra.insert(
                        "hasConflicts".to_string(),
                        serde_json::Value::Bool(p.conflict_count > 0),
                    );
                    extra.insert(
                        "conflictCount".to_string(),
                        serde_json::json!(p.conflict_count),
                    );
                    extra.insert(
                        "operationKind".to_string(),
                        serde_json::json!(p.operation_kind),
                    );
                }
                Err(probe_err) => {
                    extra.insert(
                        "postProbeError".to_string(),
                        serde_json::Value::String(probe_err.message),
                    );
                }
            }
            return Err(enrich_spawned_abnormal_output_error(
                &output,
                &ctx.operation_id,
                "git revert --continue",
                "继续 Revert",
                "revert_continue",
                spawned_flag.load(Ordering::Acquire),
                diagnostic_output,
                Some(extra),
            ));
        }

        if !output.success {
            // W3A-R3-P1-03 & P1-04：先执行写后状态探针再联合锁证据判定，绝不静默吞错
            let (post_probe, post_probe_err_msg) = match probe_state_async_cancellable(
                &ctx.worktree_root,
                &ctx.env_state,
                &ctx.git_env_overrides,
                None,
                &ctx.operation_id,
            )
            .await
            {
                Ok(p) => (Some(p), None),
                Err(err) => (None, Some(err.message)),
            };
            let has_unmerged = post_probe.as_ref().is_some_and(|p| p.conflict_count > 0);

            if let Some(lock_path) = detect_external_lock_considering_conflicts(
                &raw_stderr,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                has_unmerged,
            ) {
                let mut err =
                    AppError::external_lock("外部 Git 锁阻塞了 Revert 继续执行", lock_path);
                err.operation_id = Some(ctx.operation_id.clone());
                if let Some(probe_err) = post_probe_err_msg {
                    let mut extra = serde_json::Map::new();
                    extra.insert(
                        "postProbeError".to_string(),
                        serde_json::Value::String(probe_err),
                    );
                    err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
                }
                return Err(err);
            }

            if let Some(tp) = trace2_path.as_ref() {
                let raw_trace2 = tokio::fs::read(tp).await.unwrap_or_default();
                if let HookFailureEvidence::VerifiedTrace2 {
                    hook_name,
                    exit_code,
                } = parse_trace2_sequencer_hook_failure_evidence(&raw_trace2)
                {
                    let label = hook_name.as_deref().unwrap_or("commit");
                    let msg = match &diagnostic_output {
                        Some(d) => format!("本地 {label} Hook 拒绝了继续 Revert：{d}"),
                        None => format!("本地 {label} Hook 拒绝了继续 Revert"),
                    };
                    let mut err = AppError::hook_failed(
                        msg,
                        exit_code.or(output.status_code),
                        diagnostic_output,
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    );
                    let mut extra = serde_json::Map::new();
                    if let Some(ref p) = post_probe {
                        extra.insert(
                            "operationKind".to_string(),
                            serde_json::json!(p.operation_kind),
                        );
                        extra.insert(
                            "conflictCount".to_string(),
                            serde_json::json!(p.conflict_count),
                        );
                    }
                    if let Some(probe_err) = post_probe_err_msg {
                        extra.insert(
                            "postProbeError".to_string(),
                            serde_json::Value::String(probe_err),
                        );
                    }
                    if !extra.is_empty() {
                        err.details =
                            Some(merge_sanitized_error_details(err.details.take(), extra));
                    }
                    return Err(err);
                }
            }

            let fatal_reason = detect_fatal_or_secondary_failure_reason(&output, false);
            if fatal_reason.is_none() && has_unmerged {
                return Ok(RevertExecOutcome {
                    conflict_state: PostWriteConflictState::Conflicts,
                    expects_created_commit: false,
                    verified_created_commit_oid: None,
                    fallback_head_oid: None,
                    expected_abort_target_oid: None,
                    diagnostic_output,
                    post_probe_error: None,
                });
            }

            let mut err = classify_git_write_error_with_common_dir(
                &output,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                &ctx.operation_id,
                "git revert --continue",
            );
            let mut extra = serde_json::Map::new();
            if let Some(reason) = fatal_reason {
                extra.insert(
                    "reason".to_string(),
                    serde_json::Value::String(reason.to_string()),
                );
            }
            if let Some(ref p) = post_probe {
                extra.insert(
                    "operationKind".to_string(),
                    serde_json::json!(p.operation_kind),
                );
                extra.insert(
                    "conflictCount".to_string(),
                    serde_json::json!(p.conflict_count),
                );
            }
            if let Some(probe_err) = post_probe_err_msg {
                extra.insert(
                    "postProbeError".to_string(),
                    serde_json::Value::String(probe_err),
                );
            }
            if !extra.is_empty() {
                err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
            }
            return Err(err);
        }

        #[cfg(test)]
        if let Some(hook) = after_exec_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "执行 Revert Continue 写后探针前测试钩子失败: {err}"
                ))
            })?;
        }

        #[cfg(test)]
        let oid_probe_stdout = if suppress_commit_summary_stdout {
            ""
        } else {
            raw_stdout.as_str()
        };
        #[cfg(not(test))]
        let oid_probe_stdout = raw_stdout.as_str();

        // W3A-R2-P1-06 & P1-07 & W3A-R3-P1-04：主命令已成功，后续探针失败独立记录为三态未知，绝不伪装为无冲突！
        let mut post_probe_errors: Vec<String> = Vec::new();
        let (verified_created_commit_oid, fallback_head_oid) = match resolve_created_commit_oid(
            &runner,
            &ctx,
            oid_probe_stdout,
            confirmed_head_oid.as_deref(),
            &pre_head_parents,
            false,
            &extra_envs,
        )
        .await
        {
            Ok(pair) => pair,
            Err(err) => {
                post_probe_errors.push(err.message);
                (None, None)
            }
        };

        let conflict_state = match probe_state_async_cancellable(
            &ctx.worktree_root,
            &ctx.env_state,
            &ctx.git_env_overrides,
            None,
            &ctx.operation_id,
        )
        .await
        {
            Ok(p) if p.conflict_count > 0 => PostWriteConflictState::Conflicts,
            Ok(_) => PostWriteConflictState::Clean,
            Err(err) => {
                post_probe_errors.push(err.message.clone());
                PostWriteConflictState::Unknown {
                    probe_error: err.message,
                }
            }
        };

        #[cfg(test)]
        if let Some(hook) = after_oid_resolve_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!(
                    "执行 Revert Continue OID 解析后重扫前测试钩子失败: {err}"
                ))
            })?;
        }

        let post_probe_error = if post_probe_errors.is_empty() {
            None
        } else {
            Some(post_probe_errors.join("; "))
        };
        let diag = if let Some(ref pe) = post_probe_error {
            append_note(
                diagnostic_output,
                format!("继续 Revert 已执行成功，但写后探针异常（{pe}），请核实刷新后的最新状态"),
            )
        } else {
            diagnostic_output
        };

        // 未知态下不盲目置 `expects_created_commit = true`，交由写后权威重扫结果裁定
        let expects_created_commit = matches!(conflict_state, PostWriteConflictState::Clean);

        Ok(RevertExecOutcome {
            conflict_state,
            expects_created_commit,
            verified_created_commit_oid,
            fallback_head_oid,
            expected_abort_target_oid: None,
            diagnostic_output: diag,
            post_probe_error,
        })
    };

    let post_closure = move |exec_outcome: RevertExecOutcome, snapshot, rescan_err| async move {
        finalize_revert_response_after_rescan(
            Some((handle_ref, session_token)),
            op_id_for_post,
            "revert_continue",
            "继续 Revert",
            exec_outcome,
            snapshot,
            rescan_err,
        )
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

/// 在不可变仓库会话令牌约束下中止进行中的 Revert（`git revert --abort`），绑定原 sequencer 身份
pub async fn revert_abort_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertAbortRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RevertCommitResponse, AppError> {
    revert_abort_internal(handle, session_token, request, cancel, None).await
}

#[cfg(test)]
pub(super) async fn revert_abort_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertAbortRequest,
    cancel: Option<&CancellationToken>,
    hooks: RevertTestHooks,
) -> Result<RevertCommitResponse, AppError> {
    revert_abort_internal(handle, session_token, request, cancel, Some(hooks)).await
}

async fn revert_abort_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: RevertAbortRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] hooks: Option<RevertTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<RevertCommitResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_revert_abort_request(&request)?;
    let operation_id = request.operation_id.clone();
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &operation_id,
        "中止 Revert",
    )?;

    #[cfg(test)]
    let (before_spawn_hook, after_exec_hook, post_rescan_hook) = match hooks {
        Some(h) => (h.before_spawn, h.after_exec_before_post_probe, h.post_rescan),
        None => (None, None, None),
    };

    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone()).with_expected_versions(
        Some(request.expected_state_version),
        request.expected_index_version,
    );
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let write_closure = move |ctx: WriteContext| async move {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "git revert --abort 操作已取消",
        )?;
        ensure_active_wave3a_session(
            handle_ref,
            session_token,
            &ctx.repo_id,
            &ctx.operation_id,
            "中止 Revert",
        )?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
        verify_handle_live_identity_async(handle_ref, &ctx).await?;

        // W3A-R2-P0-03：入口第一时间冻结已发布快照 HEAD/Index 基线与原 Revert 操作标记及 sequencer 身份
        let confirmed_snapshot = handle_ref.latest_snapshot();
        let confirmed_index_fp = handle_ref.latest_index_fingerprint();
        let confirmed_head_kind = confirmed_snapshot.head_kind;
        let confirmed_head_branch = confirmed_snapshot.head_branch.clone();
        let confirmed_head_oid = confirmed_snapshot.head_oid.clone();

        if confirmed_snapshot.operation_kind != RepoOperationKind::Reverting {
            return Err(AppError::invalid_input(format!(
                "当前仓库未处于 Revert 进行中状态（当前状态：{:?}），无法执行 Revert 中止操作",
                confirmed_snapshot.operation_kind
            )));
        }
        let confirmed_sequencer = capture_revert_sequencer_identity_sync(&ctx.git_dir)?;

        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());

        // W3A-R6-P0-01 & W3A-R7-P1-01：Abort 写前解析实际恢复目标树（`sequencer/head` 或单提交 `HEAD`），
        // 校验 `sequencer/abort-safety` 语义与当前 HEAD 一致性，核验受影响路径不覆盖工作区 ignored / untracked / 目录 / gitlink / 嵌套仓库，
        // 并冻结受影响路径供 spawn 前零 await 复核、保留 `abort_target_oid` 供写后权威 HEAD 核验
        let (abort_target_oid, frozen_abort_paths) =
            ensure_revert_abort_does_not_overwrite_untracked_or_ignored(
                &runner,
                &ctx,
                confirmed_head_oid.as_deref(),
                &extra_envs,
            )
            .await?;

        #[cfg(test)]
        if let Some(hook) = before_spawn_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Revert Abort 测试钩子失败: {err}"))
            })?;
        }

        let args = [
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("core.editor=true"),
            OsString::from("-c"),
            OsString::from("submodule.recurse=false"),
            OsString::from("revert"),
            OsString::from("--abort"),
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
                        "git revert --abort 操作已取消",
                    )?;
                    verify_handle_live_identity_sync(handle_ref, &ctx)?;
                    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                    // W3A-R2-P0-03：启动前零 await 复核原 Revert 操作标记与 sequencer 身份一致
                    let live_seq = capture_revert_sequencer_identity_sync(&ctx.git_dir)?;
                    if live_seq != confirmed_sequencer {
                        return Err(AppError::stale_state(
                            "中止 Revert 前检测到原 Revert 操作标记或 sequencer 身份发生变化，已中止执行，请刷新后重试",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let (live_kind, live_branch, live_oid) =
                        probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir)?;
                    if live_kind != confirmed_head_kind
                        || live_branch != confirmed_head_branch
                        || live_oid != confirmed_head_oid
                    {
                        return Err(AppError::stale_state(
                            "中止 Revert 前检测到 HEAD 已发生外部漂移，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let live_idx = reader::compute_index_fingerprint(&ctx.git_dir)?;
                    if !live_idx.content_equals(&confirmed_index_fp) {
                        return Err(AppError::stale_state(
                            "中止 Revert 前检测到暂存区已发生外部变更，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    // W3A-R6-P0-01：紧邻 spawn 前零 await 复核 Abort 受影响路径冻结磁盘身份
                    if !frozen_abort_paths.is_empty() {
                        verify_frozen_path_presences_sync(
                            &ctx.worktree_root,
                            &frozen_abort_paths,
                            &ctx.operation_id,
                            ctx.base_state_version,
                            ctx.base_index_version,
                            "中止 Revert",
                        )?;
                    }
                    acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "中止 Revert")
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
                    "git revert --abort",
                    "revert_abort",
                    spawned_flag.load(Ordering::Acquire),
                    None,
                ));
            }
        };
        if output.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                "git revert --abort",
                spawned_flag.load(Ordering::Acquire),
            ));
        }
        if is_abnormal_spawned_write_output(&output) {
            let diagnostic_output = assemble_sanitized_hook_failure_detail(
                &output.stderr_lossy(),
                &output.stdout_lossy(),
            );
            return Err(enrich_spawned_abnormal_output_error(
                &output,
                &ctx.operation_id,
                "git revert --abort",
                "中止 Revert",
                "revert_abort",
                spawned_flag.load(Ordering::Acquire),
                diagnostic_output,
                None,
            ));
        }
        if !output.success {
            return Err(classify_git_write_error_with_common_dir(
                &output,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                &ctx.operation_id,
                "git revert --abort",
            ));
        }

        #[cfg(test)]
        if let Some(hook) = after_exec_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Revert Abort 写后探针前测试钩子失败: {err}"))
            })?;
        }

        let mut diagnostic_output =
            assemble_sanitized_hook_failure_detail(&output.stderr_lossy(), &output.stdout_lossy());

        // W3A-R7-P1-01：主写返回退出码 0 后立即观测磁盘 HEAD 是否回到恢复目标，避免重扫失败或未回退时误标为 Clean 成功
        let (conflict_state, post_probe_error) =
            match probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir) {
                Ok((_, _, post_head_oid)) => {
                    let rewound = post_head_oid
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case(&abort_target_oid));
                    if rewound {
                        (PostWriteConflictState::Clean, None)
                    } else {
                        let msg = format!(
                            "git revert --abort 返回退出码 0，但磁盘 HEAD（{}）未回到预期恢复目标（{abort_target_oid}）",
                            post_head_oid.as_deref().unwrap_or("<none>")
                        );
                        diagnostic_output = append_note(diagnostic_output, msg.clone());
                        (
                            PostWriteConflictState::Unknown {
                                probe_error: msg.clone(),
                            },
                            Some(msg),
                        )
                    }
                }
                Err(err) => {
                    let msg = err.message;
                    diagnostic_output = append_note(
                        diagnostic_output,
                        format!("git revert --abort 返回成功，但写后探查 HEAD 失败（{msg}）"),
                    );
                    (
                        PostWriteConflictState::Unknown {
                            probe_error: msg.clone(),
                        },
                        Some(msg),
                    )
                }
            };

        Ok(RevertExecOutcome {
            conflict_state,
            expects_created_commit: false,
            verified_created_commit_oid: None,
            fallback_head_oid: None,
            expected_abort_target_oid: Some(abort_target_oid),
            diagnostic_output,
            post_probe_error,
        })
    };

    let post_closure = move |exec_outcome: RevertExecOutcome, snapshot, rescan_err| async move {
        finalize_revert_response_after_rescan(
            Some((handle_ref, session_token)),
            op_id_for_post,
            "revert_abort",
            "中止 Revert",
            exec_outcome,
            snapshot,
            rescan_err,
        )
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
