//! 撤销预览评估、外部二次修改检出、硬阻断判定与确定性 `revalidation_token` 计算
//!
//! 预览过程 100% 纯只读，绝不消耗、弹出或删除任何恢复备份；
//! 预览与执行前重验严格共用同一 `evaluate_undo_record_readonly` 函数，保证判据完全同源：
//! - 独立重验实际待改写分支引用的 OID、符号类型及跨工作树占用状态（P0-04 / P0-07）；
//! - 绑定 Checkout 受影响路径与全部工作区脏文件的精确内容/类型/权限指纹，堵死旧令牌绕过（P0-01）；
//! - 拦截进行中合并/变基/冲突、目录占用冲突、Stash 外部顺序改写或重复 OID 等硬阻断场景（P0-06 / P1-04 / P1-06）；
//! - 异步预览探测完成后二次核验会话活跃与栈顶未漂移（P2-01）。

use std::collections::{BTreeSet, HashMap};

use crate::env_fix::CancellationToken;
use crate::git::reader::Sha256;
use crate::ipc::{
    AppError, RepoOperationKind, UndoExternalChangeItem, UndoExternalChangeKind,
    UndoPreviewRequest, UndoPreviewResponse, UndoPreviewScopeItem, UndoScopeItemKind,
    UNDO_REVALIDATION_TOKEN_PREFIX,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken};

use super::capture::index_stdout_budget_for_handle;
use super::filter_guard::{detect_checkout_filter_conflicts_readonly, TargetAttributesSource};
use super::fs_safe::probe_worktree_entry_fingerprint_sync;
use super::git_exec::{
    find_other_worktree_using_branch_readonly, list_dirty_tracked_worktree_paths_readonly,
    probe_operation_state_readonly, read_branch_local_config_section_readonly,
    read_exact_ref_state_readonly, read_head_state_readonly,
    read_worktree_status_fingerprint_readonly, verify_commit_object_exists_readonly,
    UndoProbeContext,
};
use super::index_io::read_index_snapshot_readonly_bounded;
use super::stash_restore::evaluate_drop_stash_readonly;
use super::types::{
    short_oid, CapturedBranchConfigEntry, CapturedHeadState, CapturedWorktreeEntryFingerprint,
    CapturedWorktreeEntryState, ExactRefState, MergePathRestorePlan, UndoEvaluationResult,
    UndoPayload, UndoRecord,
};
use super::worktree_plan::{
    detect_case_insensitive_restore_collisions, probe_ancestor_file_blocker_sync,
    verify_directory_only_contains_allowed_paths_sync,
};

/// 仅测试用：在异步身份核验完成之后、最终同步会话/栈顶检查之前触发（复现核验等待期间关仓重开，R2-24）
#[cfg(test)]
type PreviewAfterIdentityHook = Box<dyn FnOnce() + Send + 'static>;

#[cfg(test)]
static PREVIEW_AFTER_IDENTITY_HOOK: std::sync::Mutex<Option<PreviewAfterIdentityHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_preview_after_identity_hook_for_test(hook: Option<PreviewAfterIdentityHook>) {
    let mut g = PREVIEW_AFTER_IDENTITY_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

/// 纯只读预览当前仓库的撤销操作：绝不弹出或修改撤销栈，异步探测完成后二次复核原会话与栈顶（P2-01）
pub(crate) async fn preview_repo_undo(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: &UndoPreviewRequest,
    cancel: Option<&CancellationToken>,
) -> Result<UndoPreviewResponse, AppError> {
    if request.repo_id != handle.repo_id() {
        return Err(AppError::invalid_input(format!(
            "请求的 repoId '{}' 与目标仓库 '{}' 不匹配",
            request.repo_id,
            handle.repo_id()
        )));
    }
    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!("仓库会话 '{}' 已关闭，无法预览撤销操作", request.repo_id),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let physical_identity = handle.physical_identity();
    // 共享不可变 Arc<UndoRecord>，预览零深拷贝（P1-11）
    let record = handle.undo_stack().peek_top_checked(
        handle.repo_id(),
        handle.git_dir(),
        physical_identity,
        request.expected_entry_id.as_deref(),
    )?;
    let pctx = UndoProbeContext {
        worktree_root: handle.worktree_root().to_path_buf(),
        git_dir: handle.git_dir().to_path_buf(),
        common_dir: handle.common_dir().to_path_buf(),
        env_state: handle.env_state().clone(),
        extra_envs: handle.git_env_overrides(),
        operation_id: None,
    };
    let max_idx_stdout = index_stdout_budget_for_handle(handle);
    let eval = evaluate_undo_record_readonly(&pctx, &record, max_idx_stdout, cancel).await?;

    // R2-24：先完成最后一次异步物理仓库身份核验，再在返回前以零 `.await` 同步连续核验原会话活跃性与栈顶一致，彻底消除异步间隔
    handle.verify_live_worktree_identity_async(None).await?;

    #[cfg(test)]
    {
        let hook = PREVIEW_AFTER_IDENTITY_HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(f) = hook {
            f();
        }
    }

    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "预览撤销期间仓库会话 '{}' 已关闭或已重新打开，已拒绝交付过期预览",
                request.repo_id
            ),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }
    let top_after = handle.undo_stack().peek_top_checked(
        handle.repo_id(),
        handle.git_dir(),
        physical_identity,
        Some(&record.entry_id),
    )?;
    if top_after.entry_id != record.entry_id {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            "预览撤销期间仓库撤销栈顶已发生变化，请重新预览后再操作",
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let (observed_state_version, observed_index_version) = handle.current_versions();
    let has_external_changes = !eval.external_changes.is_empty();
    let can_execute = eval.blocking_reason.is_none();
    // R2-26：明确区分“允许确认覆盖”与“强制阻断”；命中硬阻断时 canExecute=false 且 requiresOverwriteConfirmation=false
    let requires_overwrite_confirmation = can_execute && has_external_changes;

    Ok(UndoPreviewResponse {
        repo_id: handle.repo_id().to_string(),
        entry_id: record.entry_id.clone(),
        action_kind: record.action_kind,
        summary: record.summary.clone(),
        created_at_ms: record.created_at_ms,
        scope_items: eval.scope_items,
        has_external_changes,
        external_changes: eval.external_changes,
        can_execute,
        blocking_reason: eval.blocking_reason,
        requires_overwrite_confirmation,
        revalidation_token: eval.revalidation_token,
        observed_state_version,
        observed_index_version,
    })
}

/// 纯只读观测仓库当前实时状态、比对写后预期指纹、生成操作范围、外部二次修改、硬阻断原因及 `revalidation_token`
pub(crate) async fn evaluate_undo_record_readonly(
    pctx: &UndoProbeContext,
    record: &UndoRecord,
    max_index_stdout_bytes: usize,
    cancel: Option<&CancellationToken>,
) -> Result<UndoEvaluationResult, AppError> {
    let mut scope_items = Vec::new();
    let mut external_changes = Vec::new();
    let mut blocking_reason: Option<String> = None;
    let mut live_target_ref_state: Option<ExactRefState> = None;
    let mut live_worktree_fingerprints: HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint> =
        HashMap::new();
    let mut external_worktree_targets_changed: Vec<Vec<u8>> = Vec::new();
    let mut live_branch_config_changed = false;
    let mut live_branch_config_entries: Vec<CapturedBranchConfigEntry> = Vec::new();

    let mut token_hasher = Sha256::new();
    token_hasher.update(b"turret-undo-reval-v2\0");
    token_hasher.update(record.repo_id.as_bytes());
    token_hasher.update(b"\0");
    token_hasher.update(record.canonical_git_dir.as_os_str().as_encoded_bytes());
    token_hasher.update(b"\0");
    token_hasher.update(
        record
            .canonical_worktree_root
            .as_os_str()
            .as_encoded_bytes(),
    );
    token_hasher.update(b"\0");
    token_hasher.update(
        format!(
            "pid:{}:{}:{}:{}:{}:{}:{}:{}:{}\0",
            record.physical_identity.worktree_identity.volume_id,
            record.physical_identity.worktree_identity.file_id_high,
            record.physical_identity.worktree_identity.file_id_low,
            record.physical_identity.git_dir_identity.volume_id,
            record.physical_identity.git_dir_identity.file_id_high,
            record.physical_identity.git_dir_identity.file_id_low,
            record.physical_identity.common_dir_identity.volume_id,
            record.physical_identity.common_dir_identity.file_id_high,
            record.physical_identity.common_dir_identity.file_id_low,
        )
        .as_bytes(),
    );
    token_hasher.update(record.entry_id.as_bytes());
    token_hasher.update(b"\0");

    // P1-04：探测活动合并/变基/拣选/还原/冲突态，此类活动操作态严格硬阻断通用撤销
    let (op_kind, conflict_count, active_markers) =
        probe_operation_state_readonly(pctx, cancel).await?;
    token_hasher.update(
        format!(
            "op:{op_kind:?}:{conflict_count}:{}\0",
            active_markers.join(",")
        )
        .as_bytes(),
    );
    if op_kind != RepoOperationKind::None || conflict_count > 0 || !active_markers.is_empty() {
        let detail_label = if active_markers.is_empty() {
            format!("{op_kind:?}（冲突数 {conflict_count}）")
        } else {
            format!(
                "{op_kind:?}（冲突数 {conflict_count}，标记：{}）",
                active_markers.join(", ")
            )
        };
        let reason = format!(
            "仓库当前处于进行中操作或冲突状态（{detail_label}），为保护活动操作现场已拒绝通用撤销，请先完成或中止当前操作"
        );
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::RepoOperationActive,
            target: "仓库状态".to_string(),
            expected_post_write_value: Some("无进行中操作".to_string()),
            actual_current_value: Some(detail_label),
            description: reason.clone(),
        });
        blocking_reason.get_or_insert(reason);
    }

    let current_head = read_head_state_readonly(pctx, cancel).await?;
    let current_index =
        read_index_snapshot_readonly_bounded(pctx, None, max_index_stdout_bytes, cancel).await?;
    token_hasher.update(b"head:");
    token_hasher.update(current_head.fingerprint_token().as_bytes());
    token_hasher.update(b"\0index:");
    token_hasher.update(current_index.sha256_hex.as_bytes());
    token_hasher.update(b"\0");

    match &record.payload {
        UndoPayload::CommitOrAmend {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            hook_drifted_head,
            hook_drifted_index,
            merge_resolution,
        } => {
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Head,
                target: "HEAD".to_string(),
                restore_target_value: Some(pre_head.display_label()),
                current_value: Some(current_head.display_label()),
                description: format!("将 HEAD 恢复至 {}", pre_head.display_label()),
            });
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Index,
                target: "暂存区（Index）".to_string(),
                restore_target_value: Some(format!("{} 个暂存条目", pre_index.entry_count)),
                current_value: Some(format!("{} 个暂存条目", current_index.entry_count)),
                description: if merge_resolution.is_some() {
                    "将暂存区与合并上下文（MERGE_HEAD）精确恢复至提交前状态，保留工作区内容"
                        .to_string()
                } else {
                    "将暂存区精确恢复至提交前状态，保留工作区内容".to_string()
                },
            });

            // P0-04：独立重验实际目标分支引用的实时 OID、符号类型与跨工作树占用
            let (ref_state_opt, ref_block) = evaluate_target_branch_ref_independently(
                pctx,
                pre_head,
                post_head,
                &mut scope_items,
                &mut external_changes,
                &mut token_hasher,
                cancel,
            )
            .await?;
            live_target_ref_state = ref_state_opt;
            if let Some(reason) = ref_block {
                blocking_reason.get_or_insert(reason);
            }

            compare_head_and_index(
                post_head,
                &current_head,
                post_index_sha256,
                &current_index.sha256_hex,
                &mut external_changes,
            );

            // R2-09：若提交完成瞬间观测到 post-commit Hook 修改了暂存区，明确强化外部修改说明以防静默丢弃
            if *hook_drifted_index && current_index.sha256_hex != *post_index_sha256 {
                if let Some(idx_item) = external_changes
                    .iter_mut()
                    .find(|c| c.kind == UndoExternalChangeKind::IndexModified)
                {
                    idx_item.description =
                        "检测到提交完成后暂存区存在额外暂存内容（如 post-commit Hook 修改了暂存区），继续撤销将恢复提交前暂存区并覆盖这些暂存更改"
                            .to_string();
                }
            }

            // P0-08：若提交完成瞬间就检测到 post-commit Hook 追加了额外提交，即使其他检查变化也显式标注并阻断无提示多回退
            if let Some(drifted) = hook_drifted_head {
                let already_reported_head = external_changes.iter().any(|c| {
                    matches!(
                        c.kind,
                        UndoExternalChangeKind::HeadMoved | UndoExternalChangeKind::BranchRefMoved
                    )
                });
                let hook_msg = format!(
                    "提交后检测到额外提交或非预期推进（如 post-commit Hook 将 HEAD 推进至 {}，本次提交实际为 {}），已禁止无提示多回退一步",
                    drifted.display_label(),
                    post_head.display_label()
                );
                if !already_reported_head {
                    external_changes.push(UndoExternalChangeItem {
                        kind: UndoExternalChangeKind::BranchRefMoved,
                        target: post_head
                            .branch_ref()
                            .unwrap_or("HEAD")
                            .to_string(),
                        expected_post_write_value: Some(post_head.display_label()),
                        actual_current_value: Some(drifted.display_label()),
                        description: hook_msg.clone(),
                    });
                }
                blocking_reason.get_or_insert(hook_msg);
            }
        }
        UndoPayload::Merge {
            source_ref,
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            affected_paths,
        } => {
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Head,
                target: "HEAD".to_string(),
                restore_target_value: Some(pre_head.display_label()),
                current_value: Some(current_head.display_label()),
                description: format!(
                    "撤销对「{source_ref}」的合并，将 HEAD 恢复至 {}",
                    pre_head.display_label()
                ),
            });
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Index,
                target: "暂存区（Index）".to_string(),
                restore_target_value: Some(format!("{} 个暂存条目", pre_index.entry_count)),
                current_value: Some(format!("{} 个暂存条目", current_index.entry_count)),
                description: "将暂存区恢复至合并前状态".to_string(),
            });

            let (ref_state_opt, ref_block) = evaluate_target_branch_ref_independently(
                pctx,
                pre_head,
                post_head,
                &mut scope_items,
                &mut external_changes,
                &mut token_hasher,
                cancel,
            )
            .await?;
            live_target_ref_state = ref_state_opt;
            if let Some(reason) = ref_block {
                blocking_reason.get_or_insert(reason);
            }

            compare_head_and_index(
                post_head,
                &current_head,
                post_index_sha256,
                &current_index.sha256_hex,
                &mut external_changes,
            );

            let allowed_removable: BTreeSet<Vec<u8>> = affected_paths
                .iter()
                .filter_map(|p| match &p.plan {
                    MergePathRestorePlan::RemoveAddedPath { .. } => Some(p.raw_path_bytes.clone()),
                    MergePathRestorePlan::RestoreCapturedState {
                        pre_state: CapturedWorktreeEntryState::Missing,
                        ..
                    } => Some(p.raw_path_bytes.clone()),
                    _ => None,
                })
                .collect();

            // R2-15 & R3-11：检测需要从原提交树检出的路径（含目标提交树中的 `.gitattributes`）是否命中活动外部内容过滤器
            let tree_checkout_paths: Vec<Vec<u8>> = affected_paths
                .iter()
                .filter_map(|p| match &p.plan {
                    MergePathRestorePlan::RestoreFromPreTree { .. } => {
                        Some(p.raw_path_bytes.clone())
                    }
                    _ => None,
                })
                .collect();
            check_and_record_external_filter_conflicts(
                pctx,
                &tree_checkout_paths,
                pre_head.oid().map(TargetAttributesSource::CommitTree),
                &mut external_changes,
                &mut blocking_reason,
                &mut token_hasher,
                cancel,
            )
            .await?;

            // R3-19：大小写不敏感卷上提前检查待恢复目标集合内部是否存在无法共存的大小写碰撞，首次写入前即阻断
            let merge_restore_targets: Vec<Vec<u8>> = affected_paths
                .iter()
                .filter_map(|p| match &p.plan {
                    MergePathRestorePlan::RestoreFromPreTree { .. } => {
                        Some(p.raw_path_bytes.clone())
                    }
                    MergePathRestorePlan::RestoreCapturedState { pre_state, .. }
                        if !matches!(pre_state, CapturedWorktreeEntryState::Missing) =>
                    {
                        Some(p.raw_path_bytes.clone())
                    }
                    _ => None,
                })
                .collect();
            if let Some((a, b)) = detect_case_insensitive_restore_collisions(
                &pctx.worktree_root,
                &merge_restore_targets,
            ) {
                let msg = format!(
                    "当前工作区文件系统大小写不敏感，待恢复路径「{a}」与「{b}」存在大小写碰撞，已在首次写入前阻断撤销以防半成品现场"
                );
                token_hasher.update(b"merge-case-collision:");
                token_hasher.update(a.as_bytes());
                token_hasher.update(b"|");
                token_hasher.update(b.as_bytes());
                token_hasher.update(b"\0");
                external_changes.push(UndoExternalChangeItem {
                    kind: UndoExternalChangeKind::WorktreeFileModified,
                    target: a,
                    expected_post_write_value: Some("大小写无冲突恢复计划".to_string()),
                    actual_current_value: Some(format!("与「{b}」冲突")),
                    description: msg.clone(),
                });
                blocking_reason.get_or_insert(msg);
            }

            let wt = pctx.worktree_root.clone();
            let raw_list: Vec<Vec<u8>> = affected_paths
                .iter()
                .map(|p| p.raw_path_bytes.clone())
                .collect();
            let nested_children: Vec<Vec<u8>> = collect_nested_dir_child_paths_from_merge(affected_paths);
            let allowed_for_check = allowed_removable.clone();
            let (probed_fps, nested_probed, dir_scope_issues, ancestor_blockers) =
                tokio::task::spawn_blocking(move || -> Result<_, AppError> {
                    let mut out = Vec::with_capacity(raw_list.len());
                    let mut dir_issues: HashMap<Vec<u8>, String> = HashMap::new();
                    let mut anc_blockers: HashMap<Vec<u8>, (Vec<u8>, CapturedWorktreeEntryFingerprint)> =
                        HashMap::new();
                    for raw in raw_list {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                        if fp.is_directory() {
                            if let Err(reason) = verify_directory_only_contains_allowed_paths_sync(
                                &wt,
                                &raw,
                                &allowed_for_check,
                            ) {
                                dir_issues.insert(raw.clone(), reason);
                            }
                        } else if let Some((anc_raw, anc_fp)) =
                            probe_ancestor_file_blocker_sync(&wt, &raw)?
                        {
                            if !allowed_for_check.contains(&anc_raw) {
                                anc_blockers.insert(raw.clone(), (anc_raw, anc_fp));
                            }
                        }
                        out.push((raw, fp));
                    }
                    let mut nested_out = Vec::with_capacity(nested_children.len());
                    for child_raw in nested_children {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &child_raw)?;
                        nested_out.push((child_raw, fp));
                    }
                    Ok((out, nested_out, dir_issues, anc_blockers))
                })
                .await
                .map_err(|err| AppError::internal_error(format!("检测合并路径状态失败: {err}")))??;

            for (child_raw, child_fp) in nested_probed {
                token_hasher.update(b"merge-nested:");
                token_hasher.update(&child_raw);
                token_hasher.update(b"=");
                token_hasher.update(child_fp.fingerprint_token().as_bytes());
                token_hasher.update(b"\0");
                live_worktree_fingerprints.insert(child_raw, child_fp);
            }

            for (item, (raw, live_fp)) in affected_paths.iter().zip(probed_fps) {
                token_hasher.update(b"merge-file:");
                token_hasher.update(&raw);
                token_hasher.update(b"=");
                token_hasher.update(live_fp.fingerprint_token().as_bytes());
                token_hasher.update(b"\0");
                live_worktree_fingerprints.insert(raw.clone(), live_fp.clone());

                let (restore_desc, will_write_worktree, expects_non_dir_target) = match &item.plan {
                    MergePathRestorePlan::PreservePreExistingWorktree { .. } => (
                        "保留合并前既有工作区本地修改（不覆盖）".to_string(),
                        false,
                        false,
                    ),
                    MergePathRestorePlan::RestoreCapturedState { pre_state, .. } => (
                        format!("恢复合并前本地状态：{}", pre_state.display_label()),
                        true,
                        !matches!(
                            pre_state,
                            CapturedWorktreeEntryState::UntrackedDirectory { .. }
                        ),
                    ),
                    MergePathRestorePlan::RestoreFromPreTree { .. } => {
                        ("恢复合并前提交树版本".to_string(), true, true)
                    }
                    MergePathRestorePlan::RemoveAddedPath { .. } => {
                        ("移除合并新增文件".to_string(), true, true)
                    }
                };
                scope_items.push(UndoPreviewScopeItem {
                    kind: UndoScopeItemKind::WorktreeFile,
                    target: item.display_path.clone(),
                    restore_target_value: Some(restore_desc),
                    current_value: Some(live_fp.display_label()),
                    description: format!("受合并影响的工作区路径「{}」", item.display_path),
                });

                let expected_post_fp = item.plan.post_fingerprint();
                if expected_post_fp != &live_fp {
                    compare_worktree_file_fingerprint(
                        &item.display_path,
                        expected_post_fp,
                        &live_fp,
                        &mut external_changes,
                    );
                    if will_write_worktree {
                        external_worktree_targets_changed.push(raw.clone());
                    }
                }
                // R2-05：严格证明文件↔目录转换范围纯净，且绝不静默移除范围外祖先普通文件
                if will_write_worktree && expects_non_dir_target && live_fp.is_directory() {
                    if let Some(issue) = dir_scope_issues.get(&raw) {
                        token_hasher.update(b"merge-dir-scope-block:");
                        token_hasher.update(&raw);
                        token_hasher.update(b"=");
                        token_hasher.update(issue.as_bytes());
                        token_hasher.update(b"\0");
                        let msg = format!(
                            "路径「{}」当前已被包含范围外条目的目录占用（{issue}），为防止误删无关文件已阻断恢复",
                            item.display_path
                        );
                        external_changes.push(UndoExternalChangeItem {
                            kind: UndoExternalChangeKind::WorktreeFileModified,
                            target: item.display_path.clone(),
                            expected_post_write_value: Some(expected_post_fp.display_label()),
                            actual_current_value: Some(live_fp.display_label()),
                            description: msg.clone(),
                        });
                        blocking_reason.get_or_insert(msg);
                    }
                }
                if will_write_worktree {
                    if let Some((anc_raw, anc_fp)) = ancestor_blockers.get(&raw) {
                        let anc_disp = String::from_utf8_lossy(anc_raw).into_owned();
                        token_hasher.update(b"merge-anc-block:");
                        token_hasher.update(anc_raw);
                        token_hasher.update(b"=");
                        token_hasher.update(anc_fp.fingerprint_token().as_bytes());
                        token_hasher.update(b"\0");
                        let msg = format!(
                            "恢复「{}」所需的祖先路径「{anc_disp}」当前被范围外普通文件占用（{}），为防止误删用户文件已阻断恢复",
                            item.display_path,
                            anc_fp.display_label()
                        );
                        external_changes.push(UndoExternalChangeItem {
                            kind: UndoExternalChangeKind::WorktreeFileCreated,
                            target: anc_disp,
                            expected_post_write_value: Some("目录或不存在".to_string()),
                            actual_current_value: Some(anc_fp.display_label()),
                            description: msg.clone(),
                        });
                        blocking_reason.get_or_insert(msg);
                    }
                }
            }
        }
        UndoPayload::ResetSoftOrMixed {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
        } => {
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Head,
                target: "HEAD".to_string(),
                restore_target_value: Some(pre_head.display_label()),
                current_value: Some(current_head.display_label()),
                description: format!("将 HEAD 恢复至重置前的 {}", pre_head.display_label()),
            });
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Index,
                target: "暂存区（Index）".to_string(),
                restore_target_value: Some(format!("{} 个暂存条目", pre_index.entry_count)),
                current_value: Some(format!("{} 个暂存条目", current_index.entry_count)),
                description: "将暂存区精确恢复至重置前状态，不改动工作区".to_string(),
            });

            let (ref_state_opt, ref_block) = evaluate_target_branch_ref_independently(
                pctx,
                pre_head,
                post_head,
                &mut scope_items,
                &mut external_changes,
                &mut token_hasher,
                cancel,
            )
            .await?;
            live_target_ref_state = ref_state_opt;
            if let Some(reason) = ref_block {
                blocking_reason.get_or_insert(reason);
            }

            compare_head_and_index(
                post_head,
                &current_head,
                post_index_sha256,
                &current_index.sha256_hex,
                &mut external_changes,
            );
        }
        UndoPayload::ResetHard {
            pre_head,
            pre_index,
            post_head,
            post_index_sha256,
            restore_from_pre_index_paths,
            remove_only_in_post_index_paths,
            dirty_worktree_files,
            post_affected_fingerprints,
        } => {
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Head,
                target: "HEAD".to_string(),
                restore_target_value: Some(pre_head.display_label()),
                current_value: Some(current_head.display_label()),
                description: format!("将 HEAD 恢复至重置前的 {}", pre_head.display_label()),
            });
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Index,
                target: "暂存区（Index）".to_string(),
                restore_target_value: Some(format!("{} 个暂存条目", pre_index.entry_count)),
                current_value: Some(format!("{} 个暂存条目", current_index.entry_count)),
                description: "将暂存区恢复至 Hard Reset 前状态".to_string(),
            });

            let (ref_state_opt, ref_block) = evaluate_target_branch_ref_independently(
                pctx,
                pre_head,
                post_head,
                &mut scope_items,
                &mut external_changes,
                &mut token_hasher,
                cancel,
            )
            .await?;
            live_target_ref_state = ref_state_opt;
            if let Some(reason) = ref_block {
                blocking_reason.get_or_insert(reason);
            }

            compare_head_and_index(
                post_head,
                &current_head,
                post_index_sha256,
                &current_index.sha256_hex,
                &mut external_changes,
            );

            // R2-15 & R3-11：检测需要从 pre_index 离线检出恢复的路径（含 pre_index 中的 `.gitattributes`）是否命中活动外部内容过滤器
            let dirty_set: BTreeSet<&[u8]> = dirty_worktree_files
                .iter()
                .map(|d| d.raw_path_bytes.as_slice())
                .collect();
            let index_checkout_paths: Vec<Vec<u8>> = restore_from_pre_index_paths
                .iter()
                .filter(|p| !dirty_set.contains(p.as_slice()))
                .cloned()
                .collect();
            check_and_record_external_filter_conflicts(
                pctx,
                &index_checkout_paths,
                Some(TargetAttributesSource::IndexSnapshot(pre_index)),
                &mut external_changes,
                &mut blocking_reason,
                &mut token_hasher,
                cancel,
            )
            .await?;

            // R3-19：大小写不敏感卷上提前检查 Hard Reset 恢复目标集合的大小写碰撞
            let mut reset_restore_targets: Vec<Vec<u8>> = index_checkout_paths.clone();
            for item in dirty_worktree_files {
                if !matches!(item.pre_state, CapturedWorktreeEntryState::Missing) {
                    reset_restore_targets.push(item.raw_path_bytes.clone());
                }
            }
            if let Some((a, b)) = detect_case_insensitive_restore_collisions(
                &pctx.worktree_root,
                &reset_restore_targets,
            ) {
                let msg = format!(
                    "当前工作区文件系统大小写不敏感，待恢复路径「{a}」与「{b}」存在大小写碰撞，已在首次写入前阻断撤销以防半成品现场"
                );
                token_hasher.update(b"reset-case-collision:");
                token_hasher.update(a.as_bytes());
                token_hasher.update(b"|");
                token_hasher.update(b.as_bytes());
                token_hasher.update(b"\0");
                external_changes.push(UndoExternalChangeItem {
                    kind: UndoExternalChangeKind::WorktreeFileModified,
                    target: a,
                    expected_post_write_value: Some("大小写无冲突恢复计划".to_string()),
                    actual_current_value: Some(format!("与「{b}」冲突")),
                    description: msg.clone(),
                });
                blocking_reason.get_or_insert(msg);
            }

            // R2-05：精确计算允许被本次撤销移除的受控路径集合与需要写入非目录文件的目标路径集合
            let mut allowed_removable: BTreeSet<Vec<u8>> =
                remove_only_in_post_index_paths.iter().cloned().collect();
            let mut write_non_dir_targets: BTreeSet<Vec<u8>> =
                restore_from_pre_index_paths.iter().cloned().collect();
            for item in dirty_worktree_files {
                match &item.pre_state {
                    CapturedWorktreeEntryState::Missing => {
                        allowed_removable.insert(item.raw_path_bytes.clone());
                        write_non_dir_targets.remove(&item.raw_path_bytes);
                    }
                    CapturedWorktreeEntryState::UntrackedDirectory { .. } => {
                        write_non_dir_targets.remove(&item.raw_path_bytes);
                    }
                    _ => {
                        write_non_dir_targets.insert(item.raw_path_bytes.clone());
                    }
                }
            }

            let wt = pctx.worktree_root.clone();
            let raw_list: Vec<Vec<u8>> = post_affected_fingerprints
                .iter()
                .map(|e| e.raw_path_bytes.clone())
                .collect();
            let nested_children: Vec<Vec<u8>> =
                collect_nested_dir_child_paths_from_items(dirty_worktree_files);
            let allowed_for_check = allowed_removable.clone();
            let write_targets_for_check = write_non_dir_targets.clone();
            let (probed_fps, nested_probed, dir_scope_issues, ancestor_blockers) =
                tokio::task::spawn_blocking(move || -> Result<_, AppError> {
                    let mut out = Vec::with_capacity(raw_list.len());
                    let mut dir_issues: HashMap<Vec<u8>, String> = HashMap::new();
                    let mut anc_blockers: HashMap<Vec<u8>, (Vec<u8>, CapturedWorktreeEntryFingerprint)> =
                        HashMap::new();
                    for raw in raw_list {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                        if fp.is_directory() && write_targets_for_check.contains(&raw) {
                            if let Err(reason) = verify_directory_only_contains_allowed_paths_sync(
                                &wt,
                                &raw,
                                &allowed_for_check,
                            ) {
                                dir_issues.insert(raw.clone(), reason);
                            }
                        } else if write_targets_for_check.contains(&raw) {
                            if let Some((anc_raw, anc_fp)) =
                                probe_ancestor_file_blocker_sync(&wt, &raw)?
                            {
                                if !allowed_for_check.contains(&anc_raw) {
                                    anc_blockers.insert(raw.clone(), (anc_raw, anc_fp));
                                }
                            }
                        }
                        out.push((raw, fp));
                    }
                    let mut nested_out = Vec::with_capacity(nested_children.len());
                    for child_raw in nested_children {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &child_raw)?;
                        nested_out.push((child_raw, fp));
                    }
                    Ok((out, nested_out, dir_issues, anc_blockers))
                })
                .await
                .map_err(|err| AppError::internal_error(format!("检测重置路径状态失败: {err}")))??;

            for (child_raw, child_fp) in nested_probed {
                token_hasher.update(b"reset-nested:");
                token_hasher.update(&child_raw);
                token_hasher.update(b"=");
                token_hasher.update(child_fp.fingerprint_token().as_bytes());
                token_hasher.update(b"\0");
                live_worktree_fingerprints.insert(child_raw, child_fp);
            }

            for (entry, (raw, live_fp)) in post_affected_fingerprints.iter().zip(probed_fps) {
                token_hasher.update(b"reset-file:");
                token_hasher.update(&raw);
                token_hasher.update(b"=");
                token_hasher.update(live_fp.fingerprint_token().as_bytes());
                token_hasher.update(b"\0");
                live_worktree_fingerprints.insert(raw.clone(), live_fp.clone());

                scope_items.push(UndoPreviewScopeItem {
                    kind: UndoScopeItemKind::WorktreeFile,
                    target: entry.display_path.clone(),
                    restore_target_value: Some("恢复 Hard Reset 前的工作区内容".to_string()),
                    current_value: Some(live_fp.display_label()),
                    description: format!("还原 Hard Reset 清空或修改的文件「{}」", entry.display_path),
                });
                if entry.fingerprint != live_fp {
                    compare_worktree_file_fingerprint(
                        &entry.display_path,
                        &entry.fingerprint,
                        &live_fp,
                        &mut external_changes,
                    );
                    external_worktree_targets_changed.push(raw.clone());
                }
                // R2-05：待恢复为文件的路径若被目录占用，必须 100% 证明目录内仅有本次可移除受控条目，存在额外文件（如 node/private）即硬阻断！
                if live_fp.is_directory() && write_non_dir_targets.contains(&raw) {
                    if let Some(issue) = dir_scope_issues.get(&raw) {
                        token_hasher.update(b"reset-dir-scope-block:");
                        token_hasher.update(&raw);
                        token_hasher.update(b"=");
                        token_hasher.update(issue.as_bytes());
                        token_hasher.update(b"\0");
                        let msg = format!(
                            "路径「{}」当前被包含恢复范围外条目的目录占用（{issue}），为防止误删无关文件已阻断恢复",
                            entry.display_path
                        );
                        if entry.fingerprint == live_fp {
                            external_changes.push(UndoExternalChangeItem {
                                kind: UndoExternalChangeKind::WorktreeFileModified,
                                target: entry.display_path.clone(),
                                expected_post_write_value: Some(entry.fingerprint.display_label()),
                                actual_current_value: Some(live_fp.display_label()),
                                description: msg.clone(),
                            });
                        }
                        blocking_reason.get_or_insert(msg);
                    }
                } else if live_fp.is_directory() && !entry.fingerprint.is_directory() {
                    let msg = format!(
                        "路径「{}」当前已被目录占用，为防止误删目录内无关内容已阻断恢复，请先手动移走该目录",
                        entry.display_path
                    );
                    blocking_reason.get_or_insert(msg);
                }
                // R2-05：待恢复子路径（如 d/f）若其祖先路径（如 d）被范围外普通文件占用，显式告警并硬阻断！
                if let Some((anc_raw, anc_fp)) = ancestor_blockers.get(&raw) {
                    let anc_disp = String::from_utf8_lossy(anc_raw).into_owned();
                    token_hasher.update(b"reset-anc-block:");
                    token_hasher.update(anc_raw);
                    token_hasher.update(b"=");
                    token_hasher.update(anc_fp.fingerprint_token().as_bytes());
                    token_hasher.update(b"\0");
                    let msg = format!(
                        "恢复「{}」所需的祖先路径「{anc_disp}」当前被范围外普通文件占用（{}），为防止误删用户文件已阻断恢复",
                        entry.display_path,
                        anc_fp.display_label()
                    );
                    external_changes.push(UndoExternalChangeItem {
                        kind: UndoExternalChangeKind::WorktreeFileCreated,
                        target: anc_disp,
                        expected_post_write_value: Some("目录或不存在".to_string()),
                        actual_current_value: Some(anc_fp.display_label()),
                        description: msg.clone(),
                    });
                    blocking_reason.get_or_insert(msg);
                }
            }
        }
        UndoPayload::CheckoutBranch {
            pre_head,
            post_head,
            post_index_sha256,
            affected_paths,
            post_dirty_fingerprints,
            post_worktree_status_sha256,
            ..
        } => {
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::Head,
                target: "HEAD".to_string(),
                restore_target_value: Some(pre_head.display_label()),
                current_value: Some(current_head.display_label()),
                description: format!("切回之前的 {}", pre_head.display_label()),
            });
            compare_head_and_index(
                post_head,
                &current_head,
                post_index_sha256,
                &current_index.sha256_hex,
                &mut external_changes,
            );

            // P0-04 & R2-16：检查原分支引用（含原 Unborn 分支！）是否被外部创建、移动、删除、变成符号引用或被其他工作树占用
            match pre_head {
                CapturedHeadState::Branch {
                    branch_ref,
                    short_name,
                    oid,
                } => {
                    let live_orig_state =
                        read_exact_ref_state_readonly(pctx, branch_ref, cancel).await?;
                    let other_wt =
                        find_other_worktree_using_branch_readonly(pctx, branch_ref, cancel).await?;
                    token_hasher.update(b"orig-ref:");
                    token_hasher.update(branch_ref.as_bytes());
                    token_hasher.update(b"=");
                    token_hasher.update(live_orig_state.fingerprint_token().as_bytes());
                    token_hasher.update(b"|wt=");
                    token_hasher.update(other_wt.as_deref().unwrap_or("none").as_bytes());
                    token_hasher.update(b"\0");
                    live_target_ref_state = Some(live_orig_state.clone());

                    scope_items.push(UndoPreviewScopeItem {
                        kind: UndoScopeItemKind::BranchRef,
                        target: branch_ref.clone(),
                        restore_target_value: Some(format!("{short_name} @ {}", short_oid(oid))),
                        current_value: Some(live_orig_state.display_label()),
                        description: format!("核验并切回原本地分支「{short_name}」"),
                    });

                    if let Some(wt_path) = other_wt {
                        let msg = format!(
                            "原本地分支「{short_name}」当前正被其他工作树（{wt_path}）检出或占用，禁止覆盖切回"
                        );
                        external_changes.push(UndoExternalChangeItem {
                            kind: UndoExternalChangeKind::BranchRefMoved,
                            target: branch_ref.clone(),
                            expected_post_write_value: Some(short_oid(oid).to_string()),
                            actual_current_value: Some(format!("被工作树占用：{wt_path}")),
                            description: msg.clone(),
                        });
                        blocking_reason.get_or_insert(msg);
                    } else if live_orig_state != ExactRefState::Direct(oid.clone()) {
                        external_changes.push(UndoExternalChangeItem {
                            kind: UndoExternalChangeKind::BranchRefMoved,
                            target: branch_ref.clone(),
                            expected_post_write_value: Some(short_oid(oid).to_string()),
                            actual_current_value: Some(live_orig_state.display_label()),
                            description: format!(
                                "原分支「{short_name}」在切走后发生了外部变动（当前：{}），切回将恢复原提交指向",
                                live_orig_state.display_label()
                            ),
                        });
                        if matches!(live_orig_state, ExactRefState::Symbolic(_)) {
                            blocking_reason.get_or_insert_with(|| {
                                format!("原分支引用「{branch_ref}」已被替换为符号引用，禁止直接覆盖")
                            });
                        }
                    }
                }
                CapturedHeadState::Unborn { branch_ref } => {
                    // R2-16：原 Unborn 分支后来已被外部创建或被其他工作树占用时，必须检出冲突、绑定令牌并硬阻断！
                    let short_name = branch_ref
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch_ref);
                    let live_orig_state =
                        read_exact_ref_state_readonly(pctx, branch_ref, cancel).await?;
                    let other_wt =
                        find_other_worktree_using_branch_readonly(pctx, branch_ref, cancel).await?;
                    token_hasher.update(b"orig-unborn-ref:");
                    token_hasher.update(branch_ref.as_bytes());
                    token_hasher.update(b"=");
                    token_hasher.update(live_orig_state.fingerprint_token().as_bytes());
                    token_hasher.update(b"|wt=");
                    token_hasher.update(other_wt.as_deref().unwrap_or("none").as_bytes());
                    token_hasher.update(b"\0");
                    live_target_ref_state = Some(live_orig_state.clone());

                    scope_items.push(UndoPreviewScopeItem {
                        kind: UndoScopeItemKind::BranchRef,
                        target: branch_ref.clone(),
                        restore_target_value: Some(format!("{short_name}（保持未出生 / 不存在）")),
                        current_value: Some(live_orig_state.display_label()),
                        description: format!("核验原未出生分支「{short_name}」仍不存在后再切回"),
                    });

                    if let Some(wt_path) = other_wt {
                        let msg = format!(
                            "原未出生分支「{short_name}」后来已被其他工作树（{wt_path}）创建或占用，禁止静默将 HEAD 指回该分支"
                        );
                        external_changes.push(UndoExternalChangeItem {
                            kind: UndoExternalChangeKind::BranchRefMoved,
                            target: branch_ref.clone(),
                            expected_post_write_value: Some("不存在（Unborn）".to_string()),
                            actual_current_value: Some(format!("被工作树占用：{wt_path}")),
                            description: msg.clone(),
                        });
                        blocking_reason.get_or_insert(msg);
                    } else if live_orig_state != ExactRefState::Missing {
                        let msg = format!(
                            "原未出生分支「{short_name}」在切走后已被外部创建（当前：{}），为防止静默指向该外部提交已阻断切回",
                            live_orig_state.display_label()
                        );
                        external_changes.push(UndoExternalChangeItem {
                            kind: UndoExternalChangeKind::BranchRefMoved,
                            target: branch_ref.clone(),
                            expected_post_write_value: Some("不存在（Unborn）".to_string()),
                            actual_current_value: Some(live_orig_state.display_label()),
                            description: msg.clone(),
                        });
                        blocking_reason.get_or_insert(msg);
                    }
                }
                CapturedHeadState::Detached { .. } => {}
            }

            // R2-15 & R3-11：非 Unborn 切回需经 Git switch/checkout 检出受影响路径，提前检测当前与目标提交树中的外部过滤器冲突
            if !matches!(pre_head, CapturedHeadState::Unborn { .. }) {
                let co_paths: Vec<Vec<u8>> = affected_paths
                    .iter()
                    .map(|p| p.raw_path_bytes.clone())
                    .collect();
                check_and_record_external_filter_conflicts(
                    pctx,
                    &co_paths,
                    pre_head.oid().map(TargetAttributesSource::CommitTree),
                    &mut external_changes,
                    &mut blocking_reason,
                    &mut token_hasher,
                    cancel,
                )
                .await?;
            }

            // P0-01 & P1-13：对所有受影响路径、切后原脏路径及当前全部实时脏路径计算内容/类型/权限指纹并纳入令牌！
            let live_dirty_paths = list_dirty_tracked_worktree_paths_readonly(pctx, cancel).await?;
            let mut probe_union: BTreeSet<Vec<u8>> = BTreeSet::new();
            for p in affected_paths {
                probe_union.insert(p.raw_path_bytes.clone());
            }
            for p in post_dirty_fingerprints {
                probe_union.insert(p.raw_path_bytes.clone());
            }
            for p in &live_dirty_paths {
                probe_union.insert(p.clone());
            }

            let wt = pctx.worktree_root.clone();
            let union_vec: Vec<Vec<u8>> = probe_union.into_iter().collect();
            let probed_map: HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint> =
                tokio::task::spawn_blocking(move || -> Result<HashMap<_, _>, AppError> {
                    let mut map = HashMap::with_capacity(union_vec.len());
                    for raw in union_vec {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                        map.insert(raw, fp);
                    }
                    Ok(map)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!("检测切换分支工作区文件指纹失败: {err}"))
                })??;

            // 先将全部联合路径的精确指纹按确定性顺序写入 revalidation_token（彻底消除 M 文件内容改写令牌不变漏洞，P0-01）
            let mut sorted_keys: Vec<&Vec<u8>> = probed_map.keys().collect();
            sorted_keys.sort();
            for key in sorted_keys {
                if let Some(fp) = probed_map.get(key) {
                    token_hasher.update(b"co-file:");
                    token_hasher.update(key);
                    token_hasher.update(b"=");
                    token_hasher.update(fp.fingerprint_token().as_bytes());
                    token_hasher.update(b"\0");
                    live_worktree_fingerprints.insert(key.clone(), fp.clone());
                }
            }

            let mut reported_paths: BTreeSet<Vec<u8>> = BTreeSet::new();
            for item in affected_paths {
                let live_fp = probed_map
                    .get(&item.raw_path_bytes)
                    .cloned()
                    .unwrap_or(CapturedWorktreeEntryFingerprint::Missing);
                scope_items.push(UndoPreviewScopeItem {
                    kind: UndoScopeItemKind::WorktreeFile,
                    target: item.display_path.clone(),
                    restore_target_value: Some(if item.created_from_unborn {
                        "移除从 Unborn 分支检出创建的文件".to_string()
                    } else if item.existed_in_pre_tree {
                        "切回原分支对应文件版本".to_string()
                    } else {
                        "移除新分支独有文件".to_string()
                    }),
                    current_value: Some(live_fp.display_label()),
                    description: format!("受分支切换影响的工作区路径「{}」", item.display_path),
                });
                if item.post_fingerprint != live_fp {
                    compare_worktree_file_fingerprint(
                        &item.display_path,
                        &item.post_fingerprint,
                        &live_fp,
                        &mut external_changes,
                    );
                    reported_paths.insert(item.raw_path_bytes.clone());
                    external_worktree_targets_changed.push(item.raw_path_bytes.clone());
                }
                if live_fp.is_directory() && !item.post_fingerprint.is_directory() {
                    let msg = format!(
                        "受分支切换影响的路径「{}」当前已被目录占用，为防止误删目录内容已阻断切回，请先手动移走该目录",
                        item.display_path
                    );
                    blocking_reason.get_or_insert(msg);
                }
            }

            // 检测原本已处于脏态（M）的文件在切后或预览后内容/权限是否发生进一步外部修改（P0-01）
            for dirty_entry in post_dirty_fingerprints {
                if reported_paths.contains(&dirty_entry.raw_path_bytes) {
                    continue;
                }
                let live_fp = probed_map
                    .get(&dirty_entry.raw_path_bytes)
                    .cloned()
                    .unwrap_or(CapturedWorktreeEntryFingerprint::Missing);
                if dirty_entry.fingerprint != live_fp {
                    compare_worktree_file_fingerprint(
                        &dirty_entry.display_path,
                        &dirty_entry.fingerprint,
                        &live_fp,
                        &mut external_changes,
                    );
                    reported_paths.insert(dirty_entry.raw_path_bytes.clone());
                }
            }

            let (live_status_sha, live_changed_paths) =
                read_worktree_status_fingerprint_readonly(pctx, cancel).await?;
            token_hasher.update(b"wt-status:");
            token_hasher.update(live_status_sha.as_bytes());
            token_hasher.update(b"\0");
            if live_status_sha != *post_worktree_status_sha256 && reported_paths.is_empty() {
                let preview = if live_changed_paths.is_empty() {
                    "工作区状态已变化".to_string()
                } else {
                    live_changed_paths
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                external_changes.push(UndoExternalChangeItem {
                    kind: UndoExternalChangeKind::WorktreeFileModified,
                    target: "工作区".to_string(),
                    expected_post_write_value: Some(format!(
                        "#{}",
                        &post_worktree_status_sha256[..12.min(post_worktree_status_sha256.len())]
                    )),
                    actual_current_value: Some(preview.clone()),
                    description: format!(
                        "切换分支后检测到工作区存在外部文件变更（{preview}），切回时将保留无关本地修改，仅处理受分支差异影响的路径"
                    ),
                });
            }
        }
        UndoPayload::DeleteBranch {
            branch_name,
            full_ref,
            deleted_oid,
            pre_config_entries,
            post_config_entries,
        } => {
            let live_ref_state = read_exact_ref_state_readonly(pctx, full_ref, cancel).await?;
            let other_wt =
                find_other_worktree_using_branch_readonly(pctx, full_ref, cancel).await?;
            let live_config_entries =
                read_branch_local_config_section_readonly(pctx, branch_name, cancel).await?;
            let obj_exists =
                verify_commit_object_exists_readonly(pctx, deleted_oid, cancel).await?;

            token_hasher.update(b"del-ref:");
            token_hasher.update(full_ref.as_bytes());
            token_hasher.update(b"=");
            token_hasher.update(live_ref_state.fingerprint_token().as_bytes());
            token_hasher.update(b"|wt=");
            token_hasher.update(other_wt.as_deref().unwrap_or("none").as_bytes());
            token_hasher.update(b"|cfg=");
            token_hasher.update(encode_branch_config_fingerprint(&live_config_entries).as_bytes());
            token_hasher.update(b"\0");
            live_target_ref_state = Some(live_ref_state.clone());

            if !obj_exists {
                return Err(AppError::stale_state(
                    format!(
                        "被删分支「{branch_name}」原指向的提交 {} 已不在本地对象库中，无法恢复",
                        short_oid(deleted_oid)
                    ),
                    pctx.operation_id.clone(),
                    None,
                    None,
                ));
            }
            scope_items.push(UndoPreviewScopeItem {
                kind: UndoScopeItemKind::BranchRef,
                target: full_ref.clone(),
                restore_target_value: Some(format!("{branch_name} @ {}", short_oid(deleted_oid))),
                current_value: Some(live_ref_state.display_label()),
                description: format!(
                    "重建本地分支「{branch_name}」指向提交 {}",
                    short_oid(deleted_oid)
                ),
            });
            if !pre_config_entries.is_empty() {
                // R2-20：严格通过安全键白名单与含凭据 URL 脱敏输出预览，绝不明文回传敏感自定义配置或密码 URL
                let target_cfg_summary = pre_config_entries
                    .iter()
                    .map(CapturedBranchConfigEntry::sanitized_display_pair)
                    .collect::<Vec<_>>()
                    .join("; ");
                let cur_cfg_summary = if live_config_entries.is_empty() {
                    "无配置".to_string()
                } else {
                    live_config_entries
                        .iter()
                        .map(CapturedBranchConfigEntry::sanitized_display_pair)
                        .collect::<Vec<_>>()
                        .join("; ")
                };
                scope_items.push(UndoPreviewScopeItem {
                    kind: UndoScopeItemKind::BranchConfig,
                    target: format!("branch.{branch_name}"),
                    restore_target_value: Some(target_cfg_summary),
                    current_value: Some(cur_cfg_summary),
                    description: format!(
                        "恢复分支「{branch_name}」的完整本地配置节（共 {} 项）",
                        pre_config_entries.len()
                    ),
                });
            }

            if let Some(wt_path) = other_wt {
                let msg = format!(
                    "被删分支「{branch_name}」已被重建且当前正被其他工作树（{wt_path}）占用，禁止覆盖"
                );
                external_changes.push(UndoExternalChangeItem {
                    kind: UndoExternalChangeKind::BranchRefMoved,
                    target: full_ref.clone(),
                    expected_post_write_value: Some("已删除".to_string()),
                    actual_current_value: Some(format!("被工作树占用：{wt_path}")),
                    description: msg.clone(),
                });
                blocking_reason.get_or_insert(msg);
            } else if live_ref_state != ExactRefState::Missing {
                external_changes.push(UndoExternalChangeItem {
                    kind: UndoExternalChangeKind::BranchRefMoved,
                    target: full_ref.clone(),
                    expected_post_write_value: Some("已删除".to_string()),
                    actual_current_value: Some(live_ref_state.display_label()),
                    description: format!(
                        "本地分支「{branch_name}」在删除后又被外部重新创建（当前：{}）",
                        live_ref_state.display_label()
                    ),
                });
                if matches!(live_ref_state, ExactRefState::Symbolic(_)) {
                    blocking_reason.get_or_insert_with(|| {
                        format!("本地分支引用「{full_ref}」当前为符号引用，禁止直接覆盖")
                    });
                }
            }

            // P1-05 & R2-20：严格重验完整本地配置节是否被外部修改或新增，且所有返回给 IPC 的展示值均已脱敏
            if live_config_entries != *post_config_entries {
                live_branch_config_changed = true;
                let expected_label = if post_config_entries.is_empty() {
                    "已清空".to_string()
                } else {
                    post_config_entries
                        .iter()
                        .map(CapturedBranchConfigEntry::sanitized_display_pair)
                        .collect::<Vec<_>>()
                        .join("; ")
                };
                let actual_label = if live_config_entries.is_empty() {
                    "已清空".to_string()
                } else {
                    live_config_entries
                        .iter()
                        .map(CapturedBranchConfigEntry::sanitized_display_pair)
                        .collect::<Vec<_>>()
                        .join("; ")
                };
                external_changes.push(UndoExternalChangeItem {
                    kind: UndoExternalChangeKind::BranchRefMoved,
                    target: format!("branch.{branch_name}.*"),
                    expected_post_write_value: Some(expected_label),
                    actual_current_value: Some(actual_label),
                    description: format!(
                        "分支「{branch_name}」的本地配置节在删除后发生了外部变更，恢复原配置将覆盖这些外部配置"
                    ),
                });
            }
            live_branch_config_entries = live_config_entries;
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
            let _live_stash = evaluate_drop_stash_readonly(
                pctx,
                stash_oid,
                stash_message,
                *dropped_index,
                pre_stash_entries,
                post_stash_entries,
                *is_files_backend,
                pre_logs_bytes.as_deref(),
                post_logs_bytes.as_deref(),
                max_index_stdout_bytes,
                &mut scope_items,
                &mut external_changes,
                &mut blocking_reason,
                &mut token_hasher,
                cancel,
            )
            .await?;
        }
        UndoPayload::WorktreeFiles {
            post_head,
            post_index_sha256,
            files,
        } => {
            compare_head_and_index(
                post_head,
                &current_head,
                post_index_sha256,
                &current_index.sha256_hex,
                &mut external_changes,
            );

            let wt = pctx.worktree_root.clone();
            let raw_list: Vec<Vec<u8>> = files.iter().map(|f| f.raw_path_bytes.clone()).collect();
            // R2-06：对未跟踪目录内的全部子文件与子符号链接采集实时指纹并绑定令牌，供批量逐项恢复强核验
            let nested_children = collect_nested_dir_child_paths_from_items(files);
            let (probed_fps, nested_probed) =
                tokio::task::spawn_blocking(move || -> Result<_, AppError> {
                    let mut out = Vec::with_capacity(raw_list.len());
                    for raw in raw_list {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                        out.push((raw, fp));
                    }
                    let mut nested_out = Vec::with_capacity(nested_children.len());
                    for child_raw in nested_children {
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &child_raw)?;
                        nested_out.push((child_raw, fp));
                    }
                    Ok((out, nested_out))
                })
                .await
                .map_err(|err| AppError::internal_error(format!("检测工作区文件状态失败: {err}")))??;

            for (child_raw, child_fp) in nested_probed {
                token_hasher.update(b"wt-nested:");
                token_hasher.update(&child_raw);
                token_hasher.update(b"=");
                token_hasher.update(child_fp.fingerprint_token().as_bytes());
                token_hasher.update(b"\0");
                live_worktree_fingerprints.insert(child_raw, child_fp);
            }

            for (file_item, (raw, live_fp)) in files.iter().zip(probed_fps) {
                token_hasher.update(b"wt-file:");
                token_hasher.update(&raw);
                token_hasher.update(b"=");
                token_hasher.update(live_fp.fingerprint_token().as_bytes());
                token_hasher.update(b"\0");
                live_worktree_fingerprints.insert(raw.clone(), live_fp.clone());

                let kind_label = if file_item.is_tracked {
                    "已跟踪工作区路径"
                } else {
                    "未跟踪工作区路径"
                };
                let trash_hint = file_item
                    .trashed_path
                    .as_deref()
                    .map(|_| "（从内存备份无损写回原位）")
                    .unwrap_or("");
                scope_items.push(UndoPreviewScopeItem {
                    kind: UndoScopeItemKind::WorktreeFile,
                    target: file_item.display_path.clone(),
                    restore_target_value: Some(file_item.pre_state.display_label()),
                    current_value: Some(live_fp.display_label()),
                    description: format!(
                        "将{kind_label}「{}」恢复至丢弃前状态{trash_hint}",
                        file_item.display_path
                    ),
                });
                if file_item.post_fingerprint != live_fp {
                    compare_worktree_file_fingerprint(
                        &file_item.display_path,
                        &file_item.post_fingerprint,
                        &live_fp,
                        &mut external_changes,
                    );
                    external_worktree_targets_changed.push(raw.clone());
                }
                // P0-06：恢复为 Missing / RegularFile / Symlink 时，若当前目标已被目录占用，必须硬阻断并禁止静默删除目录
                let target_is_non_dir = !matches!(
                    file_item.pre_state,
                    CapturedWorktreeEntryState::UntrackedDirectory { .. }
                );
                if target_is_non_dir && live_fp.is_directory() {
                    let msg = format!(
                        "目标路径「{}」当前已被目录占用，为防止误删目录内无关文件已阻断文件恢复，请先手动移走该目录",
                        file_item.display_path
                    );
                    blocking_reason.get_or_insert(msg);
                }
            }
        }
    }

    token_hasher.update(b"block:");
    token_hasher.update(blocking_reason.as_deref().unwrap_or("none").as_bytes());
    token_hasher.update(b"\0");

    let revalidation_token = format!(
        "{UNDO_REVALIDATION_TOKEN_PREFIX}{}",
        token_hasher.finalize_hex()
    );
    let live_index_sha256 = current_index.sha256_hex.clone();
    Ok(UndoEvaluationResult {
        scope_items,
        external_changes,
        revalidation_token,
        blocking_reason,
        live_head: current_head,
        live_index_sha256,
        live_index: current_index,
        live_target_ref_state,
        live_worktree_fingerprints,
        external_worktree_targets_changed,
        live_branch_config_changed,
        live_branch_config_entries,
    })
}

/// 收集未跟踪目录备份中的全部嵌套子文件与子符号链接路径（用于 R2-06 逐项实时指纹核验）
fn collect_nested_dir_child_paths_from_items(
    items: &[super::types::CapturedFileUndoItem],
) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for item in items {
        if let CapturedWorktreeEntryState::UntrackedDirectory {
            files, symlinks, ..
        } = &item.pre_state
        {
            for f in files {
                out.push(f.raw_path_bytes.clone());
            }
            for s in symlinks {
                out.push(s.raw_path_bytes.clone());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn collect_nested_dir_child_paths_from_merge(
    affected_paths: &[super::types::MergeAffectedPath],
) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for item in affected_paths {
        if let MergePathRestorePlan::RestoreCapturedState {
            pre_state:
                CapturedWorktreeEntryState::UntrackedDirectory {
                    files, symlinks, ..
                },
            ..
        } = &item.plan
        {
            for f in files {
                out.push(f.raw_path_bytes.clone());
            }
            for s in symlinks {
                out.push(s.raw_path_bytes.clone());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 校验拟经 Git 检出恢复的工作区路径（含目标提交树/目标暂存区的 `.gitattributes`）是否命中活动外部过滤器（`smudge` / `filter.process` / Git LFS），命中即纳入令牌并硬阻断（R2-15 / R3-11）
async fn check_and_record_external_filter_conflicts(
    pctx: &UndoProbeContext,
    paths: &[Vec<u8>],
    target_attr_source: Option<TargetAttributesSource<'_>>,
    external_changes: &mut Vec<UndoExternalChangeItem>,
    blocking_reason: &mut Option<String>,
    token_hasher: &mut Sha256,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    let (conflicts, _) =
        detect_checkout_filter_conflicts_readonly(pctx, paths, target_attr_source, cancel).await?;
    token_hasher.update(b"ext-filters:");
    for (p, f) in &conflicts {
        token_hasher.update(p.as_bytes());
        token_hasher.update(b"=");
        token_hasher.update(f.as_bytes());
        token_hasher.update(b"\0");
    }
    if !conflicts.is_empty() {
        let preview = conflicts
            .iter()
            .take(5)
            .map(|(p, f)| format!("{p} (filter={f})"))
            .collect::<Vec<_>>()
            .join(", ");
        let msg = format!(
            "检测到受影响路径命中了外部内容过滤器（{preview}），为杜绝隐式远端网络访问并确保工作区内容准确，已阻断本地自动撤销"
        );
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::WorktreeFileModified,
            target: conflicts[0].0.clone(),
            expected_post_write_value: Some("无外部 smudge/process 过滤器".to_string()),
            actual_current_value: Some(preview),
            description: msg.clone(),
        });
        blocking_reason.get_or_insert(msg);
    }
    Ok(())
}

/// 独立重验实际将被改写的原目标分支引用（包含 OID、符号引用类型与跨工作树占用状态，P0-04）
async fn evaluate_target_branch_ref_independently(
    pctx: &UndoProbeContext,
    pre_head: &CapturedHeadState,
    post_head: &CapturedHeadState,
    scope_items: &mut Vec<UndoPreviewScopeItem>,
    external_changes: &mut Vec<UndoExternalChangeItem>,
    token_hasher: &mut Sha256,
    cancel: Option<&CancellationToken>,
) -> Result<(Option<ExactRefState>, Option<String>), AppError> {
    let Some(target_branch_ref) = pre_head.branch_ref() else {
        return Ok((None, None));
    };
    let live_ref_state = read_exact_ref_state_readonly(pctx, target_branch_ref, cancel).await?;
    let other_wt =
        find_other_worktree_using_branch_readonly(pctx, target_branch_ref, cancel).await?;
    token_hasher.update(b"target-ref:");
    token_hasher.update(target_branch_ref.as_bytes());
    token_hasher.update(b"=");
    token_hasher.update(live_ref_state.fingerprint_token().as_bytes());
    token_hasher.update(b"|wt=");
    token_hasher.update(other_wt.as_deref().unwrap_or("none").as_bytes());
    token_hasher.update(b"\0");

    let restore_target_label = match pre_head {
        CapturedHeadState::Unborn { .. } => "删除首个提交分支引用（回到 Unborn）".to_string(),
        CapturedHeadState::Branch {
            short_name, oid, ..
        } => format!("{short_name} @ {}", short_oid(oid)),
        CapturedHeadState::Detached { oid } => short_oid(oid).to_string(),
    };
    scope_items.push(UndoPreviewScopeItem {
        kind: UndoScopeItemKind::BranchRef,
        target: target_branch_ref.to_string(),
        restore_target_value: Some(restore_target_label),
        current_value: Some(live_ref_state.display_label()),
        description: format!("核验并恢复目标分支引用「{target_branch_ref}」"),
    });

    let mut block_reason = None;
    if let Some(wt_path) = other_wt {
        let msg = format!(
            "目标分支「{target_branch_ref}」当前正被其他工作树（{wt_path}）检出或占用，为防止静默覆盖其他工作树提交已拒绝撤销"
        );
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::BranchRefMoved,
            target: target_branch_ref.to_string(),
            expected_post_write_value: post_head.oid().map(|o| short_oid(o).to_string()),
            actual_current_value: Some(format!("被工作树占用：{wt_path}")),
            description: msg.clone(),
        });
        block_reason = Some(msg);
        return Ok((Some(live_ref_state), block_reason));
    }

    let expected_ref_state = match post_head {
        CapturedHeadState::Branch {
            branch_ref, oid, ..
        } if branch_ref == target_branch_ref => ExactRefState::Direct(oid.clone()),
        CapturedHeadState::Unborn { branch_ref } if branch_ref == target_branch_ref => {
            ExactRefState::Missing
        }
        _ => match post_head.oid() {
            Some(oid) => ExactRefState::Direct(oid.to_string()),
            None => ExactRefState::Missing,
        },
    };

    if live_ref_state != expected_ref_state {
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::BranchRefMoved,
            target: target_branch_ref.to_string(),
            expected_post_write_value: Some(expected_ref_state.display_label()),
            actual_current_value: Some(live_ref_state.display_label()),
            description: format!(
                "目标分支引用「{target_branch_ref}」在写后发生了外部变动：预期 {}，当前为 {}",
                expected_ref_state.display_label(),
                live_ref_state.display_label()
            ),
        });
        if matches!(live_ref_state, ExactRefState::Symbolic(_)) {
            block_reason = Some(format!(
                "目标分支引用「{target_branch_ref}」当前为符号引用，禁止直接覆盖"
            ));
        }
    }

    Ok((Some(live_ref_state), block_reason))
}

fn encode_branch_config_fingerprint(entries: &[CapturedBranchConfigEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"branch-cfg-v1\0");
    for entry in entries {
        hasher.update(entry.key.as_bytes());
        hasher.update(b"=");
        match &entry.value {
            Some(v) => {
                hasher.update(b"S:");
                hasher.update(v.as_bytes());
            }
            None => hasher.update(b"N"),
        }
        hasher.update(b"\0");
    }
    hasher.finalize_hex()
}

fn compare_head_and_index(
    expected_head: &CapturedHeadState,
    actual_head: &CapturedHeadState,
    expected_index_sha: &str,
    actual_index_sha: &str,
    external_changes: &mut Vec<UndoExternalChangeItem>,
) {
    if expected_head != actual_head {
        let kind = match (expected_head, actual_head) {
            (
                CapturedHeadState::Branch {
                    branch_ref: exp_ref,
                    ..
                },
                CapturedHeadState::Branch {
                    branch_ref: act_ref,
                    ..
                },
            ) if exp_ref == act_ref => UndoExternalChangeKind::BranchRefMoved,
            _ => UndoExternalChangeKind::HeadMoved,
        };
        let target = match actual_head {
            CapturedHeadState::Branch { branch_ref, .. }
                if kind == UndoExternalChangeKind::BranchRefMoved =>
            {
                branch_ref.clone()
            }
            _ => "HEAD".to_string(),
        };
        let already_same_target = external_changes
            .iter()
            .any(|item| item.kind == kind && item.target == target);
        if !already_same_target {
            external_changes.push(UndoExternalChangeItem {
                kind,
                target,
                expected_post_write_value: Some(expected_head.display_label()),
                actual_current_value: Some(actual_head.display_label()),
                description: format!(
                    "检测到 HEAD 或当前分支发生外部变更：预期 {}，当前为 {}",
                    expected_head.display_label(),
                    actual_head.display_label()
                ),
            });
        }
    }

    if expected_index_sha != actual_index_sha {
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::IndexModified,
            target: "暂存区（Index）".to_string(),
            expected_post_write_value: Some(format!(
                "#{}",
                &expected_index_sha[..12.min(expected_index_sha.len())]
            )),
            actual_current_value: Some(format!(
                "#{}",
                &actual_index_sha[..12.min(actual_index_sha.len())]
            )),
            description: "检测到暂存区（Index）在上次操作后发生了外部修改（含扩展标志变化）"
                .to_string(),
        });
    }
}

fn compare_worktree_file_fingerprint(
    display_path: &str,
    expected: &CapturedWorktreeEntryFingerprint,
    actual: &CapturedWorktreeEntryFingerprint,
    external_changes: &mut Vec<UndoExternalChangeItem>,
) {
    if expected == actual {
        return;
    }
    let kind = match (expected, actual) {
        (CapturedWorktreeEntryFingerprint::Missing, _) => {
            UndoExternalChangeKind::WorktreeFileCreated
        }
        (_, CapturedWorktreeEntryFingerprint::Missing) => {
            UndoExternalChangeKind::WorktreeFileDeleted
        }
        _ => UndoExternalChangeKind::WorktreeFileModified,
    };
    external_changes.push(UndoExternalChangeItem {
        kind,
        target: display_path.to_string(),
        expected_post_write_value: Some(expected.display_label()),
        actual_current_value: Some(actual.display_label()),
        description: format!(
            "工作区路径「{display_path}」在上次操作后发生了外部修改：预期 {}，当前为 {}",
            expected.display_label(),
            actual.display_label()
        ),
    });
}
