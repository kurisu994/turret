//! 仓库级本地撤销执行引擎：单仓串行写队列内重验 `revalidation_token` 与外部二次修改确认，并执行原子精确本地恢复
//!
//! 严格保证：
//! - 执行前实时重新核验当前仓库状态与 `revalidation_token`，令牌过期、未确认覆盖外部修改或命中硬阻断条件一律拒绝且不弹出备份；
//! - Index 恢复采用临时 `GIT_INDEX_FILE` 完整构造 + 逐项读回核验 + 原子替换，绝不先清空真实 `.git/index`（P0-03）；
//! - 所有 `update-ref` 携带预期旧 OID（CAS），并独立核验目标分支与跨工作树占用（P0-04）；
//! - Checkout 绝不使用 `--discard-changes` / `--force`，保留切前未暂存修改并支持 Unborn 切回清理（P0-01 / P1-13）；
//! - Merge 撤销保留合并前既有本地脏工作区改动（P0-02），并安全处理文件↔目录类型转换（P1-08）；
//! - 多文件工作区恢复传入会话令牌、取消令牌与逐项指纹护栏，逐项复核变化即停并返回已完成范围（P0-11）；
//! - Drop Stash 复用 `common_dir` 跨工作树共享锁并精确还原原栈序与写后列表核验（P1-06 / P1-07）；
//! - `overwroteExternalChanges` 严格按本次实际被覆写的外部变更对象真实返回（P1-14）。

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::cli_writer::{
    acquire_common_dir_stash_mutex_cancellable, check_cancelled, ensure_no_external_index_lock,
};
use crate::ipc::{AppError, ExecuteUndoRequest, ExecuteUndoResponse};
use crate::platform;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};

use super::capture::index_stdout_budget_for_handle;
use super::checkout_plan::{
    derive_expected_checkout_index_snapshot, prepare_checkout_overlapping_worktree_plan,
    tree_entry_path_set,
};
use super::filter_guard::{
    build_filter_disable_config_args, build_filter_disable_git_config_envs,
    detect_configured_filters_readonly,
};
use super::fs_safe::{
    probe_worktree_entry_fingerprint_sync, remove_worktree_paths_guarded_async,
    restore_worktree_files_guarded_async, WorktreeRestoreGuard,
};
use super::git_exec::{
    ensure_offline_promisor_safe_for_undo, find_other_worktree_using_branch_readonly,
    read_branch_local_config_section_readonly, read_commit_tree_entries_readonly,
    read_exact_ref_state_readonly, read_head_state_readonly, run_local_undo_rollback_git,
    run_local_undo_write_git, run_local_undo_write_git_with_filters_and_env,
    verify_commit_object_exists_readonly, zero_oid_for_len, UndoProbeContext,
};
use super::index_io::{
    read_index_snapshot_readonly_bounded, LockedAtomicIndexPublisher, PreparedAtomicIndex,
};
use super::probe::evaluate_undo_record_readonly;
use super::stash_restore::restore_stash_non_destructively;
use super::types::{
    CapturedBranchConfigEntry, CapturedFileUndoItem, CapturedHeadState, CapturedIndexSnapshot,
    CapturedWorktreeEntryFingerprint, CapturedWorktreeEntryState, ExactRefState,
    MergePathRestorePlan, MergeResolutionContext, UndoEvaluationResult, UndoPayload, UndoRecord,
};
use super::worktree_plan::{
    collect_case_alias_targets_for_removed_paths, StagedWorktreeFiles,
};

/// 仅测试用：在 `restore_head_state_cas` 内部两条 Git 写命令之间触发（用于复现首条写入成功后次条失败/取消时的强制回滚，R3-02）
#[cfg(test)]
type HeadRestoreBetweenStepsHook = Box<dyn FnOnce() -> Result<(), AppError> + Send + 'static>;

#[cfg(test)]
static HEAD_RESTORE_BETWEEN_STEPS_HOOK: std::sync::Mutex<Option<HeadRestoreBetweenStepsHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_head_restore_between_steps_hook_for_test(
    hook: Option<HeadRestoreBetweenStepsHook>,
) {
    let mut g = HEAD_RESTORE_BETWEEN_STEPS_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

/// 记录 `restore_head_state_cas` 内已经成功落盘的引用修改步骤，用于任何中途失败或取消时的精准补偿回滚（R3-02）
#[derive(Debug, Clone, Copy, Default)]
struct AppliedHeadMutations {
    target_ref_mutated: bool,
    head_symref_or_detached_mutated: bool,
}

impl AppliedHeadMutations {
    fn any_mutated(self) -> bool {
        self.target_ref_mutated || self.head_symref_or_detached_mutated
    }
}

/// 为提前返回错误补齐操作 ID 与当前已知仓库版本号（P2-02）
fn enrich_early_undo_error(
    mut err: AppError,
    operation_id: &str,
    cur_state: u64,
    cur_index: u64,
) -> AppError {
    if err.operation_id.is_none() {
        err.operation_id = Some(operation_id.to_string());
    }
    if err.latest_state_version.is_none() {
        err.latest_state_version = Some(cur_state);
    }
    if err.latest_index_version.is_none() {
        err.latest_index_version = Some(cur_index);
    }
    err
}

/// 在单仓串行写队列内重新核验并执行本地撤销恢复
pub(crate) async fn execute_repo_undo(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: ExecuteUndoRequest,
    cancel: Option<&CancellationToken>,
) -> Result<ExecuteUndoResponse, AppError> {
    let (cur_state, cur_index) = handle.current_versions();
    if request.repo_id != handle.repo_id() {
        return Err(enrich_early_undo_error(
            AppError::invalid_input(format!(
                "请求的 repoId '{}' 与目标仓库 '{}' 不匹配",
                request.repo_id,
                handle.repo_id()
            )),
            &request.operation_id,
            cur_state,
            cur_index,
        ));
    }
    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        return Err(AppError::stale_state(
            format!("仓库会话 '{}' 已关闭，已拒绝执行撤销操作", request.repo_id),
            Some(request.operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let physical_identity = handle.physical_identity();
    // 写前快检跨仓、换仓或空栈，同时补齐操作 ID 与版本号（P1-01 / P2-02）
    if let Err(err) = handle.undo_stack().peek_top_checked(
        handle.repo_id(),
        handle.git_dir(),
        physical_identity,
        Some(&request.entry_id),
    ) {
        return Err(enrich_early_undo_error(
            err,
            &request.operation_id,
            cur_state,
            cur_index,
        ));
    }

    let operation_id = request.operation_id.clone();
    let entry_id_for_post = request.entry_id.clone();
    // R3-11：写队列进入前先只读探测全部已配置外部过滤器，经 `GIT_CONFIG_COUNT` 注入给写前盘面同步与写后公共重扫，
    // 彻底杜绝本地撤销全链路中的任何 `git status` 调用触发外部 `clean` / `smudge` / `process` 过滤器！
    let pre_filter_pctx = UndoProbeContext {
        worktree_root: handle.worktree_root().to_path_buf(),
        git_dir: handle.git_dir().to_path_buf(),
        common_dir: handle.common_dir().to_path_buf(),
        env_state: handle.env_state().clone(),
        extra_envs: handle.git_env_overrides(),
        operation_id: Some(operation_id.clone()),
    };
    let configured_filters_for_rescan =
        detect_configured_filters_readonly(&pre_filter_pctx, cancel).await?;
    let filter_disable_envs = build_filter_disable_git_config_envs(
        &configured_filters_for_rescan,
        &pre_filter_pctx.extra_envs,
    );
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(
            Some(request.expected_state_version),
            request.expected_index_version,
        )
        .with_extra_git_env_overrides(filter_disable_envs);
    let handle_ref = handle;
    let session_for_write = Arc::clone(session_token);
    let session_for_post = Arc::clone(session_token);

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "撤销操作已取消")?;
                if session_for_write.is_closed()
                    || !handle_ref.is_session_token_current(&session_for_write)
                {
                    return Err(AppError::stale_state(
                        "仓库会话已关闭，已中止撤销操作",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                handle_ref
                    .verify_live_worktree_identity_async(Some(ctx.operation_id.clone()))
                    .await?;

                let record = handle_ref
                    .undo_stack()
                    .peek_top_checked(
                        handle_ref.repo_id(),
                        handle_ref.git_dir(),
                        physical_identity,
                        Some(&request.entry_id),
                    )
                    .map_err(|err| {
                        enrich_early_undo_error(
                            err,
                            &ctx.operation_id,
                            ctx.base_state_version,
                            ctx.base_index_version,
                        )
                    })?;

                // P1-07：若为 Drop Stash 撤销，在最终重验前获取 `common_dir` 跨工作树共享 Stash 写锁，持有至写后核验结束
                let _stash_common_dir_guard =
                    if matches!(record.payload, UndoPayload::DropStash { .. }) {
                        Some(
                            acquire_common_dir_stash_mutex_cancellable(
                                &ctx.common_dir,
                                &ctx.operation_id,
                                "撤销删除 Stash",
                                &session_for_write,
                                ctx.cancel.as_ref(),
                            )
                            .await?,
                        )
                    } else {
                        None
                    };

                let pctx = UndoProbeContext {
                    worktree_root: ctx.worktree_root.clone(),
                    git_dir: ctx.git_dir.clone(),
                    common_dir: ctx.common_dir.clone(),
                    env_state: ctx.env_state.clone(),
                    extra_envs: ctx.git_env_overrides.clone(),
                    operation_id: Some(ctx.operation_id.clone()),
                };
                let max_idx_stdout = index_stdout_budget_for_handle(handle_ref);

                // 写锁内重新实时观测仓库状态并严格核验 revalidation_token、硬阻断与外部二改确认
                let live_eval = evaluate_undo_record_readonly(
                    &pctx,
                    &record,
                    max_idx_stdout,
                    ctx.cancel.as_ref(),
                )
                .await?;
                if live_eval.revalidation_token != request.revalidation_token {
                    return Err(AppError::stale_state(
                        "预览之后仓库状态发生了新的外部变更，原重验令牌已失效，请重新预览确认后再执行撤销",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "undo_revalidation_token_mismatch",
                        "entryId": record.entry_id,
                        "requiresRePreview": true,
                        "hasExternalChanges": !live_eval.external_changes.is_empty(),
                    })));
                }
                if let Some(ref reason) = live_eval.blocking_reason {
                    return Err(AppError::repo_conflict(
                        reason.clone(),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "undo_blocked_by_safety_guard",
                        "entryId": record.entry_id,
                    })));
                }
                let has_external_changes = !live_eval.external_changes.is_empty();
                if has_external_changes && !request.allow_overwrite_external_changes {
                    return Err(AppError::repo_conflict(
                        "检测到上次操作后存在外部二次修改，需要您先查看撤销预览并明确确认覆盖后才能继续执行",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "undo_external_changes_require_confirmation",
                        "entryId": record.entry_id,
                        "requiresOverwriteConfirmation": true,
                        "externalChangeCount": live_eval.external_changes.len(),
                    })));
                }

                // 执行按操作类型区分的精确本地离线恢复，并依据真实覆写事实返回 overwrote_external_changes（P1-14 / R3-16）
                let (actual_overwrote, stash_after_logs) = apply_undo_payload_in_write_lock(
                    handle_ref,
                    &session_for_write,
                    &ctx,
                    &pctx,
                    &record,
                    &live_eval,
                    request.allow_overwrite_external_changes,
                    max_idx_stdout,
                )
                .await?;

                Ok((
                    record.action_kind,
                    record.summary.clone(),
                    actual_overwrote,
                    stash_after_logs,
                ))
            },
            move |(action_kind, summary, overwrote_external_changes, stash_after_logs),
                  snapshot,
                  rescan_err| async move {
                // R2-13：进入 post_publish 代表本地撤销恢复已成功落盘；无论后续重扫是否失败或会话是否关闭，
                // 必须立即消费已执行的栈顶记录，绝不能保留已执行记录在栈顶导致重复误撤销！
                if let Some(err) = rescan_err {
                    let _ = handle_ref.undo_stack().pop_top_if_matches(
                        handle_ref.repo_id(),
                        handle_ref.git_dir(),
                        physical_identity,
                        &entry_id_for_post,
                    );
                    handle_ref.undo_stack().record_skipped_reason(
                        handle_ref.git_dir(),
                        physical_identity,
                        "撤销操作已应用但写后重扫失败，已消费并清理旧撤销栈以避免重复执行"
                            .to_string(),
                    );
                    return Err(err);
                }
                if session_for_post.is_closed()
                    || !handle_ref.is_session_token_current(&session_for_post)
                {
                    let _ = handle_ref.undo_stack().pop_top_if_matches(
                        handle_ref.repo_id(),
                        handle_ref.git_dir(),
                        physical_identity,
                        &entry_id_for_post,
                    );
                    return Err(AppError::stale_state(
                        "撤销已完成但仓库会话已关闭，已拒绝交付过期快照",
                        Some(operation_id.clone()),
                        Some(snapshot.state_version),
                        Some(snapshot.index_version),
                    ));
                }
                // 恢复与写后重扫全部成功后弹出栈顶记录，并在连续 DropStash 场景下同步相邻基线（R3-16）
                let (popped_record, remaining_undo_count, next_undo_entry) = handle_ref
                    .undo_stack()
                    .pop_top_if_matches(
                        handle_ref.repo_id(),
                        handle_ref.git_dir(),
                        physical_identity,
                        &entry_id_for_post,
                    )?;
                if let Some(after_logs) = stash_after_logs.as_deref() {
                    handle_ref
                        .undo_stack()
                        .reconcile_next_drop_stash_logs_after_pop(
                            handle_ref.git_dir(),
                            physical_identity,
                            &popped_record,
                            after_logs,
                        );
                }
                let resp = ExecuteUndoResponse {
                    operation_id,
                    undone_entry_id: entry_id_for_post,
                    action_kind,
                    summary,
                    overwrote_external_changes,
                    snapshot: snapshot.clone(),
                    remaining_undo_count,
                    next_undo_entry,
                };
                Ok((resp, snapshot))
            },
        )
        .await?;

    Ok(outcome.value)
}

#[allow(clippy::too_many_arguments)]
async fn apply_undo_payload_in_write_lock(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    record: &UndoRecord,
    live_eval: &UndoEvaluationResult,
    allow_overwrite: bool,
    max_idx_stdout: usize,
) -> Result<(bool, Option<Vec<u8>>), AppError> {
    let runner =
        ProcessRunner::new(ctx.env_state.clone()).with_extra_envs(ctx.git_env_overrides.clone());
    let extra_envs = &ctx.git_env_overrides;
    // R2-15：统一探测仓库全部已配置的外部过滤器，确保本地撤销期间绝不触发任何 smudge / filter.process 外部程序或隐式远端访问
    let configured_filters = detect_configured_filters_readonly(pctx, ctx.cancel.as_ref()).await?;
    let filter_disable_args = build_filter_disable_config_args(&configured_filters);

    match &record.payload {
        UndoPayload::CommitOrAmend {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            merge_resolution,
            ..
        } => {
            ensure_offline_promisor_safe_for_undo(pctx, ctx.cancel.as_ref()).await?;
            // R2-03 & R2-04 & R3-02：统一构建临时索引 -> 独占 index.lock 锁内重验真实 Index -> 移动 HEAD -> 单步原子提交（任意步骤失败走独立未取消验证回滚）
            apply_head_and_index_with_verified_rollback(
                handle,
                session_token,
                &runner,
                ctx,
                pctx,
                pre_head,
                pre_index,
                live_eval,
                extra_envs,
                max_idx_stdout,
            )
            .await?;

            // P1-04：若为合并冲突解决提交，同步恢复 `.git/MERGE_*` 上下文，保证后续提交仍为多亲合并提交
            if let Some(merge_ctx) = merge_resolution {
                restore_merge_resolution_context_files(&ctx.git_dir, merge_ctx).await?;
            }

            let overwrote = head_or_target_ref_overwrote_external(
                pre_head,
                post_head,
                &live_eval.live_head,
                live_eval.live_target_ref_state.as_ref(),
            ) || index_overwrote_external(
                &live_eval.live_index_sha256,
                post_index_sha256,
                &pre_index.sha256_hex,
            );
            Ok((overwrote, None))
        }
        UndoPayload::ResetSoftOrMixed {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
        } => {
            ensure_offline_promisor_safe_for_undo(pctx, ctx.cancel.as_ref()).await?;
            apply_head_and_index_with_verified_rollback(
                handle,
                session_token,
                &runner,
                ctx,
                pctx,
                pre_head,
                pre_index,
                live_eval,
                extra_envs,
                max_idx_stdout,
            )
            .await?;

            let overwrote = head_or_target_ref_overwrote_external(
                pre_head,
                post_head,
                &live_eval.live_head,
                live_eval.live_target_ref_state.as_ref(),
            ) || index_overwrote_external(
                &live_eval.live_index_sha256,
                post_index_sha256,
                &pre_index.sha256_hex,
            );
            Ok((overwrote, None))
        }
        UndoPayload::Merge {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            affected_paths,
            ..
        } => {
            ensure_offline_promisor_safe_for_undo(pctx, ctx.cancel.as_ref()).await?;

            // P0-02 / R2-05 / R2-06 / R2-15：先在隔离暂存目录把所有从旧树恢复的文件离线准备好（此时真实 HEAD、Index 与工作区均纹丝不动）
            let mut remove_added: Vec<Vec<u8>> = Vec::new();
            let mut restore_from_tree: Vec<Vec<u8>> = Vec::new();
            let mut restore_captured: Vec<CapturedFileUndoItem> = Vec::new();

            for item in affected_paths {
                match &item.plan {
                    MergePathRestorePlan::PreservePreExistingWorktree { .. } => {}
                    MergePathRestorePlan::RemoveAddedPath { .. } => {
                        remove_added.push(item.raw_path_bytes.clone());
                    }
                    MergePathRestorePlan::RestoreFromPreTree { .. } => {
                        restore_from_tree.push(item.raw_path_bytes.clone());
                    }
                    MergePathRestorePlan::RestoreCapturedState {
                        pre_state,
                        post_fingerprint,
                    } => {
                        restore_captured.push(CapturedFileUndoItem {
                            repo_path: crate::git::reader::encode_repo_path_bytes(
                                &item.raw_path_bytes,
                            ),
                            raw_path_bytes: item.raw_path_bytes.clone(),
                            display_path: item.display_path.clone(),
                            is_tracked: true,
                            pre_state: pre_state.clone(),
                            post_fingerprint: post_fingerprint.clone(),
                            trashed_path: None,
                        });
                    }
                }
            }

            let staged_tree = if let (Some(pre_oid), false) =
                (pre_head.oid(), restore_from_tree.is_empty())
            {
                Some(
                    StagedWorktreeFiles::stage_from_commit_tree(
                        &runner,
                        ctx,
                        pre_oid,
                        &restore_from_tree,
                        &filter_disable_args,
                        extra_envs,
                    )
                    .await?,
                )
            } else {
                None
            };

            // R2-03 & R2-04 & R3-02：统一原子发布 HEAD 与 Index（带锁内重验与独立未取消验证回滚）
            apply_head_and_index_with_verified_rollback(
                handle,
                session_token,
                &runner,
                ctx,
                pctx,
                pre_head,
                pre_index,
                live_eval,
                extra_envs,
                max_idx_stdout,
            )
            .await?;

            let mut mutated_paths: HashSet<Vec<u8>> = HashSet::new();
            let mut updated_fps = live_eval.live_worktree_fingerprints.clone();

            if !remove_added.is_empty() {
                let guard = WorktreeRestoreGuard::new(
                    handle,
                    session_token,
                    ctx.operation_id.clone(),
                    ctx.cancel.clone(),
                    updated_fps.clone(),
                );
                let removed =
                    remove_worktree_paths_guarded_async(guard, remove_added.clone(), true).await?;
                for p in &removed {
                    mutated_paths.insert(p.clone());
                }
                // R2-05：若移除合并新增子路径后清空了原先作为目录占位的父路径（例如 node/inner 移除后 node 变为 Missing），
                // 严格核验磁盘确实变为 Missing 并更新该路径预期指纹为 Missing，绝不缺失预期指纹或误删残留非空目录！
                refresh_cleared_dir_expectations_after_removal(
                    &ctx.worktree_root,
                    &mut updated_fps,
                    &restore_from_tree,
                    &restore_captured,
                    &ctx.operation_id,
                )
                .await?;
                // R3-19：大小写不敏感卷上仅大小写重命名（如 Foo.txt -> foo.txt）删除 foo.txt 后，
                // 实测验证别名路径 Foo.txt 现已为 Missing 并刷新其预期指纹，防止误报 StaleState 留半成品现场！
                refresh_case_alias_expectations_after_removal(
                    &ctx.worktree_root,
                    &mut updated_fps,
                    &removed,
                    &restore_from_tree,
                    &restore_captured,
                    &ctx.operation_id,
                )
                .await?;
            }

            if let Some(staged) = staged_tree {
                let guard = WorktreeRestoreGuard::new(
                    handle,
                    session_token,
                    ctx.operation_id.clone(),
                    ctx.cancel.clone(),
                    updated_fps,
                );
                let published = staged
                    .publish_all_once_guarded(guard, restore_captured)
                    .await?;
                for p in published {
                    mutated_paths.insert(p);
                }
            } else if !restore_captured.is_empty() {
                let guard = WorktreeRestoreGuard::new(
                    handle,
                    session_token,
                    ctx.operation_id.clone(),
                    ctx.cancel.clone(),
                    updated_fps,
                );
                let published = restore_worktree_files_guarded_async(guard, restore_captured).await?;
                for p in published {
                    mutated_paths.insert(p);
                }
            }

            let ext_wt_overwrote = live_eval
                .external_worktree_targets_changed
                .iter()
                .any(|p| mutated_paths.contains(p));
            let overwrote = head_or_target_ref_overwrote_external(
                pre_head,
                post_head,
                &live_eval.live_head,
                live_eval.live_target_ref_state.as_ref(),
            ) || index_overwrote_external(
                &live_eval.live_index_sha256,
                post_index_sha256,
                &pre_index.sha256_hex,
            ) || ext_wt_overwrote;
            Ok((overwrote, None))
        }
        UndoPayload::ResetHard {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            restore_from_pre_index_paths,
            remove_only_in_post_index_paths,
            dirty_worktree_files,
            ..
        } => {
            ensure_offline_promisor_safe_for_undo(pctx, ctx.cancel.as_ref()).await?;

            // R2-06：对 restore_from_pre_index_paths 过滤掉已在 dirty_worktree_files 中的路径（绝不先检出再二次覆写！）
            let dirty_path_set: BTreeSet<&[u8]> = dirty_worktree_files
                .iter()
                .map(|d| d.raw_path_bytes.as_slice())
                .collect();
            let index_only_restore_paths: Vec<Vec<u8>> = restore_from_pre_index_paths
                .iter()
                .filter(|p| !dirty_path_set.contains(p.as_slice()))
                .cloned()
                .collect();

            // R3-20：在发布真实 HEAD 与真实 Index 之前，先构建并验证隔离临时索引，
            // 并直接基于该不可变临时索引在隔离目录准备好全部待检出工作区文件！
            // 若准备阶段发生磁盘空间不足、取消或对象读取失败，真实 HEAD、Index、工作区与撤销栈顶均纹丝不动！
            let needs_replace_index = live_eval.live_index_sha256 != pre_index.sha256_hex;
            let prepared_index = if needs_replace_index || !index_only_restore_paths.is_empty() {
                Some(
                    PreparedAtomicIndex::build_and_verify(
                        &runner,
                        ctx,
                        pctx,
                        pre_index,
                        extra_envs,
                        max_idx_stdout,
                    )
                    .await?,
                )
            } else {
                None
            };

            let staged_from_index = if !index_only_restore_paths.is_empty() {
                let prepared_ref = prepared_index
                    .as_ref()
                    .ok_or_else(|| AppError::internal_error("缺少已验证隔离临时索引"))?;
                Some(
                    StagedWorktreeFiles::stage_from_index_file(
                        &runner,
                        ctx,
                        prepared_ref.tmp_index_path(),
                        &index_only_restore_paths,
                        &filter_disable_args,
                        extra_envs,
                    )
                    .await?,
                )
            } else {
                None
            };

            // R2-03 & R2-04 & R3-02 & R3-20：所有工作区恢复内容已在隔离区准备就绪，此时再原子发布真实 HEAD 与真实 Index
            let prepared_for_publish = if needs_replace_index {
                prepared_index
            } else {
                drop(prepared_index);
                None
            };
            apply_head_and_prepared_index_with_verified_rollback(
                handle,
                session_token,
                &runner,
                ctx,
                pctx,
                pre_head,
                prepared_for_publish,
                live_eval,
                extra_envs,
                max_idx_stdout,
            )
            .await?;

            let mut mutated_paths: HashSet<Vec<u8>> = HashSet::new();
            let mut updated_fps = live_eval.live_worktree_fingerprints.clone();

            // 先移除仅存在于 post_index 的受控路径（并清理变空父目录，解除合法的目录→文件类型转换）
            let remove_paths_filtered: Vec<Vec<u8>> = remove_only_in_post_index_paths
                .iter()
                .filter(|p| !dirty_path_set.contains(p.as_slice()))
                .cloned()
                .collect();
            if !remove_paths_filtered.is_empty() {
                let guard = WorktreeRestoreGuard::new(
                    handle,
                    session_token,
                    ctx.operation_id.clone(),
                    ctx.cancel.clone(),
                    updated_fps.clone(),
                );
                let removed =
                    remove_worktree_paths_guarded_async(guard, remove_paths_filtered, true).await?;
                for p in &removed {
                    mutated_paths.insert(p.clone());
                }
                refresh_cleared_dir_expectations_after_removal(
                    &ctx.worktree_root,
                    &mut updated_fps,
                    &index_only_restore_paths,
                    dirty_worktree_files,
                    &ctx.operation_id,
                )
                .await?;
                refresh_case_alias_expectations_after_removal(
                    &ctx.worktree_root,
                    &mut updated_fps,
                    &removed,
                    &index_only_restore_paths,
                    dirty_worktree_files,
                    &ctx.operation_id,
                )
                .await?;
            }

            // R2-06：将隔离暂存文件与 dirty_worktree_files 合并为单次逐项指纹核验发布，每个目标路径只发布一次！
            if let Some(staged) = staged_from_index {
                let guard = WorktreeRestoreGuard::new(
                    handle,
                    session_token,
                    ctx.operation_id.clone(),
                    ctx.cancel.clone(),
                    updated_fps,
                );
                let published = staged
                    .publish_all_once_guarded(guard, dirty_worktree_files.clone())
                    .await?;
                for p in published {
                    mutated_paths.insert(p);
                }
            } else if !dirty_worktree_files.is_empty() {
                let guard = WorktreeRestoreGuard::new(
                    handle,
                    session_token,
                    ctx.operation_id.clone(),
                    ctx.cancel.clone(),
                    updated_fps,
                );
                let published =
                    restore_worktree_files_guarded_async(guard, dirty_worktree_files.clone())
                        .await?;
                for p in published {
                    mutated_paths.insert(p);
                }
            }

            let ext_wt_overwrote = live_eval
                .external_worktree_targets_changed
                .iter()
                .any(|p| mutated_paths.contains(p));
            let overwrote = head_or_target_ref_overwrote_external(
                pre_head,
                post_head,
                &live_eval.live_head,
                live_eval.live_target_ref_state.as_ref(),
            ) || index_overwrote_external(
                &live_eval.live_index_sha256,
                post_index_sha256,
                &pre_index.sha256_hex,
            ) || ext_wt_overwrote;
            Ok((overwrote, None))
        }
        UndoPayload::CheckoutBranch {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            affected_paths,
            ..
        } => {
            ensure_offline_promisor_safe_for_undo(pctx, ctx.cancel.as_ref()).await?;
            let mut overwrote = false;

            match pre_head {
                CapturedHeadState::Unborn { branch_ref } => {
                    // R2-16：清理任何工作区文件前再次实时核验原未出生分支仍不存在且未被其他工作树占用！
                    let live_unborn_ref =
                        read_exact_ref_state_readonly(pctx, branch_ref, ctx.cancel.as_ref())
                            .await?;
                    let other_wt = find_other_worktree_using_branch_readonly(
                        pctx,
                        branch_ref,
                        ctx.cancel.as_ref(),
                    )
                    .await?;
                    if live_unborn_ref != ExactRefState::Missing || other_wt.is_some() {
                        return Err(AppError::repo_conflict(
                            format!(
                                "原未出生分支「{branch_ref}」已被外部创建或被其他工作树占用，已拒绝清理文件并中止切回"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }

                    // P1-13 & R2-03 & R2-04 & R3-02：统一构建临时索引 -> 锁内重验 -> 恢复符号 HEAD -> 单步原子提交 Index（失败带独立未取消验证回滚）
                    let mut mutated_paths: HashSet<Vec<u8>> = HashSet::new();
                    let to_remove: Vec<Vec<u8>> = affected_paths
                        .iter()
                        .filter(|p| p.created_from_unborn)
                        .map(|p| p.raw_path_bytes.clone())
                        .collect();

                    apply_head_and_index_with_verified_rollback(
                        handle,
                        session_token,
                        &runner,
                        ctx,
                        pctx,
                        pre_head,
                        pre_index,
                        live_eval,
                        extra_envs,
                        max_idx_stdout,
                    )
                    .await?;

                    if !to_remove.is_empty() {
                        let guard = WorktreeRestoreGuard::new(
                            handle,
                            session_token,
                            ctx.operation_id.clone(),
                            ctx.cancel.clone(),
                            live_eval.live_worktree_fingerprints.clone(),
                        );
                        let removed =
                            remove_worktree_paths_guarded_async(guard, to_remove, true).await?;
                        for p in removed {
                            mutated_paths.insert(p);
                        }
                    }

                    let ext_wt_overwrote = live_eval
                        .external_worktree_targets_changed
                        .iter()
                        .any(|p| mutated_paths.contains(p));
                    overwrote = (live_eval.live_head != *post_head
                        && live_eval.live_head != *pre_head)
                        || index_overwrote_external(
                            &live_eval.live_index_sha256,
                            post_index_sha256,
                            &pre_index.sha256_hex,
                        )
                        || ext_wt_overwrote;
                }
                CapturedHeadState::Branch {
                    branch_ref,
                    short_name,
                    oid,
                } => {
                    // P0-04：若原分支引用缺失或外部移动且用户已确认，以 CAS 恢复原分支引用
                    match live_eval.live_target_ref_state.as_ref() {
                        Some(ExactRefState::Missing) => {
                            let zero_oid = zero_oid_for_len(oid.len());
                            let upd = [
                                OsString::from("update-ref"),
                                OsString::from("--no-deref"),
                                OsString::from(branch_ref),
                                OsString::from(oid),
                                OsString::from(zero_oid),
                            ];
                            run_local_undo_write_git(
                                &runner,
                                ctx,
                                &upd,
                                extra_envs,
                                "重建原分支引用",
                            )
                            .await?;
                            overwrote = true;
                        }
                        Some(ExactRefState::Direct(live_oid)) if live_oid != oid => {
                            let upd = [
                                OsString::from("update-ref"),
                                OsString::from("--no-deref"),
                                OsString::from(branch_ref),
                                OsString::from(oid),
                                OsString::from(live_oid),
                            ];
                            run_local_undo_write_git(
                                &runner,
                                ctx,
                                &upd,
                                extra_envs,
                                "按 CAS 恢复原分支引用",
                            )
                            .await?;
                            overwrote = true;
                        }
                        _ => {}
                    }

                    let switch_args = [
                        OsString::from("switch"),
                        OsString::from("--no-overwrite-ignore"),
                        OsString::from("--"),
                        OsString::from(short_name),
                    ];
                    let switch_overwrote = execute_checkout_switch_undo_common(
                        handle,
                        session_token,
                        &runner,
                        ctx,
                        pctx,
                        pre_head,
                        pre_index,
                        post_head,
                        post_index_sha256,
                        affected_paths,
                        live_eval,
                        allow_overwrite,
                        &switch_args,
                        "安全切回原分支",
                        &filter_disable_args,
                        extra_envs,
                        max_idx_stdout,
                    )
                    .await?;
                    if switch_overwrote {
                        overwrote = true;
                    }
                }
                CapturedHeadState::Detached { oid } => {
                    let co_args = [
                        OsString::from("checkout"),
                        OsString::from("--no-overwrite-ignore"),
                        OsString::from("--detach"),
                        OsString::from(format!("{oid}^{{commit}}")),
                        OsString::from("--"),
                    ];
                    let switch_overwrote = execute_checkout_switch_undo_common(
                        handle,
                        session_token,
                        &runner,
                        ctx,
                        pctx,
                        pre_head,
                        pre_index,
                        post_head,
                        post_index_sha256,
                        affected_paths,
                        live_eval,
                        allow_overwrite,
                        &co_args,
                        "安全切回原分离头提交",
                        &filter_disable_args,
                        extra_envs,
                        max_idx_stdout,
                    )
                    .await?;
                    if switch_overwrote {
                        overwrote = true;
                    }
                }
            }
            Ok((overwrote, None))
        }
        UndoPayload::DeleteBranch {
            branch_name,
            full_ref,
            deleted_oid,
            pre_config_entries,
            ..
        } => {
            if !verify_commit_object_exists_readonly(pctx, deleted_oid, ctx.cancel.as_ref()).await?
            {
                return Err(AppError::stale_state(
                    format!("被删分支「{branch_name}」对应的提交对象已不存在，无法恢复"),
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                ));
            }
            // R2-12 & R3-15：写任何分支引用之前，先完成配置可恢复性预检与 config.lock 预检（绝不先建分支后配置失败）
            validate_branch_config_entries_restorable(branch_name, pre_config_entries, &ctx.operation_id)?;
            if live_eval.live_branch_config_changed || !pre_config_entries.is_empty() {
                ensure_no_external_config_lock(&ctx.git_dir, &ctx.common_dir, &ctx.operation_id)?;
            }

            // P0-04 & R2-17：必须携带预期旧 OID；若外部重建恰好指向同一 deleted_oid 则未实际覆写外部引用
            let (expected_old_oid, ref_overwrote, need_update_ref) =
                match live_eval.live_target_ref_state.as_ref() {
                    Some(ExactRefState::Missing) | None => {
                        (zero_oid_for_len(deleted_oid.len()).to_string(), false, true)
                    }
                    Some(ExactRefState::Direct(live_oid)) if live_oid == deleted_oid => {
                        (live_oid.clone(), false, false)
                    }
                    Some(ExactRefState::Direct(live_oid)) => (live_oid.clone(), true, true),
                    Some(ExactRefState::Symbolic(target)) => {
                        return Err(AppError::repo_conflict(
                            format!(
                                "本地分支引用「{full_ref}」已被替换为指向 '{target}' 的符号引用，已拒绝覆盖"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                };
            if need_update_ref {
                let args = [
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from(full_ref),
                    OsString::from(deleted_oid),
                    OsString::from(expected_old_oid),
                ];
                run_local_undo_write_git(&runner, ctx, &args, extra_envs, "按 CAS 重建被删分支")
                    .await?;
            }

            // P1-05 & R2-12 & R2-17 & R3-15：严格检测 `--remove-section` 失败，并在写后读回核验完整配置节（兼容无值布尔项）
            let cfg_overwrote = restore_branch_local_config_section_verified(
                &runner,
                ctx,
                pctx,
                branch_name,
                pre_config_entries,
                &live_eval.live_branch_config_entries,
                live_eval.live_branch_config_changed,
                extra_envs,
            )
            .await?;
            Ok((ref_overwrote || cfg_overwrote, None))
        }
        UndoPayload::DropStash {
            stash_oid,
            stash_message,
            dropped_index,
            pre_stash_entries,
            post_stash_entries,
            is_files_backend,
            pre_logs_bytes,
            post_logs_bytes,
        } => {
            // R2-01 & R2-02 & R3-16：非破坏性单步原子恢复 Stash，绝不执行 update-ref -d refs/stash
            let after_logs = restore_stash_non_destructively(
                handle,
                session_token,
                &runner,
                ctx,
                pctx,
                stash_oid,
                stash_message,
                *dropped_index,
                pre_stash_entries,
                post_stash_entries,
                *is_files_backend,
                pre_logs_bytes.as_deref(),
                post_logs_bytes.as_deref(),
                extra_envs,
            )
            .await?;
            Ok((false, after_logs))
        }
        UndoPayload::WorktreeFiles { files, .. } => {
            let guard = WorktreeRestoreGuard::new(
                handle,
                session_token,
                ctx.operation_id.clone(),
                ctx.cancel.clone(),
                live_eval.live_worktree_fingerprints.clone(),
            );
            let mutated_paths = restore_worktree_files_guarded_async(guard, files.clone()).await?;
            let mutated_set: HashSet<Vec<u8>> = mutated_paths.into_iter().collect();
            // R2-17 & R3-12：仅当本次实际改写了既有盘面且该目标路径确实发生了外部变更时才报告 overwroteExternalChanges = true
            let actual_overwrote = live_eval
                .external_worktree_targets_changed
                .iter()
                .any(|p| mutated_set.contains(p));
            Ok((actual_overwrote, None))
        }
    }
}

/// Branch 与 Detached HEAD 两条 Checkout 撤销路径的统一安全执行器（R3-01 / R3-07 / R3-13）：
/// 1. 在切换前基于最终重验 `live_eval.live_index` + 前后提交树推导唯一允许的切后 Index 摘要（绝不信切后重读，R3-01）；
/// 2. 在切换前离线推导所有重合暂存路径切回后的确定性工作区预期指纹（R3-07），并受控归位阻塞普通 `git switch` 的合法重合脏文件（R3-13）；
/// 3. 执行 `git switch` / `git checkout --detach`（失败时无损回滚临时归位的重合脏文件）；
/// 4. 严格比对切后 Index 等于切前推导的 `expected_after_index`，发现外部并发暂存即停止发布并完整保留外部暂存（R3-01）；
/// 5. 严格按切前推导的预期指纹复核重合暂存路径磁盘状态无并发保存后，再原子恢复写前工作区状态（R3-07）。
#[allow(clippy::too_many_arguments)]
async fn execute_checkout_switch_undo_common(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    pre_head: &CapturedHeadState,
    pre_index: &CapturedIndexSnapshot,
    post_head: &CapturedHeadState,
    post_index_sha256: &str,
    affected_paths: &[super::types::CheckoutAffectedPath],
    live_eval: &UndoEvaluationResult,
    allow_overwrite: bool,
    switch_args: &[OsString],
    switch_label: &str,
    filter_disable_args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    max_idx_stdout: usize,
) -> Result<bool, AppError> {
    let mut overwrote = false;
    let mut current_fps = live_eval.live_worktree_fingerprints.clone();

    // 1. 离线读取切换前当前提交树（live_head）与目标原提交树（pre_head），
    //    并基于最终重验基线 `live_eval.live_index` 确定性推导切换后唯一允许出现的 Index（R3-01）
    let from_tree = match live_eval.live_head.oid() {
        Some(oid) => {
            read_commit_tree_entries_readonly(pctx, oid, max_idx_stdout, ctx.cancel.as_ref())
                .await?
        }
        None => Vec::new(),
    };
    let to_tree = match pre_head.oid() {
        Some(oid) => {
            read_commit_tree_entries_readonly(pctx, oid, max_idx_stdout, ctx.cancel.as_ref())
                .await?
        }
        None => Vec::new(),
    };
    let expected_after_index =
        derive_expected_checkout_index_snapshot(&from_tree, &to_tree, &live_eval.live_index);
    let live_head_tree_paths = tree_entry_path_set(&from_tree);

    // 1.5 R4-03：在任何工作区清理、归位或切换之前提前构建并验证隔离临时索引，
    //     避免准备阶段失败/取消导致已归位工作区处于中间状态
    let prepared_index = if expected_after_index.sha256_hex != pre_index.sha256_hex {
        Some(
            PreparedAtomicIndex::build_and_verify(
                runner,
                ctx,
                pctx,
                pre_index,
                extra_envs,
                max_idx_stdout,
            )
            .await?,
        )
    } else {
        None
    };

    // 2. P0-01：严禁使用 `--discard-changes` / `--force`！若用户确认覆盖受影响外部改动，仅定向归位这些路径并刷新指纹
    if allow_overwrite && !live_eval.external_worktree_targets_changed.is_empty() {
        let cleaned = clean_confirmed_checkout_affected_paths(
            handle,
            session_token,
            runner,
            ctx,
            &live_eval.live_head,
            affected_paths,
            live_eval,
            &mut current_fps,
            filter_disable_args,
            extra_envs,
        )
        .await?;
        if cleaned {
            overwrote = true;
        }
    }

    // 3. R3-07 / R3-13 / R4-01 / R4-02 / R4-03：离线推导重合暂存路径切回预期指纹，校验工作区内容归属，
    //    受控归位切前“暂存后继续编辑”的重合脏文件（中途取消/失败即在内部用独立未取消上下文补偿）
    let overlap_plan = prepare_checkout_overlapping_worktree_plan(
        handle,
        session_token,
        runner,
        ctx,
        pre_head,
        &live_eval.live_head,
        &live_head_tree_paths,
        affected_paths,
        live_eval,
        allow_overwrite,
        &mut current_fps,
        filter_disable_args,
        extra_envs,
    )
    .await?;

    // 测试钩子：位于最终重验完成之后、`git switch` / `git checkout --detach` 之前（用于复现 R3-01 外部并发暂存）
    #[cfg(test)]
    if let Err(err) = super::checkout_plan::fire_checkout_before_switch_hook_for_test() {
        let err = overlap_plan
            .rollback_parked_worktree_verified(
                handle,
                session_token,
                ctx,
                pctx,
                err,
                &live_eval.live_head,
                pre_head,
            )
            .await;
        return Err(err);
    }

    // 4. 执行安全切回；若切回失败或取消，在独立未取消上下文中按确定性归位指纹安全补偿已归位路径（R3-13 / R4-02 / R4-03）
    if let Err(err) = run_local_undo_write_git_with_filters_and_env(
        runner,
        ctx,
        switch_args,
        filter_disable_args,
        extra_envs,
        &[],
        switch_label,
    )
    .await
    {
        let err = overlap_plan
            .rollback_parked_worktree_verified(
                handle,
                session_token,
                ctx,
                pctx,
                err,
                &live_eval.live_head,
                pre_head,
            )
            .await;
        return Err(err);
    }

    if live_eval.live_head != *post_head && live_eval.live_head != *pre_head {
        overwrote = true;
    }

    // 5. R3-01 & R4-03：绝不把切换后重新读取的 Index 直接当作可信基线！
    //    始终以切前由最终重验基线推导的 `expected_after_index.sha256_hex` 作为锁内比对基线，
    //    一旦 Index 校验/发布失败或取消，在返回前先用独立未取消上下文按切回预期指纹将已归位路径安全补偿回原 v3！
    let index_step_res: Result<(), AppError> = if let Some(prepared) = prepared_index {
        match prepared
            .publish_atomic_verified(
                handle,
                session_token,
                ctx,
                pctx,
                &expected_after_index.sha256_hex,
                max_idx_stdout,
            )
            .await
        {
            Ok(()) => {
                if index_overwrote_external(
                    &live_eval.live_index_sha256,
                    post_index_sha256,
                    &pre_index.sha256_hex,
                ) {
                    overwrote = true;
                }
                Ok(())
            }
            Err(err) => Err(err),
        }
    } else {
        // 即使预期切后 Index 已与 `pre_index` 相同（无需重写 Index），依然核验切后真实 Index 未出现并发新增暂存；
        // 若检测到偏离，绝不覆盖当前 Index，直接返回 StaleState 要求重新预览！
        match read_index_snapshot_readonly_bounded(
            pctx,
            None,
            max_idx_stdout,
            ctx.cancel.as_ref(),
        )
        .await
        {
            Ok(live_after_index)
                if live_after_index.sha256_hex != expected_after_index.sha256_hex =>
            {
                Err(AppError::stale_state(
                    "切回分支后检测到暂存区存在最终重验后新增的外部暂存内容，已保留当前暂存区未覆盖，请重新预览",
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_index_drifted_before_publish",
                    "requiresRePreview": true,
                })))
            }
            Ok(_) => Ok(()),
            Err(err) => Err(err),
        }
    };

    if let Err(err) = index_step_res {
        let err = overlap_plan
            .compensate_parked_after_switch_failure(handle, session_token, ctx, err, pre_head)
            .await;
        return Err(err);
    }

    // 6. R3-07 & R3-13：严格按切前推导的 `pre_head` 树预期指纹核验重合路径无外部新保存后，原子恢复切前工作区状态
    overlap_plan
        .restore_overlapping_worktree_verified(handle, session_token, ctx)
        .await?;

    Ok(overwrote)
}

/// R2-17：判定 HEAD 或目标分支引用是否实际覆写了外部变更（目标本就处于所需状态时返回 false）
fn head_or_target_ref_overwrote_external(
    pre_head: &CapturedHeadState,
    post_head: &CapturedHeadState,
    live_head: &CapturedHeadState,
    live_target_ref_state: Option<&ExactRefState>,
) -> bool {
    if live_head != post_head && live_head != pre_head {
        return true;
    }
    if let Some(branch_ref) = pre_head.branch_ref() {
        let expected_post_ref = match post_head {
            CapturedHeadState::Branch {
                branch_ref: post_ref,
                oid,
                ..
            } if post_ref == branch_ref => ExactRefState::Direct(oid.clone()),
            _ => match post_head.oid() {
                Some(oid) => ExactRefState::Direct(oid.to_string()),
                None => ExactRefState::Missing,
            },
        };
        let desired_pre_ref = match pre_head {
            CapturedHeadState::Branch { oid, .. } => ExactRefState::Direct(oid.clone()),
            CapturedHeadState::Unborn { .. } => ExactRefState::Missing,
            CapturedHeadState::Detached { oid } => ExactRefState::Direct(oid.clone()),
        };
        if let Some(live_ref) = live_target_ref_state {
            if live_ref != &expected_post_ref && live_ref != &desired_pre_ref {
                return true;
            }
        }
    }
    false
}

/// R2-17：判定暂存区是否实际覆写了外部变更（当前真实 Index 已等于写前目标时不视为覆写）
fn index_overwrote_external(
    live_index_sha: &str,
    expected_post_index_sha: &str,
    desired_pre_index_sha: &str,
) -> bool {
    live_index_sha != expected_post_index_sha && live_index_sha != desired_pre_index_sha
}

/// R2-03 & R2-04 & R3-02 & R3-20：统一的多步 HEAD + Index 原子恢复原语（允许外部提前构造并复用已验证的临时 Index）：
/// 1. 构造并校验临时 Index（需要替换且未提前构造时）；
/// 2. 在移动 HEAD 前独占获取 `.git/index.lock` 并在锁内重验真实 Index 等于 `live_eval.live_index_sha256`；
/// 3. 将已校验 Index 预写刷盘至 `index.lock` 后按 CAS 移动 HEAD（记录每步已完成写入，内部任意次步失败/取消均触发补偿回滚）；
/// 4. 单步原子提交 `index.lock -> index`；无论 HEAD 内部后续步骤或提交阶段失败，均使用独立未取消上下文执行验证回滚。
#[allow(clippy::too_many_arguments)]
async fn apply_head_and_index_with_verified_rollback(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    pre_head: &CapturedHeadState,
    pre_index: &CapturedIndexSnapshot,
    live_eval: &UndoEvaluationResult,
    extra_envs: &[(OsString, OsString)],
    max_idx_stdout: usize,
) -> Result<(), AppError> {
    let needs_replace = live_eval.live_index_sha256 != pre_index.sha256_hex;
    let prepared_opt = if needs_replace {
        Some(
            PreparedAtomicIndex::build_and_verify(
                runner,
                ctx,
                pctx,
                pre_index,
                extra_envs,
                max_idx_stdout,
            )
            .await?,
        )
    } else {
        None
    };
    apply_head_and_prepared_index_with_verified_rollback(
        handle,
        session_token,
        runner,
        ctx,
        pctx,
        pre_head,
        prepared_opt,
        live_eval,
        extra_envs,
        max_idx_stdout,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn apply_head_and_prepared_index_with_verified_rollback(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    pre_head: &CapturedHeadState,
    prepared_opt: Option<PreparedAtomicIndex>,
    live_eval: &UndoEvaluationResult,
    extra_envs: &[(OsString, OsString)],
    max_idx_stdout: usize,
) -> Result<(), AppError> {
    // 在移动 HEAD 前独占获取自有 index.lock 并锁内重验真实 Index 未发生外部并发暂存（R2-03 / R3-18）
    let locked_index = LockedAtomicIndexPublisher::acquire_and_stage(
        prepared_opt,
        handle,
        session_token,
        ctx,
        pctx,
        &live_eval.live_index_sha256,
        max_idx_stdout,
    )
    .await?;

    // R3-02：带 CAS 移动 HEAD 与目标分支引用；若内部首条命令成功但次条失败/取消，绝不直接 `?` 返回，必须立即进入独立未取消回滚！
    let applied_mutations = match restore_head_state_cas(
        runner,
        ctx,
        pre_head,
        &live_eval.live_head,
        live_eval.live_target_ref_state.as_ref(),
        extra_envs,
    )
    .await
    {
        Ok(mutations) => mutations,
        Err(boxed) => {
            let (primary_err, partial_mutations) = *boxed;
            // 先释放自有 index.lock（真实 .git/index 未改动），再对已执行的引用写入执行独立未取消验证回滚
            drop(locked_index);
            if !partial_mutations.any_mutated() {
                return Err(primary_err);
            }
            return Err(handle_head_mutation_rollback_and_enrich_error(
                handle,
                runner,
                ctx,
                pctx,
                primary_err,
                &live_eval.live_head,
                pre_head,
                live_eval.live_target_ref_state.as_ref(),
                partial_mutations,
                extra_envs,
            )
            .await);
        }
    };

    // 单步原子发布 Index（或释放锁）；若失败同样走统一的独立未取消验证回滚（R2-04 / R3-02）
    if let Err(publish_err) = locked_index.commit(handle, session_token, ctx).await {
        if !applied_mutations.any_mutated() {
            return Err(publish_err);
        }
        return Err(handle_head_mutation_rollback_and_enrich_error(
            handle,
            runner,
            ctx,
            pctx,
            publish_err,
            &live_eval.live_head,
            pre_head,
            live_eval.live_target_ref_state.as_ref(),
            applied_mutations,
            extra_envs,
        )
        .await);
    }

    Ok(())
}

/// 统一执行独立未取消上下文中的 HEAD/分支引用验证回滚，并补齐结构化回滚结果与失败时旧撤销栈失效清理（R2-04 / R3-02）
#[allow(clippy::too_many_arguments)]
async fn handle_head_mutation_rollback_and_enrich_error(
    handle: &RepoHandle,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    mut primary_err: AppError,
    orig_live_head: &CapturedHeadState,
    applied_pre_head: &CapturedHeadState,
    orig_live_target_ref: Option<&ExactRefState>,
    mutations: AppliedHeadMutations,
    extra_envs: &[(OsString, OsString)],
) -> AppError {
    match rollback_head_state_verified(
        runner,
        ctx,
        pctx,
        orig_live_head,
        applied_pre_head,
        orig_live_target_ref,
        mutations,
        extra_envs,
    )
    .await
    {
        Ok(()) => {
            let mut extra = serde_json::Map::new();
            extra.insert("headRolledBack".to_string(), serde_json::Value::Bool(true));
            extra.insert(
                "partialRecovery".to_string(),
                serde_json::Value::Bool(false),
            );
            primary_err.message = format!(
                "{}（已通过独立清理上下文完整回滚 HEAD 与分支引用至撤销前状态，真实暂存区完好未动）",
                primary_err.message
            );
            primary_err.details = Some(merge_error_details_map(primary_err.details.take(), extra));
            primary_err
        }
        Err(rollback_err) => {
            // 回滚失败或校验不一致：立即使旧撤销栈失效防止误重放，并返回明确的部分完成错误！
            handle.undo_stack().record_skipped_reason(
                handle.git_dir(),
                handle.physical_identity(),
                format!(
                    "撤销期间 HEAD/分支引用已部分修改且补偿回滚失败（{}），已使旧撤销栈失效，请手动检查仓库现场",
                    rollback_err.message
                ),
            );
            let mut extra = serde_json::Map::new();
            extra.insert("headRolledBack".to_string(), serde_json::Value::Bool(false));
            extra.insert(
                "headRollbackFailed".to_string(),
                serde_json::Value::Bool(true),
            );
            extra.insert("partialRecovery".to_string(), serde_json::Value::Bool(true));
            extra.insert(
                "rollbackError".to_string(),
                serde_json::Value::String(rollback_err.message.clone()),
            );
            primary_err.message = format!(
                "{}；且回滚已移动的 HEAD/分支引用失败（{}），仓库可能处于部分恢复状态，已使旧撤销栈失效",
                primary_err.message, rollback_err.message
            );
            primary_err.details = Some(merge_error_details_map(primary_err.details.take(), extra));
            primary_err
        }
    }
}

fn merge_error_details_map(
    existing: Option<serde_json::Value>,
    extra: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    match existing {
        Some(serde_json::Value::Object(mut map)) => {
            for (k, v) in extra {
                map.insert(k, v);
            }
            serde_json::Value::Object(map)
        }
        _ => serde_json::Value::Object(extra),
    }
}

/// 在移除受控子路径后，对原本是目录占位且已变空并被安全 `rmdir` 的目标路径复核磁盘已为 `Missing`，更新预期指纹（R2-05 / R2-06）
async fn refresh_cleared_dir_expectations_after_removal(
    worktree_root: &Path,
    expected_fps: &mut std::collections::HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
    staged_paths: &[Vec<u8>],
    captured_items: &[CapturedFileUndoItem],
    operation_id: &str,
) -> Result<(), AppError> {
    let mut candidate_targets: Vec<Vec<u8>> = Vec::new();
    for p in staged_paths {
        if expected_fps
            .get(p)
            .is_some_and(CapturedWorktreeEntryFingerprint::is_directory)
        {
            candidate_targets.push(p.clone());
        }
    }
    for item in captured_items {
        if !matches!(
            item.pre_state,
            CapturedWorktreeEntryState::UntrackedDirectory { .. }
        ) && expected_fps
            .get(&item.raw_path_bytes)
            .is_some_and(CapturedWorktreeEntryFingerprint::is_directory)
        {
            candidate_targets.push(item.raw_path_bytes.clone());
        }
    }
    if candidate_targets.is_empty() {
        return Ok(());
    }
    let wt = worktree_root.to_path_buf();
    let op_id = operation_id.to_string();
    let checked = tokio::task::spawn_blocking(move || -> Result<Vec<Vec<u8>>, AppError> {
        let mut cleared = Vec::with_capacity(candidate_targets.len());
        for raw in candidate_targets {
            let disp = String::from_utf8_lossy(&raw);
            let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
            if !matches!(fp, CapturedWorktreeEntryFingerprint::Missing) {
                return Err(AppError::repo_conflict(
                    format!(
                        "清理受控子路径后目录「{disp}」仍未变空（当前：{}），为防止误删范围外文件已中止覆盖",
                        fp.display_label()
                    ),
                    Some(op_id),
                    None,
                    None,
                ));
            }
            cleared.push(raw);
        }
        Ok(cleared)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("复核已清空目录状态任务失败: {err}")))??;

    for raw in checked {
        expected_fps.insert(raw, CapturedWorktreeEntryFingerprint::Missing);
    }
    Ok(())
}

/// 在大小写不敏感卷上移除仅大小写不同的新增路径（如 `foo.txt`）后，实测核验其别名待恢复路径（如 `Foo.txt`）现已变为 `Missing` 并刷新预期指纹（R3-19）
async fn refresh_case_alias_expectations_after_removal(
    worktree_root: &Path,
    expected_fps: &mut std::collections::HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
    removed_paths: &[Vec<u8>],
    staged_paths: &[Vec<u8>],
    captured_items: &[CapturedFileUndoItem],
    operation_id: &str,
) -> Result<(), AppError> {
    if removed_paths.is_empty() {
        return Ok(());
    }
    let mut restore_targets: Vec<Vec<u8>> = staged_paths.to_vec();
    // R3-19：必须同时纳入 `pre_state == Missing` 的捕获项！
    // 例如本地先删除 `Foo.txt` 再经快进合并大小写改名为 `foo.txt`，撤销删除 `foo.txt` 后，
    // 别名 `Foo.txt` 随之变为 `Missing`，若此处跳过刷新，后续发布前校验会因旧指纹不符中途报 StaleState！
    for item in captured_items {
        restore_targets.push(item.raw_path_bytes.clone());
    }
    let aliases =
        collect_case_alias_targets_for_removed_paths(worktree_root, removed_paths, &restore_targets);
    if aliases.is_empty() {
        return Ok(());
    }
    let wt = worktree_root.to_path_buf();
    let op_id = operation_id.to_string();
    let verified = tokio::task::spawn_blocking(move || -> Result<Vec<Vec<u8>>, AppError> {
        let mut cleared = Vec::with_capacity(aliases.len());
        for raw in aliases {
            let disp = String::from_utf8_lossy(&raw);
            let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
            if !matches!(fp, CapturedWorktreeEntryFingerprint::Missing) {
                return Err(AppError::repo_conflict(
                    format!(
                        "大小写重命名清理旧路径后，待恢复别名路径「{disp}」仍未变为缺失状态（当前：{}），已中止覆盖以保护工作区内容",
                        fp.display_label()
                    ),
                    Some(op_id),
                    None,
                    None,
                ));
            }
            cleared.push(raw);
        }
        Ok(cleared)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("复核大小写重命名别名路径状态任务失败: {err}")))??;

    for raw in verified {
        expected_fps.insert(raw, CapturedWorktreeEntryFingerprint::Missing);
    }
    Ok(())
}

/// 仅对已确认覆盖且属于 Checkout 树差异范围的外部修改路径执行定向清理，绝不触碰切前原有未暂存编辑或无关新增文件（P0-01 / R2-15 / R3-13）
#[allow(clippy::too_many_arguments)]
async fn clean_confirmed_checkout_affected_paths(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    current_head: &CapturedHeadState,
    affected_paths: &[super::types::CheckoutAffectedPath],
    live_eval: &UndoEvaluationResult,
    current_fps: &mut std::collections::HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
    filter_disable_args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    let mut restore_to_current_tree: Vec<Vec<u8>> = Vec::new();
    let mut remove_blocking_new_files: Vec<Vec<u8>> = Vec::new();

    for changed_raw in &live_eval.external_worktree_targets_changed {
        let Some(item) = affected_paths
            .iter()
            .find(|p| &p.raw_path_bytes == changed_raw)
        else {
            continue;
        };
        if matches!(
            item.post_fingerprint,
            super::types::CapturedWorktreeEntryFingerprint::Missing
        ) {
            remove_blocking_new_files.push(changed_raw.clone());
        } else {
            restore_to_current_tree.push(changed_raw.clone());
        }
    }

    let mut did_clean = false;
    let mut touched_paths: Vec<Vec<u8>> = Vec::new();
    if !remove_blocking_new_files.is_empty() {
        let guard = WorktreeRestoreGuard::new(
            handle,
            session_token,
            ctx.operation_id.clone(),
            ctx.cancel.clone(),
            current_fps.clone(),
        );
        let removed =
            remove_worktree_paths_guarded_async(guard, remove_blocking_new_files, true).await?;
        if !removed.is_empty() {
            did_clean = true;
            touched_paths.extend(removed);
        }
    }
    if !restore_to_current_tree.is_empty() {
        if let Some(head_oid) = current_head.oid() {
            let staged = StagedWorktreeFiles::stage_from_commit_tree(
                runner,
                ctx,
                head_oid,
                &restore_to_current_tree,
                filter_disable_args,
                extra_envs,
            )
            .await?;
            let guard = WorktreeRestoreGuard::new(
                handle,
                session_token,
                ctx.operation_id.clone(),
                ctx.cancel.clone(),
                current_fps.clone(),
            );
            let published = staged.publish_all_once_guarded(guard, Vec::new()).await?;
            if !published.is_empty() {
                did_clean = true;
                touched_paths.extend(published);
            }
        }
    }
    if !touched_paths.is_empty() {
        let wt = ctx.worktree_root.clone();
        let refreshed = tokio::task::spawn_blocking(
            move || -> Result<Vec<(Vec<u8>, CapturedWorktreeEntryFingerprint)>, AppError> {
                let mut out = Vec::with_capacity(touched_paths.len());
                for raw in touched_paths {
                    let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                    out.push((raw, fp));
                }
                Ok(out)
            },
        )
        .await
        .map_err(|err| AppError::internal_error(format!("刷新已清理切分支路径指纹任务失败: {err}")))??;
        for (raw, fp) in refreshed {
            current_fps.insert(raw, fp);
        }
    }
    Ok(did_clean)
}

/// 严格带 CAS 预期旧 OID 恢复 HEAD 与目标分支引用（P0-04 / R3-02）：
/// - 当前 HEAD 已正确指向目标分支时省略重复的 `symbolic-ref HEAD`；
/// - 从首次引用写入开始记录 `AppliedHeadMutations`，任何后续步骤失败或取消均携带已生效记录返回，
///   由外层统一进入独立非取消验证回滚，绝不留下半成品 HEAD。
async fn restore_head_state_cas(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pre_head: &CapturedHeadState,
    live_head: &CapturedHeadState,
    live_target_ref_state: Option<&ExactRefState>,
    extra_envs: &[(OsString, OsString)],
) -> Result<AppliedHeadMutations, Box<(AppError, AppliedHeadMutations)>> {
    let mut mutations = AppliedHeadMutations::default();
    match pre_head {
        CapturedHeadState::Unborn { branch_ref } => {
            let need_symref = live_head.branch_ref() != Some(branch_ref.as_str());
            if need_symref {
                let sym_args = [
                    OsString::from("symbolic-ref"),
                    OsString::from("HEAD"),
                    OsString::from(branch_ref),
                ];
                if let Err(err) =
                    run_local_undo_write_git(runner, ctx, &sym_args, extra_envs, "恢复 HEAD 符号引用")
                        .await
                {
                    return Err(Box::new((err, mutations)));
                }
                mutations.head_symref_or_detached_mutated = true;
            }
            match live_target_ref_state {
                Some(ExactRefState::Direct(live_oid)) => {
                    #[cfg(test)]
                    if mutations.any_mutated() {
                        let hook = HEAD_RESTORE_BETWEEN_STEPS_HOOK
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        if let Some(f) = hook {
                            if let Err(err) = f() {
                                return Err(Box::new((err, mutations)));
                            }
                        }
                    }
                    let del_args = [
                        OsString::from("update-ref"),
                        OsString::from("--no-deref"),
                        OsString::from("-d"),
                        OsString::from(branch_ref),
                        OsString::from(live_oid),
                    ];
                    if let Err(err) = run_local_undo_write_git(
                        runner,
                        ctx,
                        &del_args,
                        extra_envs,
                        "按 CAS 回退首个提交分支引用",
                    )
                    .await
                    {
                        return Err(Box::new((err, mutations)));
                    }
                    mutations.target_ref_mutated = true;
                }
                Some(ExactRefState::Missing) => {}
                Some(ExactRefState::Symbolic(target)) => {
                    return Err(Box::new((
                        AppError::repo_conflict(
                            format!(
                                "目标分支引用「{branch_ref}」当前为指向 '{target}' 的符号引用，已拒绝删除"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ),
                        mutations,
                    )));
                }
                None => {
                    return Err(Box::new((
                        AppError::stale_state(
                            format!("缺少分支引用「{branch_ref}」的实时 CAS 基线，已拒绝删除"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ),
                        mutations,
                    )));
                }
            }
            Ok(mutations)
        }
        CapturedHeadState::Branch {
            branch_ref, oid, ..
        } => {
            let (expected_old_oid, need_update_ref) = match live_target_ref_state {
                Some(ExactRefState::Direct(live_oid)) if live_oid == oid => {
                    (live_oid.clone(), false)
                }
                Some(ExactRefState::Direct(live_oid)) => (live_oid.clone(), true),
                Some(ExactRefState::Missing) => (zero_oid_for_len(oid.len()).to_string(), true),
                Some(ExactRefState::Symbolic(target)) => {
                    return Err(Box::new((
                        AppError::repo_conflict(
                            format!(
                                "目标分支引用「{branch_ref}」当前为指向 '{target}' 的符号引用，已拒绝更新"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ),
                        mutations,
                    )));
                }
                None => {
                    return Err(Box::new((
                        AppError::stale_state(
                            format!("缺少分支引用「{branch_ref}」的实时 CAS 基线，已拒绝更新"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ),
                        mutations,
                    )));
                }
            };
            if need_update_ref {
                let upd_args = [
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from(branch_ref),
                    OsString::from(oid),
                    OsString::from(expected_old_oid),
                ];
                if let Err(err) = run_local_undo_write_git(
                    runner,
                    ctx,
                    &upd_args,
                    extra_envs,
                    "按 CAS 恢复分支引用 OID",
                )
                .await
                {
                    return Err(Box::new((err, mutations)));
                }
                mutations.target_ref_mutated = true;
            }
            // R3-02：当前 HEAD 已正确指向目标分支时，省略重复的 `symbolic-ref HEAD`
            let need_symref = live_head.branch_ref() != Some(branch_ref.as_str());
            if need_symref {
                #[cfg(test)]
                if mutations.any_mutated() {
                    let hook = HEAD_RESTORE_BETWEEN_STEPS_HOOK
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    if let Some(f) = hook {
                        if let Err(err) = f() {
                            return Err(Box::new((err, mutations)));
                        }
                    }
                }
                let sym_args = [
                    OsString::from("symbolic-ref"),
                    OsString::from("HEAD"),
                    OsString::from(branch_ref),
                ];
                if let Err(err) = run_local_undo_write_git(
                    runner,
                    ctx,
                    &sym_args,
                    extra_envs,
                    "恢复 HEAD 分支指向",
                )
                .await
                {
                    return Err(Box::new((err, mutations)));
                }
                mutations.head_symref_or_detached_mutated = true;
            }
            Ok(mutations)
        }
        CapturedHeadState::Detached { oid } => {
            if live_head == pre_head {
                return Ok(mutations);
            }
            let mut upd_args = vec![
                OsString::from("update-ref"),
                OsString::from("--no-deref"),
                OsString::from("HEAD"),
                OsString::from(oid),
            ];
            if let CapturedHeadState::Detached {
                oid: live_detached_oid,
            } = live_head
            {
                upd_args.push(OsString::from(live_detached_oid));
            }
            if let Err(err) = run_local_undo_write_git(
                runner,
                ctx,
                &upd_args,
                extra_envs,
                "按 CAS 恢复分离头 HEAD OID",
            )
            .await
            {
                return Err(Box::new((err, mutations)));
            }
            mutations.head_symref_or_detached_mutated = true;
            Ok(mutations)
        }
    }
}

/// 当 HEAD 多步写入中途或索引原子发布失败时，使用全新未取消、有限时的独立上下文将已移动的 HEAD/分支引用精准回滚并实测验证回滚结果（R2-04 / R3-02）
#[allow(clippy::too_many_arguments)]
async fn rollback_head_state_verified(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    orig_live_head: &CapturedHeadState,
    applied_pre_head: &CapturedHeadState,
    orig_live_target_ref: Option<&ExactRefState>,
    mutations: AppliedHeadMutations,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    if mutations.target_ref_mutated {
        if let (
            CapturedHeadState::Branch {
                branch_ref,
                oid: applied_oid,
                ..
            },
            Some(ExactRefState::Direct(orig_oid)),
        ) = (applied_pre_head, orig_live_target_ref)
        {
            if orig_oid != applied_oid {
                let upd = [
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from(branch_ref),
                    OsString::from(orig_oid),
                    OsString::from(applied_oid),
                ];
                run_local_undo_rollback_git(runner, ctx, &upd, extra_envs, "回滚分支引用").await?;
            }
        } else if let (
            CapturedHeadState::Branch {
                branch_ref,
                oid: applied_oid,
                ..
            },
            Some(ExactRefState::Missing),
        ) = (applied_pre_head, orig_live_target_ref)
        {
            let del = [
                OsString::from("update-ref"),
                OsString::from("--no-deref"),
                OsString::from("-d"),
                OsString::from(branch_ref),
                OsString::from(applied_oid),
            ];
            run_local_undo_rollback_git(runner, ctx, &del, extra_envs, "回滚新建分支引用").await?;
        } else if let (
            CapturedHeadState::Unborn { branch_ref },
            Some(ExactRefState::Direct(orig_oid)),
        ) = (applied_pre_head, orig_live_target_ref)
        {
            let upd = [
                OsString::from("update-ref"),
                OsString::from("--no-deref"),
                OsString::from(branch_ref),
                OsString::from(orig_oid),
                OsString::from(zero_oid_for_len(orig_oid.len())),
            ];
            run_local_undo_rollback_git(runner, ctx, &upd, extra_envs, "回滚首个提交引用").await?;
        }
    }

    if mutations.head_symref_or_detached_mutated {
        match orig_live_head {
            CapturedHeadState::Branch { branch_ref, .. }
            | CapturedHeadState::Unborn { branch_ref } => {
                let sym = [
                    OsString::from("symbolic-ref"),
                    OsString::from("HEAD"),
                    OsString::from(branch_ref),
                ];
                run_local_undo_rollback_git(runner, ctx, &sym, extra_envs, "回滚 HEAD 符号引用")
                    .await?;
            }
            CapturedHeadState::Detached { oid } => {
                let upd = [
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from("HEAD"),
                    OsString::from(oid),
                ];
                run_local_undo_rollback_git(runner, ctx, &upd, extra_envs, "回滚分离头 HEAD")
                    .await?;
            }
        }
    }

    // 独立未取消实测核验：确认 HEAD 与目标分支引用确实完整回到撤销前状态
    let head_after = read_head_state_readonly(pctx, None).await?;
    if &head_after != orig_live_head {
        return Err(AppError::internal_error(format!(
            "回滚后实测 HEAD 为 {}，与预期 {} 不一致",
            head_after.display_label(),
            orig_live_head.display_label()
        )));
    }
    if let (Some(branch_ref), Some(expected_ref)) =
        (applied_pre_head.branch_ref(), orig_live_target_ref)
    {
        let ref_after = read_exact_ref_state_readonly(pctx, branch_ref, None).await?;
        if &ref_after != expected_ref {
            return Err(AppError::internal_error(format!(
                "回滚后实测分支引用「{branch_ref}」为 {}，与预期 {} 不一致",
                ref_after.display_label(),
                expected_ref.display_label()
            )));
        }
    }
    Ok(())
}

/// 原子写回冲突解决提交对应的 `.git/MERGE_HEAD`、`MERGE_MODE`、`MERGE_MSG` 文件（P1-04）
async fn restore_merge_resolution_context_files(
    git_dir: &Path,
    merge_ctx: &MergeResolutionContext,
) -> Result<(), AppError> {
    let gd = git_dir.to_path_buf();
    let ctx_owned = merge_ctx.clone();
    tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        let write_atomic = |name: &str, bytes: &[u8]| -> Result<(), AppError> {
            let dst = gd.join(name);
            let tmp = gd.join(format!(".turret-undo-{name}-{}", uuid::Uuid::new_v4().simple()));
            let res = (|| -> Result<(), AppError> {
                let mut f = platform::create_private_file_new(&tmp).map_err(|err| {
                    AppError::io_error(format!("创建临时合并上下文文件 '{name}' 失败: {err}"))
                })?;
                f.write_all(bytes).map_err(|err| {
                    AppError::io_error(format!("写入合并上下文文件 '{name}' 失败: {err}"))
                })?;
                f.sync_all().map_err(|err| {
                    AppError::io_error(format!("刷盘合并上下文文件 '{name}' 失败: {err}"))
                })?;
                drop(f);
                platform::atomic_replace_file(&tmp, &dst).map_err(|err| {
                    AppError::io_error(format!("原子发布合并上下文文件 '{name}' 失败: {err}"))
                })?;
                Ok(())
            })();
            if res.is_err() {
                let _ = fs::remove_file(&tmp);
            }
            res
        };
        write_atomic("MERGE_HEAD", &ctx_owned.merge_head_bytes)?;
        if let Some(ref mode_bytes) = ctx_owned.merge_mode_bytes {
            write_atomic("MERGE_MODE", mode_bytes)?;
        }
        if let Some(ref msg_bytes) = ctx_owned.merge_msg_bytes {
            write_atomic("MERGE_MSG", msg_bytes)?;
        }
        Ok(())
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待恢复合并上下文任务失败: {err}")))?
}

/// 检查仓库公共目录与当前工作树目录中是否存在外部 Git 配置锁（`config.lock` / `config.worktree.lock`），
/// 存在时拒绝修改或清理外部锁并立即返回 `ExternalLock`（R2-12 / R3-15）
fn ensure_no_external_config_lock(
    git_dir: &Path,
    common_dir: &Path,
    operation_id: &str,
) -> Result<(), AppError> {
    for lock_path in [
        common_dir.join("config.lock"),
        git_dir.join("config.worktree.lock"),
    ] {
        if fs::symlink_metadata(&lock_path).is_ok() {
            let mut err = AppError::external_lock(
                format!(
                    "检测到外部 Git 配置锁 '{}'，已中止分支配置恢复且绝不删除外部锁",
                    lock_path.to_string_lossy()
                ),
                Some(lock_path.to_string_lossy().into_owned()),
            );
            err.operation_id = Some(operation_id.to_string());
            return Err(err);
        }
    }
    Ok(())
}

/// 恢复前预检分支本地配置节条目的可恢复性，避免已重建分支后因非法键在写配置阶段才报错（R3-15）
fn validate_branch_config_entries_restorable(
    branch_name: &str,
    entries: &[CapturedBranchConfigEntry],
    operation_id: &str,
) -> Result<(), AppError> {
    let prefix = format!("branch.{branch_name}.");
    for entry in entries {
        if !entry.key.starts_with(&prefix)
            || entry.key.contains('\0')
            || entry.value.as_ref().is_some_and(|v| v.contains('\0'))
        {
            return Err(AppError::invalid_input(format!(
                "待恢复分支「{branch_name}」的本地配置项「{}」包含非法格式，已在写入前中止恢复",
                entry.key
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_invalid_branch_config_entry",
                "operationId": operation_id,
            })));
        }
    }
    Ok(())
}

/// 判断写后读回的本地分支配置项是否与待恢复配置精确匹配（兼容无值布尔项 `None` 写回为 `"true"` 或保持无值，R3-15）
pub(crate) fn branch_config_entries_match_restored(
    expected: &[CapturedBranchConfigEntry],
    actual: &[CapturedBranchConfigEntry],
) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    expected.iter().zip(actual.iter()).all(|(exp, act)| {
        if exp.key != act.key {
            return false;
        }
        match (&exp.value, &act.value) {
            (None, None) => true,
            (None, Some(v)) => v.eq_ignore_ascii_case("true"),
            (Some(ev), Some(av)) => ev == av,
            (Some(_), None) => false,
        }
    })
}

/// 完整恢复被删分支的 `--local` 配置节并严格核验（R2-12 / R2-17 / R3-15）：
/// - 仅在证明配置节确实不存在（C locale stderr 含 `no such section` 且实测为空）时忽略 `--remove-section` 非零退出；
/// - 任何外部 `config.lock`、权限错误或 I/O 失败必须直接报错，绝不静默忽略；
/// - 恢复完成后完整读回核验，保证与 `pre_config_entries` 语义精确一致（含无值布尔项 `None` 规范化为 `"true"`）；
/// - 返回是否实际覆写了外部配置变更。
#[allow(clippy::too_many_arguments)]
async fn restore_branch_local_config_section_verified(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    branch_name: &str,
    pre_config_entries: &[CapturedBranchConfigEntry],
    live_config_entries: &[CapturedBranchConfigEntry],
    had_external_config_change: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    // R2-17 & R3-15：如果当前实时本地配置已经与待恢复配置语义一致，无需重写且不报告覆写外部配置
    if branch_config_entries_match_restored(pre_config_entries, live_config_entries) {
        return Ok(false);
    }

    if had_external_config_change || !live_config_entries.is_empty() || !pre_config_entries.is_empty()
    {
        ensure_no_external_config_lock(&ctx.git_dir, &ctx.common_dir, &ctx.operation_id)?;
        let remove_args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--remove-section"),
            OsString::from(format!("branch.{branch_name}")),
        ];
        if let Err(err) = run_local_undo_write_git(
            runner,
            ctx,
            &remove_args,
            extra_envs,
            "清理分支旧配置节",
        )
        .await
        {
            // R2-12：严禁丢弃除“确凿不存在配置节”之外的任何错误！
            let stderr_lower = err
                .details
                .as_ref()
                .and_then(|d| d.get("stderr"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let msg_lower = err.message.to_ascii_lowercase();
            let is_lock_err = stderr_lower.contains("config.lock")
                || stderr_lower.contains("could not lock config file")
                || stderr_lower.contains("unable to lock");
            if is_lock_err {
                let lock_path = ctx.common_dir.join("config.lock");
                let mut lock_err = AppError::external_lock(
                    format!("清理分支「{branch_name}」配置节时遇到外部 config.lock，已中止并拒绝报告成功"),
                    Some(lock_path.to_string_lossy().into_owned()),
                );
                lock_err.operation_id = Some(ctx.operation_id.clone());
                return Err(lock_err);
            }
            let confirmed_absent = (stderr_lower.contains("no such section")
                || msg_lower.contains("no such section"))
                && read_branch_local_config_section_readonly(pctx, branch_name, ctx.cancel.as_ref())
                    .await?
                    .is_empty();
            if !confirmed_absent {
                return Err(err);
            }
        }
    }

    for entry in pre_config_entries {
        let val = entry.value.as_deref().unwrap_or("true");
        let args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--add"),
            OsString::from(&entry.key),
            OsString::from(val),
        ];
        run_local_undo_write_git(runner, ctx, &args, extra_envs, "恢复分支本地配置项").await?;
    }

    // R2-12 & R3-15：写后完整读回核验本地分支配置节与 `pre_config_entries` 语义精确一致（兼容无值布尔项）
    let verified = read_branch_local_config_section_readonly(pctx, branch_name, None).await?;
    if !branch_config_entries_match_restored(pre_config_entries, &verified) {
        return Err(AppError::internal_error(format!(
            "恢复分支「{branch_name}」本地配置节后读回核验不一致（预期 {} 项，实际 {} 项）",
            pre_config_entries.len(),
            verified.len()
        )));
    }
    Ok(had_external_config_change)
}
