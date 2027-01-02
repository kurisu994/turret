//! Stash Apply / Pop / Drop 串行写引擎：
//! - 写锁内唯一 OID 校验并阻断重复 OID 歧义，严禁依赖漂移序号；
//! - 显式覆盖 `-c stash.index=false -c submodule.recurse=false`；
//! - Apply / Pop 写前拦截工作区未跟踪/被忽略文件覆盖及嵌套仓/子模块边界破坏，并在 `pre_spawn_check` 零 `.await` 复核冻结路径（W3A-R3-P0-11）；
//! - Pop 写前强制要求有效第二父，且 `restoreIndex=true` 删备份前纯只读复核第二父独有暂存已真实恢复到 Index（W3A-R3-P0-07）；
//! - 非零退出先探测未合并冲突，再经 `detect_external_lock_considering_conflicts` 防冲突文件名含锁关键词误判（W3A-R3-P1-03）；
//! - 写后冲突状态采用三态 `PostWriteConflictState`，独立探针失败绝不伪装为无冲突（W3A-R3-P1-04）；
//! - 交付响应前零 `.await` 复核不可变会话，拒绝向已关闭会话返回旧快照（W3A-R3-P1-05）；
//! - Pop 第二阶段所有未完成删除路径均在 `drop_error` 保留完整脱敏结构化诊断（W3A-R3-P1-07）；
//! - 已启动子进程执行器异常保留 `processSpawned` 与写入不确定性（W3A-R3-P1-08）。

use super::branch_errors::classify_branch_write_error_with_common_dir;
use super::commit_oid::assemble_sanitized_hook_failure_detail;
use super::ignored_worktree::collect_active_git_operation_markers;
use super::stash_apply_guard::{
    prepare_stash_apply_guard_and_check_conflicts, verify_stash_index_only_entries_restored,
};
use super::stash_sparse_guard::verify_sparse_stash_worktree_restore_after_apply;
#[cfg(test)]
pub(super) use super::stash_reflog::StashDropTestHooks;
use super::stash_reflog::{
    acquire_common_dir_stash_mutex_cancellable, atomic_drop_stash_by_oid_in_write_lock,
    enumerate_stash_reflog_in_write_lock, probe_stash_oid_preserved_readonly,
    resolve_unique_stash_entry, AtomicStashDropOutcome,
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
use super::write_errors::detect_external_lock_considering_conflicts;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, compute_index_fingerprint_async,
    ensure_no_external_index_lock, probe_state_async_cancellable, verify_request_repo_id,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{self, StashExpectedIndexEntry, StashSecondParentInspection};
use crate::ipc::{
    sanitize_json_value, validate_stash_apply_request, validate_stash_drop_request,
    validate_stash_pop_request, AppError, AppErrorCode, RepoOperationKind, StashApplyRequest,
    StashDropRequest, StashDropStatus, StashMutationResponse, StashPopRequest,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};

/// Apply / Pop 写队列内部执行结论
struct StashApplyPopOutcome {
    target_stash_oid: String,
    conflict_state: PostWriteConflictState,
    stash_preserved: bool,
    stash_dropped: bool,
    drop_status: StashDropStatus,
    preservation_uncertain: bool,
    drop_error: Option<AppError>,
    diagnostic_output: Option<String>,
    post_probe_error: Option<String>,
}

/// 依据写后实测 `(preserved, uncertain)` 一致生成备份状态短语（W3A-R2-P1-02，杜绝字段与文案矛盾）
fn format_backup_status_clause(preserved: bool, uncertain: bool) -> &'static str {
    if uncertain {
        "无法确认原 Stash 备份当前是否仍在列表中，请刷新 Stash 列表核实"
    } else if preserved {
        "已实测确认原 Stash 备份仍保留"
    } else {
        "但写后实测原 Stash 备份已不在列表中（可能已被外部进程移除）"
    }
}

/// 依据实际操作意图与写后实测保留状态一致映射未删除场景的 `StashDropStatus`（W3A-R2-P1-02）
fn resolve_non_dropped_status(
    drop_on_clean_success: bool,
    preserved: bool,
    uncertain: bool,
) -> StashDropStatus {
    if uncertain {
        StashDropStatus::Uncertain
    } else if !drop_on_clean_success {
        StashDropStatus::NotRequested
    } else if preserved {
        StashDropStatus::Preserved
    } else {
        StashDropStatus::Uncertain
    }
}

fn append_diagnostic_line(existing: Option<String>, line: String) -> Option<String> {
    match existing {
        Some(prev) if !prev.trim().is_empty() => Some(format!("{prev}\n{line}")),
        _ => Some(line),
    }
}

/// 为 Pop 第二阶段未完成删除路径补齐并脱敏结构化 `AppError`（W3A-R3-P1-07）：
/// 保留原 `code`、`retryable`、`operation_id` 以及既有 `failedStep`/`rolledBack`/`needsManualRecovery`/
/// `rollbackError`/`reason`/`partialWrite` 等诊断字段，同时写入写后实测的 `stashPreserved` 与 `preservationUncertain`。
fn enrich_pop_drop_error(
    mut err: AppError,
    operation_id: &str,
    default_reason: &str,
    default_failed_step: &str,
    preserved: bool,
    uncertain: bool,
    extra_fields: Option<serde_json::Map<String, serde_json::Value>>,
) -> AppError {
    if err.operation_id.is_none() {
        err.operation_id = Some(operation_id.to_string());
    }
    let mut map = match err.details.take() {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(other) => {
            let mut m = serde_json::Map::new();
            m.insert("previousDetails".to_string(), other);
            m
        }
        None => serde_json::Map::new(),
    };
    map.entry("reason".to_string())
        .or_insert_with(|| serde_json::Value::String(default_reason.to_string()));
    map.entry("failedStep".to_string())
        .or_insert_with(|| serde_json::Value::String(default_failed_step.to_string()));
    map.entry("partialWrite".to_string())
        .or_insert(serde_json::Value::Bool(true));
    map.insert(
        "stashPreserved".to_string(),
        serde_json::Value::Bool(preserved),
    );
    map.insert(
        "preservationUncertain".to_string(),
        serde_json::Value::Bool(uncertain),
    );
    if let Some(extra) = extra_fields {
        for (k, v) in extra {
            map.entry(k).or_insert(v);
        }
    }
    err.details = Some(sanitize_json_value(serde_json::Value::Object(map)));
    err.sanitize()
}

/// Apply / Pop 测试专用钩子集合（支持在写前扫描后、apply 后、探针故障、删前与写后重扫阶段注入屏障）
#[cfg(test)]
#[derive(Default)]
pub(super) struct StashApplyPopTestHooks {
    pub(super) before_spawn: Option<Box<dyn FnOnce() + Send + 'static>>,
    pub(super) after_apply_before_probe: Option<Box<dyn FnOnce() + Send + 'static>>,
    pub(super) inject_post_probe_error: Option<String>,
    pub(super) drop_hooks: Option<StashDropTestHooks>,
    pub(super) post_rescan: Option<Box<dyn FnOnce() + Send + 'static>>,
}

/// Apply 与 Pop 共享的受控写锁核心逻辑
#[allow(clippy::too_many_arguments)]
async fn execute_stash_apply_or_pop_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    repo_id: &str,
    expected_stash_oid: &str,
    restore_index: bool,
    operation_id: String,
    expected_state_version: u64,
    expected_index_version: u64,
    drop_on_clean_success: bool,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] hooks: Option<StashApplyPopTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<StashMutationResponse, AppError> {
    let op_label = if drop_on_clean_success {
        "弹出 Stash（Pop）"
    } else {
        "应用 Stash（Apply）"
    };
    let action_name = if drop_on_clean_success {
        "stash_pop"
    } else {
        "stash_apply"
    };
    ensure_active_wave3a_session(handle, session_token, repo_id, &operation_id, op_label)?;

    #[cfg(test)]
    let (before_spawn_hook, after_apply_hook, inject_post_probe_error, drop_hooks, post_rescan_hook) =
        match hooks {
            Some(h) => (
                h.before_spawn,
                h.after_apply_before_probe,
                h.inject_post_probe_error,
                h.drop_hooks,
                h.post_rescan,
            ),
            None => (None, None, None, None, None),
        };

    let expected_oid_lower = expected_stash_oid.to_ascii_lowercase();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), Some(expected_index_version));
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let write_closure = move |ctx: WriteContext| async move {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            &format!("{op_label}已取消"),
        )?;
        ensure_active_wave3a_session(
            handle_ref,
            session_token,
            &ctx.repo_id,
            &ctx.operation_id,
            op_label,
        )?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
        // W3A-R2-P0-10：复用冻结物理节点身份（FileIdentity）复核
        verify_handle_live_identity_async(handle_ref, &ctx).await?;

        // 入口第一时间冻结队列接受请求时的已发布 HEAD 与 Index 基线
        let confirmed_snapshot = handle_ref.latest_snapshot();
        let confirmed_index_fp = handle_ref.latest_index_fingerprint();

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
                    "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再执行{op_label}",
                    probe.operation_kind, probe.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        if probe.head_kind != confirmed_snapshot.head_kind
            || probe.head_branch != confirmed_snapshot.head_branch
            || probe.head_oid != confirmed_snapshot.head_oid
        {
            return Err(AppError::stale_state(
                format!("{op_label}预检期间检测到 HEAD 发生外部漂移，已拒绝执行，请刷新后重试"),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        let pre_head_kind = confirmed_snapshot.head_kind;
        let pre_head_branch = confirmed_snapshot.head_branch.clone();
        let pre_head_oid = confirmed_snapshot.head_oid.clone();
        let live_idx = compute_index_fingerprint_async(&ctx.git_dir).await?;
        if !live_idx.content_equals(&confirmed_index_fp) {
            return Err(AppError::stale_state(
                format!("{op_label}预检期间检测到暂存区发生外部变更，已拒绝执行，请刷新后重试"),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        // W3A-R4-P0-04：Pop 将修改共享 `refs/stash`，按规范 `common_dir` 获取跨 linked worktree 共享 Stash 写互斥锁
        let _stash_common_dir_guard = if drop_on_clean_success {
            Some(
                acquire_common_dir_stash_mutex_cancellable(
                    &ctx.common_dir,
                    &ctx.operation_id,
                    op_label,
                    session_token,
                    ctx.cancel.as_ref(),
                )
                .await?,
            )
        } else {
            None
        };

        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());
        let current_entries =
            enumerate_stash_reflog_in_write_lock(&runner, &ctx, &extra_envs).await?;
        let _unique_entry =
            resolve_unique_stash_entry(&current_entries, &expected_oid_lower, &ctx, op_label)?;

        // W3A-R3-P0-07：强类型第二父（Index）检查，绝不静默返回空集；
        // Pop 时无论 restoreIndex 为 true 还是 false，检查失败或缺失第二父一律写前拒绝并保留备份！
        let second_parent_check = reader::inspect_stash_index_only_paths_readonly(
            &runner,
            &ctx.worktree_root,
            &ctx.git_dir,
            &ctx.common_dir,
            ctx.is_linked_worktree,
            &expected_oid_lower,
        )
        .await;

        let mut expected_index_restore: Option<(String, String, Vec<StashExpectedIndexEntry>)> =
            None;
        let mut index_only_display_paths: Vec<String> = Vec::new();
        let mut index_only_check_failed_msg: Option<String> = None;

        match second_parent_check {
            Ok(StashSecondParentInspection::NoIndexOnlyChanges) => {}
            Ok(StashSecondParentInspection::HasIndexOnlyChanges {
                base_commit_oid,
                index_parent_oid,
                entries,
            }) => {
                index_only_display_paths =
                    entries.iter().map(|e| e.display_path.clone()).collect();
                if drop_on_clean_success && !restore_index {
                    let preview = index_only_display_paths
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(AppError::repo_conflict(
                        format!(
                            "该 Stash 包含仅保存在暂存区（第二父提交）中的独有改动（{preview}），在不启用恢复暂存区（restoreIndex=true）的情况下直接 Pop 会丢失这部分暂存内容，已拒绝删除备份；请启用恢复暂存区或改用 Apply"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "stash_has_index_only_changes",
                        "indexOnlyPaths": index_only_display_paths,
                        "stashPreserved": true,
                    })));
                }
                expected_index_restore = Some((base_commit_oid, index_parent_oid, entries));
            }
            Ok(StashSecondParentInspection::MissingSecondParent { parent_count }) => {
                if drop_on_clean_success {
                    return Err(AppError::repo_conflict(
                        format!(
                            "目标 Stash（OID {expected_oid_lower}）缺少标准第二父（暂存区）提交（仅检测到 {parent_count} 个父提交），无法可靠确认暂存内容，为防止 Pop 误删备份已拒绝执行；请改用 Apply"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "stash_missing_second_parent",
                        "parentCount": parent_count,
                        "stashPreserved": true,
                    })));
                }
                index_only_check_failed_msg = Some(format!(
                    "目标 Stash 仅包含 {parent_count} 个父提交（缺少标准第二父提交）"
                ));
            }
            Err(err) if err.code == AppErrorCode::Cancelled => return Err(err),
            Err(err) => {
                if drop_on_clean_success {
                    return Err(AppError::repo_conflict(
                        format!(
                            "无法核验该 Stash 第二父（暂存区）是否包含独有改动（{}），为防止 Pop 删除备份造成暂存内容丢失已拒绝执行；请改用 Apply",
                            err.message
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "stash_index_only_check_failed",
                        "stashPreserved": true,
                        "inspectError": err.message,
                    })));
                }
                index_only_check_failed_msg = Some(err.message);
            }
        }

        // W3A-R3-P0-11 & P0-07 & W3A-R5-P0-01 / P0-03：写前收集全部受影响路径，拦截未跟踪/被忽略文件覆盖、
        // 嵌套仓/子模块边界破坏以及 `restoreIndex=true` 潜在重置既有暂存风险，并冻结目标路径与祖先目录磁盘身份
        let apply_guard = prepare_stash_apply_guard_and_check_conflicts(
            &runner,
            &ctx,
            &expected_oid_lower,
            restore_index,
            pre_head_oid.as_deref(),
            op_label,
            &extra_envs,
        )
        .await?;

        #[cfg(test)]
        if let Some(hook) = before_spawn_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Stash Apply 临写前测试屏障失败: {err}"))
            })?;
        }

        // 显式覆盖 `-c stash.index=false`，防止全局/仓库配置 `stash.index=true` 隐式恢复暂存区；
        // 启用恢复暂存区时显式覆盖 `-c apply.whitespace=nowarn`，防止 `apply.whitespace=fix` 改写独有暂存字节（W3A-R4-P0-01）
        let mut apply_args = vec![
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("stash.index=false"),
            OsString::from("-c"),
            OsString::from("submodule.recurse=false"),
        ];
        if restore_index {
            apply_args.push(OsString::from("-c"));
            apply_args.push(OsString::from("apply.whitespace=nowarn"));
        }
        apply_args.push(OsString::from("stash"));
        apply_args.push(OsString::from("apply"));
        if restore_index {
            apply_args.push(OsString::from("--index"));
        }
        apply_args.push(OsString::from(&expected_oid_lower));

        let apply_cmd = build_write_git_command_with_auth_and_envs(
            &runner,
            &ctx,
            &apply_args,
            true,
            AuthMode::BackgroundNonInteractive,
            &extra_envs,
        )?;
        let spawned_flag = AtomicBool::new(false);
        let apply_out = match runner
            .run_command_tracking_spawn_with_post_spawn(
                apply_cmd,
                ctx.cancel.as_ref(),
                Some(WRITE_GIT_TIMEOUT),
                Some(&spawned_flag),
                || {
                    check_cancelled(
                        ctx.cancel.as_ref(),
                        &ctx.operation_id,
                        &format!("{op_label}已取消"),
                    )?;
                    verify_handle_live_identity_sync(handle_ref, &ctx)?;
                    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                    if !collect_active_git_operation_markers(&ctx.git_dir).is_empty() {
                        return Err(AppError::repo_conflict(
                            format!("启动{op_label}前检测到仓库进入进行中操作，已中止执行"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let (live_kind, live_branch, live_oid) =
                        probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir)?;
                    if live_kind != pre_head_kind
                        || live_branch != pre_head_branch
                        || live_oid != pre_head_oid
                    {
                        return Err(AppError::stale_state(
                            format!("启动{op_label}前检测到 HEAD 发生外部漂移，已中止执行"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let live_idx_now = reader::compute_index_fingerprint(&ctx.git_dir)?;
                    if !live_idx_now.content_equals(&confirmed_index_fp) {
                        return Err(AppError::stale_state(
                            format!("启动{op_label}前检测到暂存区发生外部变更，已中止执行"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    // W3A-R3-P0-11：零 `.await` 复核全部受影响路径、祖先目录及嵌套仓边界的冻结磁盘身份
                    verify_frozen_path_presences_sync(
                        &ctx.worktree_root,
                        &apply_guard.frozen_presences,
                        &ctx.operation_id,
                        ctx.base_state_version,
                        ctx.base_index_version,
                        op_label,
                    )?;
                    acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, op_label)
                },
                || {},
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                // W3A-R3-P1-08：若子进程已启动后发生异常，保留写入不确定性并实测备份保留状态
                let spawned = spawned_flag.load(Ordering::Acquire);
                let extra = if spawned {
                    let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                        &runner,
                        &ctx,
                        &expected_oid_lower,
                        &extra_envs,
                    )
                    .await;
                    let mut m = serde_json::Map::new();
                    m.insert(
                        "stashPreserved".to_string(),
                        serde_json::Value::Bool(preserved),
                    );
                    m.insert(
                        "preservationUncertain".to_string(),
                        serde_json::Value::Bool(uncertain),
                    );
                    Some(m)
                } else {
                    None
                };
                return Err(enrich_spawned_process_failure_error(
                    err,
                    &ctx.operation_id,
                    op_label,
                    action_name,
                    spawned,
                    extra,
                ));
            }
        };

        // W3A-R2-P1-14：区分启动前取消与启动后取消
        if apply_out.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                op_label,
                spawned_flag.load(Ordering::Acquire),
            ));
        }

        let raw_stderr = apply_out.stderr_lossy();
        let raw_stdout = apply_out.stdout_lossy();
        let diagnostic_output = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);

        if is_abnormal_spawned_write_output(&apply_out) {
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
                Err(pe) => (None, Some(pe.message)),
            };
            let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                &runner,
                &ctx,
                &expected_oid_lower,
                &extra_envs,
            )
            .await;
            let mut extra = serde_json::Map::new();
            extra.insert(
                "stashPreserved".to_string(),
                serde_json::Value::Bool(preserved),
            );
            extra.insert(
                "preservationUncertain".to_string(),
                serde_json::Value::Bool(uncertain),
            );
            if let Some(p) = post_probe {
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
            }
            if let Some(pe) = post_probe_err_msg {
                extra.insert("postProbeError".to_string(), serde_json::Value::String(pe));
            }
            return Err(enrich_spawned_abnormal_output_error(
                &apply_out,
                &ctx.operation_id,
                "git stash apply",
                op_label,
                action_name,
                spawned_flag.load(Ordering::Acquire),
                diagnostic_output,
                Some(extra),
            ));
        }

        if !apply_out.success {
            // W3A-R3-P1-03 & P1-04：先采集写后冲突探针，再联合冲突态判定外部锁（防含锁关键词的冲突文件名抢占真实冲突路径）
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
                Err(pe) => (None, Some(pe.message)),
            };
            let has_unmerged = post_probe.as_ref().is_some_and(|p| p.conflict_count > 0);

            if let Some(lock_path) = detect_external_lock_considering_conflicts(
                &raw_stderr,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                has_unmerged,
            ) {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let mut err = AppError::external_lock(
                    format!("外部 Git 锁阻塞了{op_label}，{backup_clause}"),
                    lock_path,
                );
                err.operation_id = Some(ctx.operation_id.clone());
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "stashPreserved".to_string(),
                    serde_json::Value::Bool(preserved),
                );
                extra.insert(
                    "preservationUncertain".to_string(),
                    serde_json::Value::Bool(uncertain),
                );
                if let Some(pe) = post_probe_err_msg {
                    extra.insert("postProbeError".to_string(), serde_json::Value::String(pe));
                }
                err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
                return Err(err);
            }

            let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                &runner,
                &ctx,
                &expected_oid_lower,
                &extra_envs,
            )
            .await;

            // W3A-R2-P1-05：结构化判定致命错误与第三父未跟踪恢复次生失败，同时完整保留 tracked 冲突事实
            if let Some(fatal_reason) = detect_fatal_or_secondary_failure_reason(&apply_out, true) {
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let mut err = if fatal_reason == "stash_untracked_restore_failed" {
                    AppError::repo_conflict(
                        format!(
                            "{op_label} 在恢复未跟踪文件时失败（可能与工作区已有文件冲突），{backup_clause}{}",
                            diagnostic_output
                                .as_deref()
                                .map(|d| format!("：{d}"))
                                .unwrap_or_default()
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                } else {
                    classify_branch_write_error_with_common_dir(
                        &apply_out,
                        &ctx.git_dir,
                        Some(&ctx.common_dir),
                        &ctx.operation_id,
                        "git stash apply",
                        None,
                    )
                };
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "reason".to_string(),
                    serde_json::Value::String(fatal_reason.to_string()),
                );
                extra.insert("secondaryError".to_string(), serde_json::Value::Bool(true));
                extra.insert(
                    "stashPreserved".to_string(),
                    serde_json::Value::Bool(preserved),
                );
                extra.insert(
                    "preservationUncertain".to_string(),
                    serde_json::Value::Bool(uncertain),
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
                }
                if let Some(pe) = post_probe_err_msg {
                    extra.insert("postProbeError".to_string(), serde_json::Value::String(pe));
                }
                extra.insert(
                    "diagnostic".to_string(),
                    serde_json::json!(diagnostic_output),
                );
                err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
                return Err(err);
            }

            if has_unmerged {
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let diag = if !preserved || uncertain {
                    append_diagnostic_line(
                        diagnostic_output,
                        format!("提示：应用产生合并冲突且未执行自动删除，{backup_clause}"),
                    )
                } else {
                    diagnostic_output
                };
                return Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Conflicts,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(
                        drop_on_clean_success,
                        preserved,
                        uncertain,
                    ),
                    preservation_uncertain: uncertain,
                    drop_error: None,
                    diagnostic_output: diag,
                    post_probe_error: None,
                });
            }

            let mut err = classify_branch_write_error_with_common_dir(
                &apply_out,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                &ctx.operation_id,
                "git stash apply",
                post_probe.as_ref(),
            );
            let mut extra = serde_json::Map::new();
            extra.insert(
                "stashPreserved".to_string(),
                serde_json::Value::Bool(preserved),
            );
            extra.insert(
                "preservationUncertain".to_string(),
                serde_json::Value::Bool(uncertain),
            );
            if let Some(pe) = post_probe_err_msg {
                extra.insert("postProbeError".to_string(), serde_json::Value::String(pe));
            }
            err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
            return Err(err);
        }

        #[cfg(test)]
        if let Some(hook) = after_apply_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Stash Apply 写后测试屏障失败: {err}"))
            })?;
        }

        // W3A-R2-P1-06 / W3A-R3-P1-04：Apply 主命令已以退出码 0 成功，后续状态探针失败绝不丢掉“已应用”结论，
        // 也绝不把探针失败伪装成 Clean（置为 PostWriteConflictState::Unknown）！
        #[cfg(test)]
        let post_probe_res = if let Some(injected_msg) = inject_post_probe_error {
            Err(AppError::io_error(injected_msg))
        } else {
            probe_state_async_cancellable(
                &ctx.worktree_root,
                &ctx.env_state,
                &ctx.git_env_overrides,
                None,
                &ctx.operation_id,
            )
            .await
        };
        #[cfg(not(test))]
        let post_probe_res = probe_state_async_cancellable(
            &ctx.worktree_root,
            &ctx.env_state,
            &ctx.git_env_overrides,
            None,
            &ctx.operation_id,
        )
        .await;

        let post_probe = match post_probe_res {
            Ok(p) => p,
            Err(probe_err) => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let probe_msg = probe_err.message.clone();
                let diag = append_diagnostic_line(
                    diagnostic_output,
                    format!(
                        "Stash 已成功应用到工作区，但写后状态探针失败（{probe_msg}），已跳过自动删除，{backup_clause}"
                    ),
                );
                let drop_error = if drop_on_clean_success {
                    Some(enrich_pop_drop_error(
                        probe_err,
                        &ctx.operation_id,
                        "stash_pop_post_probe_failed",
                        "post_apply_probe",
                        preserved,
                        uncertain,
                        None,
                    ))
                } else {
                    None
                };
                return Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Unknown {
                        probe_error: probe_msg.clone(),
                    },
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: if drop_on_clean_success || uncertain {
                        StashDropStatus::Uncertain
                    } else {
                        StashDropStatus::NotRequested
                    },
                    preservation_uncertain: uncertain,
                    drop_error,
                    diagnostic_output: diag,
                    post_probe_error: Some(probe_msg),
                });
            }
        };

        if post_probe.conflict_count > 0 {
            let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                &runner,
                &ctx,
                &expected_oid_lower,
                &extra_envs,
            )
            .await;
            let backup_clause = format_backup_status_clause(preserved, uncertain);
            let diag = if !preserved || uncertain {
                append_diagnostic_line(
                    diagnostic_output,
                    format!("提示：写后检测到合并冲突且未执行自动删除，{backup_clause}"),
                )
            } else {
                diagnostic_output
            };
            return Ok(StashApplyPopOutcome {
                target_stash_oid: expected_oid_lower,
                conflict_state: PostWriteConflictState::Conflicts,
                stash_preserved: preserved,
                stash_dropped: false,
                drop_status: resolve_non_dropped_status(
                    drop_on_clean_success,
                    preserved,
                    uncertain,
                ),
                preservation_uncertain: uncertain,
                drop_error: None,
                diagnostic_output: diag,
                post_probe_error: None,
            });
        }

        if !drop_on_clean_success {
            let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                &runner,
                &ctx,
                &expected_oid_lower,
                &extra_envs,
            )
            .await;
            let backup_clause = format_backup_status_clause(preserved, uncertain);
            let mut diag = diagnostic_output;
            if let Some(inspect_err) = index_only_check_failed_msg {
                diag = append_diagnostic_line(
                    diag,
                    format!(
                        "提示：未能完整检查该 Stash 第二父独有暂存内容（{inspect_err}），{backup_clause}"
                    ),
                );
            } else if !restore_index && !index_only_display_paths.is_empty() {
                diag = append_diagnostic_line(
                    diag,
                    format!(
                        "提示：该 Stash 包含仅保存在暂存区（第二父）中的独有改动（{}），本次未启用恢复暂存区选项，{backup_clause}",
                        index_only_display_paths
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            } else if !preserved || uncertain {
                diag = append_diagnostic_line(
                    diag,
                    format!("Stash 已成功应用到工作区，{backup_clause}"),
                );
            }
            return Ok(StashApplyPopOutcome {
                target_stash_oid: expected_oid_lower,
                conflict_state: PostWriteConflictState::Clean,
                stash_preserved: preserved,
                stash_dropped: false,
                drop_status: if uncertain {
                    StashDropStatus::Uncertain
                } else {
                    StashDropStatus::NotRequested
                },
                preservation_uncertain: uncertain,
                drop_error: None,
                diagnostic_output: diag,
                post_probe_error: None,
            });
        }

        // W3A-R3-P0-07：Pop(`restoreIndex=true`) 且存在第二父独有暂存时，删备份前纯只读验证 Index 确实已恢复
        if restore_index {
            if let Some((base_commit_oid, index_parent_oid, expected_entries)) =
                expected_index_restore
            {
                match verify_stash_index_only_entries_restored(
                    &runner,
                    &ctx,
                    &base_commit_oid,
                    &index_parent_oid,
                    pre_head_oid.as_deref(),
                    &expected_entries,
                    &apply_guard.pre_apply_index_entries,
                    &extra_envs,
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(mismatches)) => {
                        let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                            &runner,
                            &ctx,
                            &expected_oid_lower,
                            &extra_envs,
                        )
                        .await;
                        let backup_clause = format_backup_status_clause(preserved, uncertain);
                        let summary = mismatches
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("；");
                        let msg = format!(
                            "Stash 已应用到工作区，但删备份前复核第二父独有暂存未通过（{summary}），已跳过删除；{backup_clause}"
                        );
                        let mut extra = serde_json::Map::new();
                        extra.insert(
                            "mismatchedEntries".to_string(),
                            serde_json::json!(mismatches),
                        );
                        extra.insert(
                            "expectedStashOid".to_string(),
                            serde_json::Value::String(expected_oid_lower.clone()),
                        );
                        let drop_err = enrich_pop_drop_error(
                            AppError::repo_conflict(
                                msg.clone(),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ),
                            &ctx.operation_id,
                            "stash_pop_index_restore_verification_failed",
                            "verify_index_restore",
                            preserved,
                            uncertain,
                            Some(extra),
                        );
                        return Ok(StashApplyPopOutcome {
                            target_stash_oid: expected_oid_lower,
                            conflict_state: PostWriteConflictState::Clean,
                            stash_preserved: preserved,
                            stash_dropped: false,
                            drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                            preservation_uncertain: uncertain,
                            drop_error: Some(drop_err),
                            diagnostic_output: append_diagnostic_line(diagnostic_output, msg),
                            post_probe_error: None,
                        });
                    }
                    Err(verify_err) => {
                        let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                            &runner,
                            &ctx,
                            &expected_oid_lower,
                            &extra_envs,
                        )
                        .await;
                        let backup_clause = format_backup_status_clause(preserved, uncertain);
                        let verify_msg = verify_err.message.clone();
                        let diag_msg = format!(
                            "Stash 已应用到工作区，但删备份前读取暂存区复核第二父独有暂存失败（{verify_msg}），已跳过删除；{backup_clause}"
                        );
                        let mut extra = serde_json::Map::new();
                        extra.insert(
                            "expectedStashOid".to_string(),
                            serde_json::Value::String(expected_oid_lower.clone()),
                        );
                        let drop_err = enrich_pop_drop_error(
                            verify_err,
                            &ctx.operation_id,
                            "stash_pop_index_restore_verification_failed",
                            "verify_index_restore",
                            preserved,
                            uncertain,
                            Some(extra),
                        );
                        return Ok(StashApplyPopOutcome {
                            target_stash_oid: expected_oid_lower,
                            conflict_state: PostWriteConflictState::Clean,
                            stash_preserved: preserved,
                            stash_dropped: false,
                            drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                            preservation_uncertain: uncertain,
                            drop_error: Some(drop_err),
                            diagnostic_output: append_diagnostic_line(diagnostic_output, diag_msg),
                            post_probe_error: Some(verify_msg),
                        });
                    }
                }
            }
        }

        // W3A-R7-P0-02：稀疏检出（`SKIP_WORKTREE` / `core.sparseCheckout`）下 Pop 删备份前，
        // 必须纯只读实证全部受稀疏标志影响的目标路径（尤其是工作区独有修改 `stash^2 -> stash`）均已完整恢复；
        // 无法证明完整恢复时禁止自动 Drop 并保留原 Stash 备份！
        match verify_sparse_stash_worktree_restore_after_apply(
            &runner,
            &ctx,
            &expected_oid_lower,
            restore_index,
            &apply_guard,
            &extra_envs,
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(incomplete_paths)) => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let summary = incomplete_paths
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("；");
                let msg = format!(
                    "稀疏检出下 Stash 应用返回成功，但写后核验发现部分工作区独有修改未完整恢复（{summary}），已禁止自动删除备份；{backup_clause}"
                );
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "incompletePaths".to_string(),
                    serde_json::json!(incomplete_paths),
                );
                extra.insert(
                    "expectedStashOid".to_string(),
                    serde_json::Value::String(expected_oid_lower.clone()),
                );
                let drop_err = enrich_pop_drop_error(
                    AppError::repo_conflict(
                        msg.clone(),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ),
                    &ctx.operation_id,
                    "stash_pop_sparse_worktree_restore_incomplete",
                    "verify_sparse_worktree_restore",
                    preserved,
                    uncertain,
                    Some(extra),
                );
                return Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: append_diagnostic_line(diagnostic_output, msg),
                    post_probe_error: None,
                });
            }
            Err(verify_err) => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let verify_msg = verify_err.message.clone();
                let diag_msg = format!(
                    "稀疏检出下 Stash 应用完成，但删备份前核验工作区独有修改恢复完整性失败（{verify_msg}），已跳过自动删除；{backup_clause}"
                );
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "expectedStashOid".to_string(),
                    serde_json::Value::String(expected_oid_lower.clone()),
                );
                let drop_err = enrich_pop_drop_error(
                    verify_err,
                    &ctx.operation_id,
                    "stash_pop_sparse_worktree_restore_incomplete",
                    "verify_sparse_worktree_restore",
                    preserved,
                    uncertain,
                    Some(extra),
                );
                return Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: append_diagnostic_line(diagnostic_output, diag_msg),
                    post_probe_error: Some(verify_msg),
                });
            }
        }

        // Pop 第二阶段：若在删除开始前已取消，直接实测备份状态并返回“已应用、未删除”及结构化 `drop_error`
        if ctx
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                &runner,
                &ctx,
                &expected_oid_lower,
                &extra_envs,
            )
            .await;
            let backup_clause = format_backup_status_clause(preserved, uncertain);
            let msg = format!(
                "Stash 已成功应用到工作区，但在删除原 Stash 条目前收到取消请求，未执行删除；{backup_clause}"
            );
            let drop_err = enrich_pop_drop_error(
                AppError::cancelled(Some(ctx.operation_id.clone()), msg.clone(), None, None),
                &ctx.operation_id,
                "cancelled_before_pop_drop",
                "pop_drop_precheck",
                preserved,
                uncertain,
                None,
            );
            return Ok(StashApplyPopOutcome {
                target_stash_oid: expected_oid_lower,
                conflict_state: PostWriteConflictState::Clean,
                stash_preserved: preserved,
                stash_dropped: false,
                drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                preservation_uncertain: uncertain,
                drop_error: Some(drop_err),
                diagnostic_output: Some(msg),
                post_probe_error: None,
            });
        }

        #[cfg(test)]
        let drop_res = atomic_drop_stash_by_oid_in_write_lock(
            handle_ref,
            session_token,
            &runner,
            &ctx,
            &expected_oid_lower,
            &extra_envs,
            drop_hooks,
        )
        .await;
        #[cfg(not(test))]
        let drop_res = atomic_drop_stash_by_oid_in_write_lock(
            handle_ref,
            session_token,
            &runner,
            &ctx,
            &expected_oid_lower,
            &extra_envs,
            None,
        )
        .await;

        match drop_res {
            Ok(AtomicStashDropOutcome::Dropped { .. }) => Ok(StashApplyPopOutcome {
                target_stash_oid: expected_oid_lower,
                conflict_state: PostWriteConflictState::Clean,
                stash_preserved: false,
                stash_dropped: true,
                drop_status: StashDropStatus::Dropped,
                preservation_uncertain: false,
                drop_error: None,
                diagnostic_output,
                post_probe_error: None,
            }),
            Ok(AtomicStashDropOutcome::NotFound) => {
                let diag = format!(
                    "Stash 已成功应用到工作区，但删除前实测发现目标条目（OID {expected_oid_lower}）已不在列表中（已被外部移除），未删除其他条目"
                );
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "expectedStashOid".to_string(),
                    serde_json::Value::String(expected_oid_lower.clone()),
                );
                let drop_err = enrich_pop_drop_error(
                    AppError::stale_state(
                        diag.clone(),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ),
                    &ctx.operation_id,
                    "stash_pop_drop_target_not_found",
                    "pop_drop",
                    false,
                    false,
                    Some(extra),
                );
                Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: false,
                    stash_dropped: false,
                    // 目标已不在列表中，绝不谎称 `Preserved`
                    drop_status: StashDropStatus::Uncertain,
                    preservation_uncertain: false,
                    drop_error: Some(drop_err),
                    diagnostic_output: Some(diag),
                    post_probe_error: None,
                })
            }
            Ok(AtomicStashDropOutcome::DuplicateAmbiguous {
                count,
                matching_refs,
            }) => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let diag = format!(
                    "Stash 已成功应用到工作区，但删除前检测到 {count} 条相同 OID 的重复记录（{}），为防误删未执行删除；{backup_clause}",
                    matching_refs.join(", ")
                );
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "expectedStashOid".to_string(),
                    serde_json::Value::String(expected_oid_lower.clone()),
                );
                extra.insert("duplicateCount".to_string(), serde_json::json!(count));
                extra.insert("matchingRefs".to_string(), serde_json::json!(matching_refs));
                let drop_err = enrich_pop_drop_error(
                    AppError::repo_conflict(
                        diag.clone(),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ),
                    &ctx.operation_id,
                    "ambiguous_duplicate_stash_oid",
                    "pop_drop",
                    preserved,
                    uncertain,
                    Some(extra),
                );
                Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: Some(diag),
                    post_probe_error: None,
                })
            }
            Ok(AtomicStashDropOutcome::ExternalLock { lock_path }) => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let diag = format!(
                    "Stash 已成功应用到工作区，但外部 Git 锁（{lock_path}）阻塞了自动删除；{backup_clause}"
                );
                let drop_err = enrich_pop_drop_error(
                    AppError::external_lock(diag.clone(), Some(lock_path)),
                    &ctx.operation_id,
                    "stash_pop_drop_external_lock",
                    "pop_drop",
                    preserved,
                    uncertain,
                    None,
                );
                Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: Some(diag),
                    post_probe_error: None,
                })
            }
            Err(err) if err.code == AppErrorCode::Cancelled => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let diag = format!(
                    "Stash 已成功应用到工作区，但删除阶段收到取消信号并已中止；{backup_clause}"
                );
                let drop_err = enrich_pop_drop_error(
                    err,
                    &ctx.operation_id,
                    "stash_pop_drop_cancelled",
                    "pop_drop",
                    preserved,
                    uncertain,
                    None,
                );
                Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: Some(diag),
                    post_probe_error: None,
                })
            }
            Err(err) if err.code == AppErrorCode::StaleState => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let diag = format!(
                    "Stash 已成功应用到工作区，但删除提交前会话已关闭或仓库身份变化（{}），未执行删除；{backup_clause}",
                    err.message
                );
                let drop_err = enrich_pop_drop_error(
                    err,
                    &ctx.operation_id,
                    "stash_pop_drop_stale_state",
                    "pop_drop",
                    preserved,
                    uncertain,
                    None,
                );
                Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: resolve_non_dropped_status(true, preserved, uncertain),
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: Some(diag),
                    post_probe_error: None,
                })
            }
            Err(err) => {
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                )
                .await;
                let backup_clause = format_backup_status_clause(preserved, uncertain);
                let err_msg = err.message.clone();
                let diag = format!(
                    "Stash 已成功应用到工作区，但删除原 Stash 时发生异常（{err_msg}）；{backup_clause}"
                );
                let drop_err = enrich_pop_drop_error(
                    err,
                    &ctx.operation_id,
                    "stash_pop_drop_failed",
                    "pop_drop",
                    preserved,
                    uncertain,
                    None,
                );
                Ok(StashApplyPopOutcome {
                    target_stash_oid: expected_oid_lower,
                    conflict_state: PostWriteConflictState::Clean,
                    stash_preserved: preserved,
                    stash_dropped: false,
                    drop_status: StashDropStatus::Uncertain,
                    preservation_uncertain: uncertain,
                    drop_error: Some(drop_err),
                    diagnostic_output: Some(diag),
                    post_probe_error: Some(err_msg),
                })
            }
        }
    };

    let post_closure =
        move |exec_outcome: StashApplyPopOutcome, snapshot, rescan_err| async move {
            let effective_probe_err = exec_outcome
                .post_probe_error
                .as_deref()
                .or_else(|| exec_outcome.conflict_state.probe_error());

            if let Some(err) = rescan_err {
                let completion_status = match &exec_outcome.conflict_state {
                    PostWriteConflictState::Unknown { .. } => WriteCompletionStatus::OutcomeUnknown,
                    PostWriteConflictState::Conflicts => WriteCompletionStatus::PartialWithConflicts,
                    PostWriteConflictState::Clean => {
                        if drop_on_clean_success && !exec_outcome.stash_dropped {
                            WriteCompletionStatus::PartialAppliedNotDropped
                        } else {
                            WriteCompletionStatus::Succeeded
                        }
                    }
                };
                let known_outcome = serde_json::json!({
                    "targetStashOid": exec_outcome.target_stash_oid,
                    "hasConflicts": exec_outcome.conflict_state.known_bool(),
                    "conflictState": exec_outcome.conflict_state.as_str(),
                    "stashPreserved": exec_outcome.stash_preserved,
                    "stashDropped": exec_outcome.stash_dropped,
                    "dropStatus": exec_outcome.drop_status,
                    "preservationUncertain": exec_outcome.preservation_uncertain,
                    "dropError": exec_outcome.drop_error,
                    "diagnosticOutput": exec_outcome.diagnostic_output,
                });
                // W3A-R3-P1-05：重扫失败路径若会话已关闭，同样拒绝交付旧快照并保留完整恢复诊断
                ensure_wave3a_session_before_delivery(
                    handle_ref,
                    session_token,
                    &op_id_for_post,
                    action_name,
                    op_label,
                    completion_status,
                    known_outcome.clone(),
                    Some(&err),
                    effective_probe_err,
                )?;
                return Err(enrich_post_write_rescan_failure_with_status(
                    err,
                    &op_id_for_post,
                    &snapshot,
                    action_name,
                    completion_status,
                    known_outcome,
                    effective_probe_err,
                ));
            }

            // W3A-R3-P1-04：权威重扫成功时，优先采用权威 `snapshot.conflict_count > 0` 确认最终冲突态，
            // 并完整保留此前独立状态探针失败的诊断文本，绝不掩盖探针故障
            let effective_has_conflicts = match &exec_outcome.conflict_state {
                PostWriteConflictState::Conflicts => true,
                PostWriteConflictState::Clean | PostWriteConflictState::Unknown { .. } => {
                    snapshot.conflict_count > 0
                }
            };
            let mut diagnostic_output = exec_outcome.diagnostic_output;
            if let PostWriteConflictState::Unknown { probe_error } = &exec_outcome.conflict_state {
                if snapshot.conflict_count > 0 {
                    diagnostic_output = append_diagnostic_line(
                        diagnostic_output,
                        format!(
                            "写后权威重扫已确认存在 {} 个合并冲突（此前独立探针曾报错：{}）",
                            snapshot.conflict_count, probe_error
                        ),
                    );
                } else if diagnostic_output
                    .as_deref()
                    .is_none_or(|d| !d.contains(probe_error.as_str()))
                {
                    diagnostic_output = append_diagnostic_line(
                        diagnostic_output,
                        format!("写后独立状态探针曾报错（{probe_error}），已以权威重扫结果为准"),
                    );
                }
            }

            let delivery_completion_status = if effective_has_conflicts {
                WriteCompletionStatus::PartialWithConflicts
            } else if drop_on_clean_success && !exec_outcome.stash_dropped {
                WriteCompletionStatus::PartialAppliedNotDropped
            } else {
                WriteCompletionStatus::Succeeded
            };
            let delivery_known_outcome = serde_json::json!({
                "targetStashOid": exec_outcome.target_stash_oid,
                "hasConflicts": effective_has_conflicts,
                "conflictState": if effective_has_conflicts { "conflicts" } else { "clean" },
                "stashPreserved": exec_outcome.stash_preserved,
                "stashDropped": exec_outcome.stash_dropped,
                "dropStatus": exec_outcome.drop_status,
                "preservationUncertain": exec_outcome.preservation_uncertain,
                "dropError": exec_outcome.drop_error,
                "diagnosticOutput": diagnostic_output,
            });
            // W3A-R3-P1-05：最终交付响应前零 `.await` 复核不可变会话令牌
            ensure_wave3a_session_before_delivery(
                handle_ref,
                session_token,
                &op_id_for_post,
                action_name,
                op_label,
                delivery_completion_status,
                delivery_known_outcome,
                None,
                effective_probe_err,
            )?;

            let resp = StashMutationResponse {
                operation_id: op_id_for_post,
                snapshot: snapshot.clone(),
                target_stash_oid: exec_outcome.target_stash_oid,
                has_conflicts: effective_has_conflicts,
                stash_preserved: exec_outcome.stash_preserved,
                stash_dropped: exec_outcome.stash_dropped,
                drop_status: exec_outcome.drop_status,
                preservation_uncertain: exec_outcome.preservation_uncertain,
                drop_error: exec_outcome.drop_error,
                diagnostic_output,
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

/// 在不可变仓库会话令牌约束下应用指定 OID 对应的 Stash（成功后保留原条目）
pub async fn stash_apply_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashApplyRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashMutationResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_apply_request(&request)?;
    execute_stash_apply_or_pop_internal(
        handle,
        session_token,
        &request.repo_id,
        &request.expected_stash_oid,
        request.restore_index,
        request.operation_id,
        request.expected_state_version,
        request.expected_index_version,
        false,
        cancel,
        None,
    )
    .await
}

#[cfg(test)]
pub(super) async fn stash_apply_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashApplyRequest,
    cancel: Option<&CancellationToken>,
    hooks: StashApplyPopTestHooks,
) -> Result<StashMutationResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_apply_request(&request)?;
    execute_stash_apply_or_pop_internal(
        handle,
        session_token,
        &request.repo_id,
        &request.expected_stash_oid,
        request.restore_index,
        request.operation_id,
        request.expected_state_version,
        request.expected_index_version,
        false,
        cancel,
        Some(hooks),
    )
    .await
}

/// 在不可变仓库会话令牌约束下弹出指定 OID 对应的 Stash
pub async fn stash_pop_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashPopRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashMutationResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_pop_request(&request)?;
    execute_stash_apply_or_pop_internal(
        handle,
        session_token,
        &request.repo_id,
        &request.expected_stash_oid,
        request.restore_index,
        request.operation_id,
        request.expected_state_version,
        request.expected_index_version,
        true,
        cancel,
        None,
    )
    .await
}

#[cfg(test)]
pub(super) async fn stash_pop_with_before_drop_lock_hook(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashPopRequest,
    cancel: Option<&CancellationToken>,
    before_drop_lock_hook: Option<Box<dyn FnOnce() + Send + 'static>>,
) -> Result<StashMutationResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_pop_request(&request)?;
    let hooks = before_drop_lock_hook.map(|h| StashApplyPopTestHooks {
        drop_hooks: Some(StashDropTestHooks {
            before_lock: Some(h),
            ..Default::default()
        }),
        ..Default::default()
    });
    execute_stash_apply_or_pop_internal(
        handle,
        session_token,
        &request.repo_id,
        &request.expected_stash_oid,
        request.restore_index,
        request.operation_id,
        request.expected_state_version,
        request.expected_index_version,
        true,
        cancel,
        hooks,
    )
    .await
}

#[cfg(test)]
pub(super) async fn stash_pop_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashPopRequest,
    cancel: Option<&CancellationToken>,
    hooks: StashApplyPopTestHooks,
) -> Result<StashMutationResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_pop_request(&request)?;
    execute_stash_apply_or_pop_internal(
        handle,
        session_token,
        &request.repo_id,
        &request.expected_stash_oid,
        request.restore_index,
        request.operation_id,
        request.expected_state_version,
        request.expected_index_version,
        true,
        cancel,
        Some(hooks),
    )
    .await
}

/// 在不可变仓库会话令牌约束下按稳定 `expectedStashOid` 精确删除对应 Stash 条目
pub async fn stash_drop_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDropRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashMutationResponse, AppError> {
    stash_drop_internal(handle, session_token, request, cancel, None).await
}

#[cfg(test)]
pub(super) async fn stash_drop_with_before_lock_hook(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDropRequest,
    cancel: Option<&CancellationToken>,
    before_lock_hook: Option<Box<dyn FnOnce() + Send + 'static>>,
) -> Result<StashMutationResponse, AppError> {
    let hooks = before_lock_hook.map(|h| StashDropTestHooks {
        before_lock: Some(h),
        ..Default::default()
    });
    stash_drop_internal(handle, session_token, request, cancel, hooks).await
}

#[cfg(test)]
pub(crate) async fn stash_drop_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDropRequest,
    cancel: Option<&CancellationToken>,
    hooks: StashDropTestHooks,
) -> Result<StashMutationResponse, AppError> {
    stash_drop_internal(handle, session_token, request, cancel, Some(hooks)).await
}

async fn stash_drop_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDropRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] drop_hooks: Option<StashDropTestHooks>,
    #[cfg(not(test))] _drop_hooks: Option<()>,
) -> Result<StashMutationResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_drop_request(&request)?;
    let operation_id = request.operation_id.clone();
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &operation_id,
        "删除 Stash（Drop）",
    )?;

    let expected_oid_lower = request.expected_stash_oid.to_ascii_lowercase();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone()).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "删除 Stash 操作已取消",
                )?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "删除 Stash（Drop）",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                // W3A-R2-P0-10：复用冻结物理节点身份（FileIdentity）复核
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                // W3A-R4-P0-04：Drop 修改共享 `refs/stash`，按规范 `common_dir` 获取跨 linked worktree 共享写互斥锁
                let _stash_common_dir_guard = acquire_common_dir_stash_mutex_cancellable(
                    &ctx.common_dir,
                    &ctx.operation_id,
                    "删除 Stash（Drop）",
                    session_token,
                    ctx.cancel.as_ref(),
                )
                .await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let current_entries =
                    enumerate_stash_reflog_in_write_lock(&runner, &ctx, &extra_envs).await?;
                let _ = resolve_unique_stash_entry(
                    &current_entries,
                    &expected_oid_lower,
                    &ctx,
                    "删除 Stash（Drop）",
                )?;

                #[cfg(test)]
                let drop_outcome = atomic_drop_stash_by_oid_in_write_lock(
                    handle_ref,
                    session_token,
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                    drop_hooks,
                )
                .await?;
                #[cfg(not(test))]
                let drop_outcome = atomic_drop_stash_by_oid_in_write_lock(
                    handle_ref,
                    session_token,
                    &runner,
                    &ctx,
                    &expected_oid_lower,
                    &extra_envs,
                    None,
                )
                .await?;

                match drop_outcome {
                    AtomicStashDropOutcome::Dropped {
                        pre_entries,
                        dropped_index,
                        is_files_backend,
                        pre_logs_bytes,
                    } => {
                        // R2-01 / R2-02：使用实际成功定位轮次的写前完整 Stash 列表与原始 reflog 字节，
                        // 并严格校验写后列表是否恰好等于写前列表移除目标条目（含 OID 与消息）
                        let pre_captured: Vec<crate::undo_stack::types::CapturedStashEntry> =
                            pre_entries
                                .into_iter()
                                .map(|e| crate::undo_stack::types::CapturedStashEntry {
                                    oid: e.stash_oid,
                                    message: e.message,
                                })
                                .collect();
                        let finalize_res =
                            crate::undo_stack::finalize_drop_stash_undo_record_verified(
                                handle_ref,
                                &ctx,
                                &expected_oid_lower,
                                pre_captured,
                                dropped_index,
                                is_files_backend,
                                pre_logs_bytes,
                            )
                            .await;
                        let undo_outcome = crate::undo_stack::capture::flatten_finalize_outcome(
                            "删除 Stash",
                            finalize_res,
                        );
                        Ok((expected_oid_lower, undo_outcome))
                    }
                    AtomicStashDropOutcome::NotFound => Err(AppError::stale_state(
                        format!(
                            "删除前检测到预期条目（OID {expected_oid_lower}）已不在 Stash 列表中，已中止删除且未触碰其他条目"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )),
                    AtomicStashDropOutcome::DuplicateAmbiguous {
                        count,
                        matching_refs,
                    } => Err(AppError::repo_conflict(
                        format!(
                            "删除前检测到 {count} 条相同提交 OID（{expected_oid_lower}）的重复记录（{}），为防误删已拒绝删除",
                            matching_refs.join(", ")
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "ambiguous_duplicate_stash_oid",
                        "expectedStashOid": expected_oid_lower,
                        "duplicateCount": count,
                        "matchingRefs": matching_refs,
                    }))),
                    AtomicStashDropOutcome::ExternalLock { lock_path } => {
                        let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                            &runner,
                            &ctx,
                            &expected_oid_lower,
                            &extra_envs,
                        )
                        .await;
                        let backup_clause = format_backup_status_clause(preserved, uncertain);
                        let mut err = AppError::external_lock(
                            format!("外部 Git 锁（{lock_path}）阻塞了删除 Stash，{backup_clause}"),
                            Some(lock_path),
                        );
                        err.operation_id = Some(ctx.operation_id.clone());
                        let mut extra = serde_json::Map::new();
                        extra.insert(
                            "stashPreserved".to_string(),
                            serde_json::Value::Bool(preserved),
                        );
                        extra.insert(
                            "preservationUncertain".to_string(),
                            serde_json::Value::Bool(uncertain),
                        );
                        err.details =
                            Some(merge_sanitized_error_details(err.details.take(), extra));
                        Err(err)
                    }
                }
            },
            move |(dropped_oid, undo_outcome), snapshot, rescan_err| async move {
                let known_outcome = serde_json::json!({
                    "targetStashOid": dropped_oid,
                    "stashDropped": true,
                    "stashPreserved": false,
                    "dropStatus": StashDropStatus::Dropped,
                    "dropError": serde_json::Value::Null,
                });
                if let Some(err) = rescan_err {
                    // R2-13：删除 Stash 已生效但写后重扫失败，必须先使旧撤销栈失效以防陈旧栈顶误撤销
                    crate::undo_stack::capture::commit_captured_undo_outcome(
                        handle_ref,
                        Err("删除 Stash 已生效但写后重扫失败，已跳过撤销记录并清理过期撤销栈顶"
                            .to_string()),
                    );
                    ensure_wave3a_session_before_delivery(
                        handle_ref,
                        session_token,
                        &op_id_for_post,
                        "stash_drop",
                        "删除 Stash（Drop）",
                        WriteCompletionStatus::Succeeded,
                        known_outcome.clone(),
                        Some(&err),
                        None,
                    )?;
                    return Err(enrich_post_write_rescan_failure_with_status(
                        err,
                        &op_id_for_post,
                        &snapshot,
                        "stash_drop",
                        WriteCompletionStatus::Succeeded,
                        known_outcome,
                        None,
                    ));
                }
                if let Err(session_err) = ensure_wave3a_session_before_delivery(
                    handle_ref,
                    session_token,
                    &op_id_for_post,
                    "stash_drop",
                    "删除 Stash（Drop）",
                    WriteCompletionStatus::Succeeded,
                    known_outcome,
                    None,
                    None,
                ) {
                    crate::undo_stack::capture::commit_captured_undo_outcome(
                        handle_ref,
                        Err("删除 Stash 已生效但仓库会话已关闭，已清理过期撤销栈顶".to_string()),
                    );
                    return Err(session_err);
                }
                crate::undo_stack::capture::commit_captured_undo_outcome(
                    handle_ref,
                    undo_outcome,
                );
                let resp = StashMutationResponse {
                    operation_id: op_id_for_post,
                    snapshot: snapshot.clone(),
                    target_stash_oid: dropped_oid,
                    has_conflicts: false,
                    stash_preserved: false,
                    stash_dropped: true,
                    drop_status: StashDropStatus::Dropped,
                    preservation_uncertain: false,
                    drop_error: None,
                    diagnostic_output: None,
                };
                Ok((resp, snapshot))
            },
        )
        .await?;

    Ok(outcome.value)
}
