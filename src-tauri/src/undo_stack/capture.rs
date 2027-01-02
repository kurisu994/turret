//! 全部 d04 写操作的统一写前快照捕获与写后记录装配辅助（含 Wave 3A `LineDiscard` 预留钩子）
//!
//! 所有辅助均运行于单仓串行写队列内部：
//! - 写前捕获绝不修改仓库状态，并受单文件/单条内存字节预算保护；
//! - 若捕获或装配失败，一律保留清晰中文跳过说明并清空过期旧栈顶（绝不静默吞错或误展旧栈顶，P1-08）；
//! - 仅在写操作确认成功后于写锁内 `post_publish` 阶段提交到撤销栈（P2-04），写失败/取消绝不入栈。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::env_fix::CancellationToken;
use crate::git::cli_writer::collect_active_git_operation_markers;
use crate::git::reader;
use crate::ipc::{AppError, ResetMode, UndoActionKind};
use crate::repo_manager::{RepoHandle, WriteContext};

use super::checkout_plan::derive_expected_checkout_index_snapshot;
use super::fs_safe::{capture_worktree_entry_state_sync, probe_worktree_entry_fingerprint_sync};
use super::git_exec::{
    is_commit_ancestor_readonly, list_commit_tree_paths_readonly,
    list_dirty_tracked_worktree_paths_readonly, list_staged_diff_paths_readonly,
    list_tree_diff_paths_readonly, read_branch_local_config_section_readonly,
    read_commit_parents_readonly, read_commit_tree_entries_readonly, read_head_state_readonly,
    read_stash_entries_readonly, read_worktree_status_fingerprint_readonly, UndoProbeContext,
};
use super::index_io::{
    compute_index_entries_sha256, read_index_snapshot_readonly_bounded,
    DEFAULT_INDEX_STDOUT_LIMIT_BYTES,
};
use super::stash_restore::{
    read_optional_file_bounded_sync, verify_drop_stash_before_after_relation,
};
use super::types::{
    short_oid, CapturedBranchConfigEntry, CapturedFileUndoItem, CapturedHeadState,
    CapturedIndexEntry, CapturedIndexSnapshot, CapturedStashEntry,
    CapturedWorktreeEntryFingerprint, CapturedWorktreeEntryState, CheckoutAffectedPath,
    MergeAffectedPath, MergePathRestorePlan, MergeResolutionContext, UndoPayload, UndoRecord,
    WorktreePathFingerprintEntry,
};
use super::worktree_plan::{
    fold_case_insensitive_path_key, worktree_state_matches_live_fingerprint,
};

/// 写前撤销快照捕获结果：允许预算超限或暂不支持的无损特征安全降级跳过，绝不阻断正常正向 Git 写操作（R2-21）
pub(crate) enum CapturedPreStateOrSkip<T> {
    /// 成功捕获完整写前快照
    Captured(T),
    /// 因预算超限或不支持的无损恢复特征跳过本次撤销记录（正向 Git 写入正常执行，成功后清理过期栈顶并记录跳过说明）
    Skipped(String),
}

/// 判定写前撤销捕获错误是否属于可安全降级跳过的预算或不支持特征错误（用户取消绝不降级，R2-21）
pub(crate) fn is_undo_capture_skippable_error(err: &AppError) -> bool {
    if err.code == crate::ipc::AppErrorCode::Cancelled {
        return false;
    }
    let Some(reason) = err
        .details
        .as_ref()
        .and_then(|v| v.get("reason"))
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    matches!(
        reason,
        "undo_index_stdout_limit_exceeded"
            | "undo_capture_budget_exceeded"
            | "undo_snapshot_file_too_large"
            | "undo_snapshot_entry_too_large"
            | "undo_snapshot_repo_budget_exceeded"
            | "undo_unsupported_sparse_dir_index_entry"
            | "undo_unsupported_index_flags"
            | "undo_unsupported_nested_symbolic_head"
    )
}

/// 将单次写前捕获闭包包装为 `CapturedPreStateOrSkip`：遇到预算超限等错误降级为 `Skipped`，取消及其他错误如实向上传播（R2-21）
async fn capture_or_skip<T, Fut>(fut: Fut) -> Result<CapturedPreStateOrSkip<T>, AppError>
where
    Fut: std::future::Future<Output = Result<T, AppError>>,
{
    match fut.await {
        Ok(v) => Ok(CapturedPreStateOrSkip::Captured(v)),
        Err(err) if is_undo_capture_skippable_error(&err) => {
            Ok(CapturedPreStateOrSkip::Skipped(err.message))
        }
        Err(err) => Err(err),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn new_entry_id() -> String {
    format!("undo-{}", uuid::Uuid::new_v4())
}

fn make_probe_ctx(ctx: &WriteContext) -> UndoProbeContext {
    UndoProbeContext {
        worktree_root: ctx.worktree_root.clone(),
        git_dir: ctx.git_dir.clone(),
        common_dir: ctx.common_dir.clone(),
        env_state: ctx.env_state.clone(),
        extra_envs: ctx.git_env_overrides.clone(),
        operation_id: Some(ctx.operation_id.clone()),
    }
}

/// 依据撤销栈配置计算读取 Index 清单的有界 stdout 上限（P1-11）
pub(crate) fn index_stdout_budget_for_handle(handle: &RepoHandle) -> usize {
    let cfg = handle.undo_stack().config();
    cfg.max_entry_total_bytes
        .saturating_mul(4)
        .clamp(256 * 1024, DEFAULT_INDEX_STDOUT_LIMIT_BYTES)
}

fn build_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    action_kind: UndoActionKind,
    summary: String,
    payload: UndoPayload,
) -> UndoRecord {
    let entry_id = new_entry_id();
    let approx_bytes = UndoRecord::compute_exact_bytes(
        &entry_id,
        &ctx.repo_id,
        &ctx.git_dir,
        &ctx.worktree_root,
        &summary,
        &payload,
    );
    UndoRecord {
        entry_id,
        repo_id: ctx.repo_id.clone(),
        canonical_git_dir: ctx.git_dir.clone(),
        canonical_worktree_root: ctx.worktree_root.clone(),
        physical_identity: handle.physical_identity(),
        action_kind,
        summary,
        created_at_ms: now_unix_ms(),
        payload,
        approx_bytes,
    }
}

/// 将装配好的撤销记录或跳过/装配失败原因提交到仓库撤销栈（仅应在写操作确认成功后于写锁内调用，P1-08 / P2-04）
pub(crate) fn commit_captured_undo_outcome(
    handle: &RepoHandle,
    outcome: Result<Option<UndoRecord>, String>,
) {
    match outcome {
        Ok(Some(record)) => {
            let _ = handle.undo_stack().push_record(record);
        }
        Ok(None) => {}
        Err(skipped_reason) => {
            handle.undo_stack().record_skipped_reason(
                handle.git_dir(),
                handle.physical_identity(),
                skipped_reason,
            );
        }
    }
}

/// 将 `finalize_*` 的 `Result<Result<Option<UndoRecord>, String>, AppError>` 统一转为可提交结局，绝不静默丢弃错误（P1-08）
pub(crate) fn flatten_finalize_outcome(
    op_label: &str,
    res: Result<Result<Option<UndoRecord>, String>, AppError>,
) -> Result<Option<UndoRecord>, String> {
    match res {
        Ok(inner) => inner,
        Err(err) => Err(format!(
            "{op_label}已成功完成，但装配撤销快照失败：{}",
            err.message
        )),
    }
}

fn read_optional_git_meta_file_bounded(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, AppError> {
    // R2-14：严格有界流式读取（最多读取 max_bytes + 1 字节即中止），杜绝先完整读入再检查上限
    read_optional_file_bounded_sync(path, max_bytes, &format!("仓库操作上下文文件 '{}'", path.display()))
}

// ============================================================================
// 1. Commit & Amend（含 root commit、冲突解决提交与 post-commit Hook 检测，P0-07 / P0-08 / P1-02 / P1-04）
// ============================================================================

/// Commit / Amend 写前状态快照
pub(crate) struct CommitUndoPreState {
    pub(crate) pre_head: CapturedHeadState,
    pub(crate) pre_index: CapturedIndexSnapshot,
    pub(crate) amend: bool,
    pub(crate) subject: String,
    pub(crate) merge_resolution: Option<MergeResolutionContext>,
    pub(crate) unsupported_reason: Option<String>,
}

/// 在 `git commit` / `git commit --amend` 最终前置复核之前捕获 HEAD（含 Unborn）、完整权威 Index 与合并解决上下文；
/// 若撤销快照预算超限则安全降级为 `Skipped`，绝不阻断正常的正向提交（P1-02 / P1-04 / R2-21）
pub(crate) async fn capture_commit_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    amend: bool,
    subject: &str,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedPreStateOrSkip<CommitUndoPreState>, AppError> {
    capture_or_skip(async {
        let pctx = make_probe_ctx(ctx);
        let pre_head = read_head_state_readonly(&pctx, cancel).await?;
        let max_idx = index_stdout_budget_for_handle(handle);
        let pre_index =
            read_index_snapshot_readonly_bounded(&pctx, None, max_idx, cancel).await?;

        // P1-04：检测写前是否处于合并冲突解决收尾态或其他活动操作态
        let git_dir = ctx.git_dir.clone();
        let max_entry_bytes = handle.undo_stack().config().max_entry_total_bytes;
        let (merge_resolution, unsupported_reason) = tokio::task::spawn_blocking(
            move || -> Result<(Option<MergeResolutionContext>, Option<String>), AppError> {
                let markers = collect_active_git_operation_markers(&git_dir);
                if markers.is_empty() {
                    return Ok((None, None));
                }
                let has_other_active = markers
                    .iter()
                    .any(|&m| !matches!(m, "MERGE_HEAD" | "MERGE_MODE" | "MERGE_MSG"));
                if has_other_active {
                    return Ok((
                        None,
                        Some(format!(
                            "本次提交属于进行中仓库操作（{}）的收尾提交，暂不支持通用撤销",
                            markers.join(", ")
                        )),
                    ));
                }
                let merge_head = read_optional_git_meta_file_bounded(
                    &git_dir.join("MERGE_HEAD"),
                    max_entry_bytes.min(1024 * 1024),
                )?;
                if let Some(merge_head_bytes) = merge_head {
                    let merge_mode_bytes = read_optional_git_meta_file_bounded(
                        &git_dir.join("MERGE_MODE"),
                        max_entry_bytes.min(1024 * 1024),
                    )?;
                    let merge_msg_bytes = read_optional_git_meta_file_bounded(
                        &git_dir.join("MERGE_MSG"),
                        max_entry_bytes.min(1024 * 1024),
                    )?;
                    Ok((
                        Some(MergeResolutionContext {
                            merge_head_bytes,
                            merge_mode_bytes,
                            merge_msg_bytes,
                        }),
                        None,
                    ))
                } else {
                    Ok((None, None))
                }
            },
        )
        .await
        .map_err(|err| AppError::internal_error(format!("采集提交合并上下文任务失败: {err}")))??;

        Ok(CommitUndoPreState {
            pre_head,
            pre_index,
            amend,
            subject: subject.trim().to_string(),
            merge_resolution,
            unsupported_reason,
        })
    })
    .await
}

/// 在 `git commit` / `git commit --amend` 确认创建 `verified_created_oid` 后装配撤销记录：
/// - 严格锚定本次创建提交 OID（绝不吸收 post-commit Hook 追加提交，P0-08）；
/// - 严格基于 `created_oid^{tree}` 与允许保留的 Index 语义标志计算预期写后 `post_index_sha256`（检出 post-commit Hook 额外暂存，R2-09）
pub(crate) async fn finalize_commit_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre_or_skip: CapturedPreStateOrSkip<CommitUndoPreState>,
    verified_created_oid: &str,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let pre = match pre_or_skip {
        CapturedPreStateOrSkip::Captured(p) => p,
        CapturedPreStateOrSkip::Skipped(reason) => return Ok(Err(reason)),
    };
    if let Some(reason) = pre.unsupported_reason {
        return Ok(Err(reason));
    }

    let pctx = make_probe_ctx(ctx);
    let created_oid = verified_created_oid.to_ascii_lowercase();

    // P0-08：校验本次创建提交的父提交链路与预期仅前进 1 步（或 Amend 替换 1 步）一致
    let created_parents = read_commit_parents_readonly(&pctx, &created_oid, None).await?;
    if !pre.amend {
        match pre.pre_head.oid() {
            Some(prev_oid) => {
                if created_parents.first().map(String::as_str) != Some(prev_oid) {
                    return Ok(Err(format!(
                        "提交后父提交链路与预期不一致（新提交 {} 的第一父提交并非原 HEAD {}），已跳过撤销记录以避免误回退",
                        short_oid(&created_oid),
                        short_oid(prev_oid)
                    )));
                }
            }
            None => {
                if !created_parents.is_empty() {
                    return Ok(Err(format!(
                        "首个提交 {} 意外包含父提交，已跳过撤销记录以避免误删分支",
                        short_oid(&created_oid)
                    )));
                }
            }
        }
    }

    // 严格基于 `pre.pre_head` 与本次确认创建的 `created_oid` 构造预期写后 HEAD（绝不采用 post-commit Hook 移动后的 HEAD，P0-08）
    let expected_post_head = match &pre.pre_head {
        CapturedHeadState::Unborn { branch_ref } => {
            let short_name = branch_ref
                .strip_prefix("refs/heads/")
                .unwrap_or(branch_ref)
                .to_string();
            CapturedHeadState::Branch {
                branch_ref: branch_ref.clone(),
                short_name,
                oid: created_oid.clone(),
            }
        }
        CapturedHeadState::Branch {
            branch_ref,
            short_name,
            ..
        } => CapturedHeadState::Branch {
            branch_ref: branch_ref.clone(),
            short_name: short_name.clone(),
            oid: created_oid.clone(),
        },
        CapturedHeadState::Detached { .. } => CapturedHeadState::Detached {
            oid: created_oid.clone(),
        },
    };

    // 实时检查写后瞬间 HEAD 是否已被 post-commit Hook 追加额外提交或移动（P0-08）
    let live_head = read_head_state_readonly(&pctx, None).await?;
    let hook_drifted_head = if live_head != expected_post_head {
        Some(live_head)
    } else {
        None
    };

    // R2-09：基于已确认的 `created_oid^{tree}` 与写前允许保留的扩展标志/ITA 语义构造预期写后 Index，
    // 绝不将 `post-commit` Hook 额外暂存的内容当作正常写后基线！
    let max_idx = index_stdout_budget_for_handle(handle);
    let tree_entries = read_commit_tree_entries_readonly(&pctx, &created_oid, max_idx, None).await?;
    let pre_flags_by_path: HashMap<&[u8], u32> = pre
        .pre_index
        .entries
        .iter()
        .filter(|e| e.stage == 0 && !e.is_intent_to_add())
        .map(|e| (e.raw_path.as_slice(), e.semantic_flags))
        .collect();
    let mut expected_post_entries: Vec<CapturedIndexEntry> =
        Vec::with_capacity(tree_entries.len().saturating_add(4));
    let mut tree_path_set: HashSet<Vec<u8>> = HashSet::with_capacity(tree_entries.len());
    for (raw_path, mode, blob_oid) in tree_entries {
        let semantic_flags = pre_flags_by_path
            .get(raw_path.as_slice())
            .copied()
            .unwrap_or(0);
        tree_path_set.insert(raw_path.clone());
        expected_post_entries.push(CapturedIndexEntry {
            raw_path,
            stage: 0,
            mode,
            blob_oid,
            semantic_flags,
        });
    }
    // 保留提交前未进入提交树的 `intent-to-add` 占位条目
    for pre_e in &pre.pre_index.entries {
        if pre_e.is_intent_to_add() && !tree_path_set.contains(&pre_e.raw_path) {
            expected_post_entries.push(pre_e.clone());
        }
    }
    expected_post_entries.sort_by(|a, b| {
        a.raw_path
            .cmp(&b.raw_path)
            .then_with(|| a.stage.cmp(&b.stage))
    });
    let expected_post_index_sha256 = compute_index_entries_sha256(&expected_post_entries);
    let live_post_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, None).await?;
    let hook_drifted_index = live_post_index.sha256_hex != expected_post_index_sha256;

    let action_kind = if pre.amend {
        UndoActionKind::Amend
    } else {
        UndoActionKind::Commit
    };
    let summary = if pre.amend {
        format!("修正提交「{}」", pre.subject)
    } else if pre.merge_resolution.is_some() {
        format!("提交合并冲突解决「{}」", pre.subject)
    } else {
        format!("提交「{}」", pre.subject)
    };

    Ok(Ok(Some(build_record(
        handle,
        ctx,
        action_kind,
        summary,
        UndoPayload::CommitOrAmend {
            pre_head: pre.pre_head,
            pre_index: pre.pre_index,
            post_head: expected_post_head,
            post_index_sha256: expected_post_index_sha256,
            hook_drifted_head,
            hook_drifted_index,
            merge_resolution: pre.merge_resolution,
        },
    ))))
}

// ============================================================================
// 2. Merge（保护合并前既有工作区本地改动，区分已完成合并与活动冲突态，P0-02 / P1-04 / P1-08）
// ============================================================================

/// Merge 写前状态快照（携带冻结的 `resolved_source_oid` 与 `no_fast_forward` 供写后归属校验，R2-10）
pub(crate) struct MergeUndoPreState {
    pub(crate) source_ref: String,
    pub(crate) resolved_source_oid: String,
    pub(crate) no_fast_forward: bool,
    pub(crate) pre_head: CapturedHeadState,
    pub(crate) pre_index: CapturedIndexSnapshot,
    /// 写前已存在本地修改（相对 Index 或相对 HEAD 暂存）的路径精确备份与指纹；超限时保存跳过原因
    pub(crate) pre_dirty_worktree:
        Result<HashMap<Vec<u8>, (CapturedWorktreeEntryState, CapturedWorktreeEntryFingerprint)>, String>,
}

/// 在 `git merge` 写前捕获当前 HEAD、权威 Index 以及所有已有本地工作区/暂存改动的精确备份（预算超限降级跳过，不阻断正常合并，P0-02 / R2-10 / R2-21）
pub(crate) async fn capture_merge_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    source_ref: &str,
    resolved_source_oid: &str,
    no_fast_forward: bool,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedPreStateOrSkip<MergeUndoPreState>, AppError> {
    capture_or_skip(async {
        let pctx = make_probe_ctx(ctx);
        let pre_head = read_head_state_readonly(&pctx, cancel).await?;
        let max_idx = index_stdout_budget_for_handle(handle);
        let pre_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, cancel).await?;

        let mut candidate_dirty = BTreeSet::new();
        for p in list_dirty_tracked_worktree_paths_readonly(&pctx, cancel).await? {
            candidate_dirty.insert(p);
        }
        if let Some(head_oid) = pre_head.oid() {
            for p in list_staged_diff_paths_readonly(&pctx, head_oid, cancel).await? {
                candidate_dirty.insert(p);
            }
        }

        // 过滤 160000 gitlink，避免把子模块当目录递归备份
        let gitlink_paths: HashSet<Vec<u8>> = pre_index
            .entries
            .iter()
            .filter(|e| e.is_gitlink())
            .map(|e| e.raw_path.clone())
            .collect();
        let dirty_vec: Vec<Vec<u8>> = candidate_dirty
            .into_iter()
            .filter(|p| !gitlink_paths.contains(p))
            .collect();

        let pre_dirty_worktree = if dirty_vec.is_empty() {
            Ok(HashMap::new())
        } else {
            let wt = ctx.worktree_root.clone();
            let store = std::sync::Arc::clone(handle.undo_stack());
            let mut acc = pre_index.exact_bytes();
            tokio::task::spawn_blocking(
                move || -> Result<
                    HashMap<Vec<u8>, (CapturedWorktreeEntryState, CapturedWorktreeEntryFingerprint)>,
                    String,
                > {
                    let mut map = HashMap::with_capacity(dirty_vec.len());
                    for raw in dirty_vec {
                        let disp = String::from_utf8_lossy(&raw).into_owned();
                        let state = match capture_worktree_entry_state_sync(
                            &wt, &raw, &disp, &store, &mut acc,
                        ) {
                            Ok(s) => s,
                            Err(err) => return Err(err.message),
                        };
                        let fp = match probe_worktree_entry_fingerprint_sync(&wt, &raw) {
                            Ok(f) => f,
                            Err(err) => return Err(err.message),
                        };
                        map.insert(raw, (state, fp));
                    }
                    Ok(map)
                },
            )
            .await
            .map_err(|err| AppError::internal_error(format!("捕获合并前本地改动失败: {err}")))?
        };

        Ok(MergeUndoPreState {
            source_ref: source_ref.to_string(),
            resolved_source_oid: resolved_source_oid.to_ascii_lowercase(),
            no_fast_forward,
            pre_head,
            pre_index,
            pre_dirty_worktree,
        })
    })
    .await
}

/// 在 `git merge` 无冲突成功后严格校验写后 HEAD 归属（FF 等于冻结源 OID 或双亲 Merge Commit）、暂存区与受影响路径归属（R2-10），
/// 无法确认归属（如 `post-merge` Hook 追加额外提交或改写新增文件）时阻断入栈
pub(crate) async fn finalize_merge_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre_or_skip: CapturedPreStateOrSkip<MergeUndoPreState>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let pre = match pre_or_skip {
        CapturedPreStateOrSkip::Captured(p) => p,
        CapturedPreStateOrSkip::Skipped(reason) => return Ok(Err(reason)),
    };
    // P1-04：再次确认写后无残余 MERGE_HEAD 等活动合并标记（仅对已完成合并记录撤销）
    let active_markers = collect_active_git_operation_markers(&ctx.git_dir);
    if !active_markers.is_empty() {
        return Ok(Err(format!(
            "合并后仍存在活动操作状态（{}），不记录为已完成合并的撤销项",
            active_markers.join(", ")
        )));
    }

    let mut pre_dirty_map = match pre.pre_dirty_worktree {
        Ok(m) => m,
        Err(reason) => return Ok(Err(reason)),
    };
    let pre_dirty_keys: HashSet<Vec<u8>> = pre_dirty_map.keys().cloned().collect();

    let pctx = make_probe_ctx(ctx);
    let post_head = read_head_state_readonly(&pctx, None).await?;
    let max_idx = index_stdout_budget_for_handle(handle);
    let post_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, None).await?;
    if post_head == pre.pre_head && post_index.sha256_hex == pre.pre_index.sha256_hex {
        return Ok(Ok(None));
    }

    // R2-10：核对写后 HEAD 与冻结的 `resolved_source_oid` 严格归属（杜绝 post-merge Hook 追加提交被误纳入撤销范围）
    if post_head.branch_ref() != pre.pre_head.branch_ref() {
        return Ok(Err(format!(
            "合并完成后检测到当前分支从 {} 漂移至 {}（可能由 post-merge Hook 切换），为保护额外改动已跳过本次撤销记录",
            pre.pre_head.display_label(),
            post_head.display_label()
        )));
    }
    let (Some(old_oid), Some(new_oid)) = (pre.pre_head.oid(), post_head.oid()) else {
        return Ok(Err(
            "合并前后 HEAD 缺少有效提交 OID，无法验证写后结果归属，已跳过本次撤销记录".to_string(),
        ));
    };
    if new_oid == old_oid {
        return Ok(Err(
            "合并完成后 HEAD 未前进但暂存区发生变化（可能由外部 Hook 改动），已跳过本次撤销记录"
                .to_string(),
        ));
    }
    if new_oid == pre.resolved_source_oid {
        if pre.no_fast_forward {
            return Ok(Err(
                "已指定 --no-ff 但合并后 HEAD 直接等于源提交 OID，与预期不符，已跳过本次撤销记录"
                    .to_string(),
            ));
        }
        let is_anc = is_commit_ancestor_readonly(&pctx, old_oid, new_oid, None).await?;
        if !is_anc {
            return Ok(Err(
                "快进合并后的提交与原 HEAD 不存在祖先关系，无法确认归属，已跳过本次撤销记录"
                    .to_string(),
            ));
        }
    } else {
        let parents = read_commit_parents_readonly(&pctx, new_oid, None).await?;
        let expected_parents = vec![old_oid.to_string(), pre.resolved_source_oid.clone()];
        if parents != expected_parents {
            return Ok(Err(format!(
                "合并完成后检测到 HEAD 指向非预期的提交 {}（如 post-merge Hook 追加了额外提交），为防止误回退额外提交已阻断本次撤销记录",
                short_oid(new_oid)
            )));
        }
    }

    // R2-10 & R3-05（路径二）：逐条目精确比对写前与写后 Index 相对提交树的差异，
    // 绝不因路径写前有未暂存改动就放行 post-merge Hook 在该路径上新增的暂存版本！
    let old_tree_entries = read_commit_tree_entries_readonly(&pctx, old_oid, max_idx, None).await?;
    let new_tree_entries = read_commit_tree_entries_readonly(&pctx, new_oid, max_idx, None).await?;
    let old_tree_map: BTreeMap<&[u8], (u32, &str)> = old_tree_entries
        .iter()
        .map(|(p, m, oid)| (p.as_slice(), (*m, oid.as_str())))
        .collect();
    let new_tree_map: BTreeMap<&[u8], (u32, &str)> = new_tree_entries
        .iter()
        .map(|(p, m, oid)| (p.as_slice(), (*m, oid.as_str())))
        .collect();
    let pre_idx_map: BTreeMap<&[u8], &CapturedIndexEntry> = pre
        .pre_index
        .entries
        .iter()
        .filter(|e| e.stage == 0)
        .map(|e| (e.raw_path.as_slice(), e))
        .collect();
    let post_idx_map: BTreeMap<&[u8], &CapturedIndexEntry> = post_index
        .entries
        .iter()
        .filter(|e| e.stage == 0)
        .map(|e| (e.raw_path.as_slice(), e))
        .collect();

    if post_index.entries.iter().any(|e| e.stage != 0) {
        return Ok(Err(
            "合并完成后检测到暂存区存在未合并冲突条目，已跳过本次撤销记录".to_string(),
        ));
    }

    let mut all_post_idx_paths: BTreeSet<&[u8]> = BTreeSet::new();
    for &p in post_idx_map.keys() {
        all_post_idx_paths.insert(p);
    }
    for &p in new_tree_map.keys() {
        all_post_idx_paths.insert(p);
    }
    for path in all_post_idx_paths {
        let post_e = post_idx_map.get(path).copied();
        let new_t = new_tree_map.get(path).copied();
        let matches_new_tree = match (post_e, new_t) {
            (Some(pe), Some((nm, no))) => {
                !pe.is_intent_to_add() && pe.mode == nm && pe.blob_oid == no
            }
            (None, None) => true,
            _ => false,
        };
        if !matches_new_tree {
            let old_t = old_tree_map.get(path).copied();
            let pre_e = pre_idx_map.get(path).copied();
            // 仅当两棵提交树在该路径上一致且写后 Index 条目与写前 Index 条目逐字段完全相等时，
            // 才属于合并前原本就存在的合法暂存改动；任何 Hook 新增暂存（含原脏路径新增暂存）一律阻断！
            let preserved_exact_pre_staged = old_t == new_t && pre_e == post_e;
            if !preserved_exact_pre_staged {
                return Ok(Err(format!(
                    "合并完成后检测到暂存区路径「{}」存在额外暂存变更（可能由 post-merge Hook 暂存，含原未暂存文件被额外暂存），为保护这些暂存版本已阻断本次撤销记录",
                    String::from_utf8_lossy(path)
                )));
            }
        }
    }

    // 预计算新提交树的合法目录前缀集合与大小写折叠索引（供 R3-05 路径一识别合法文件→目录转换与 R3-19 合法大小写重命名）
    let mut new_tree_dir_prefixes: HashSet<Vec<u8>> = HashSet::new();
    let mut new_tree_folded_paths: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
    for (p, _, _) in &new_tree_entries {
        let mut idx = 0usize;
        while let Some(slash) = p[idx..].iter().position(|&b| b == b'/') {
            let end = idx + slash;
            new_tree_dir_prefixes.insert(p[..end].to_vec());
            idx = end + 1;
        }
        new_tree_folded_paths
            .entry(fold_case_insensitive_path_key(p))
            .or_default()
            .push(p.clone());
    }

    let mut affected_paths = Vec::new();
    let pre_gitlinks: HashSet<&[u8]> = pre
        .pre_index
        .entries
        .iter()
        .filter(|e| e.is_gitlink())
        .map(|e| e.raw_path.as_slice())
        .collect();
    let post_gitlinks: HashSet<&[u8]> = post_index
        .entries
        .iter()
        .filter(|e| e.is_gitlink())
        .map(|e| e.raw_path.as_slice())
        .collect();

    // R2-10：采集写后相对 post_index 已脏的已跟踪路径，用于识破 post-merge Hook 改写合并新增/更新的文件
    let post_dirty_wt_set: HashSet<Vec<u8>> =
        list_dirty_tracked_worktree_paths_readonly(&pctx, None)
            .await?
            .into_iter()
            .filter(|p| !post_gitlinks.contains(p.as_slice()))
            .collect();

    let raw_diff_paths = list_tree_diff_paths_readonly(&pctx, old_oid, new_oid, None).await?;
    let mut diff_paths = Vec::with_capacity(raw_diff_paths.len());
    for (raw_path, existed_in_pre_tree, exists_in_new_tree) in raw_diff_paths {
        let in_pre_gl = pre_gitlinks.contains(raw_path.as_slice());
        let in_post_gl = post_gitlinks.contains(raw_path.as_slice());
        if in_pre_gl || in_post_gl {
            if in_pre_gl != in_post_gl {
                return Ok(Err(format!(
                    "合并涉及子模块「{}」的增删或类型转换，为保护子模块工作区已跳过自动撤销记录",
                    String::from_utf8_lossy(&raw_path)
                )));
            }
            continue;
        }
        // R2-10 & R3-05：原本干净且受合并影响的路径若写后相对新提交已脏，立即阻断；
        // 原脏路径（位于 pre_dirty_keys 中）绝不豁免，将在下方逐项核对写前/写后指纹与目标树归属！
        if !pre_dirty_keys.contains(&raw_path) && post_dirty_wt_set.contains(&raw_path) {
            return Ok(Err(format!(
                "合并完成后检测到受影响路径「{}」存在额外工作区修改（可能由 post-merge Hook 改写），为保护这些修改已阻断本次撤销记录",
                String::from_utf8_lossy(&raw_path)
            )));
        }
        diff_paths.push((raw_path, existed_in_pre_tree, exists_in_new_tree));
    }
    type ProbedMergeDiffRow = (Vec<u8>, bool, bool, CapturedWorktreeEntryFingerprint, bool);
    let wt = ctx.worktree_root.clone();
    let probed = tokio::task::spawn_blocking(
        move || -> Result<(Vec<ProbedMergeDiffRow>, bool), AppError> {
            let case_sensitive = crate::platform::is_dir_case_sensitive(&wt);
            let mut out = Vec::with_capacity(diff_paths.len());
            for (raw_path, existed_in_pre_tree, exists_in_new_tree) in diff_paths {
                let post_fp = probe_worktree_entry_fingerprint_sync(&wt, &raw_path)?;
                // R3-05（路径一）& R3-19：若某路径在合并新树中已删除但磁盘上非 Missing，
                // 核查其是否属于大小写不敏感卷上与新树中重命名路径共享同一物理节点的合法别名
                let is_valid_case_rename_alias = if !exists_in_new_tree
                    && !case_sensitive
                    && !matches!(post_fp, CapturedWorktreeEntryFingerprint::Missing)
                {
                    let folded = fold_case_insensitive_path_key(&raw_path);
                    new_tree_folded_paths.get(&folded).is_some_and(|cands| {
                        let Ok(rel_a) = crate::platform::path_buf_from_raw_bytes(&raw_path) else {
                            return false;
                        };
                        let Ok(id_a) = crate::platform::symlink_file_identity(&wt.join(rel_a))
                        else {
                            return false;
                        };
                        cands.iter().any(|cand| {
                            cand != &raw_path
                                && crate::platform::path_buf_from_raw_bytes(cand)
                                    .ok()
                                    .and_then(|rel_b| {
                                        crate::platform::symlink_file_identity(&wt.join(rel_b)).ok()
                                    })
                                    .is_some_and(|id_b| id_b == id_a)
                        })
                    })
                } else {
                    false
                };
                out.push((
                    raw_path,
                    existed_in_pre_tree,
                    exists_in_new_tree,
                    post_fp,
                    is_valid_case_rename_alias,
                ));
            }
            Ok((out, case_sensitive))
        },
    )
    .await
    .map_err(|err| AppError::internal_error(format!("采集混合合并后文件指纹失败: {err}")))??;

    for (raw_path, existed_in_pre_tree, exists_in_new_tree, post_fp, is_valid_case_rename_alias) in
        probed.0
    {
        let display_path = String::from_utf8_lossy(&raw_path).into_owned();
        // R3-05（路径一）：合并从树中删除的路径（existed_in_pre_tree && !exists_in_new_tree）写后应为 Missing，
        // 除非属于合法的文件→目录类型转换（新树下存在以其为前缀的子路径且为目录）、大小写不敏感卷同物理节点重命名，
        // 或合并前本就存在的本地脏文件被原样保留；若被 post-merge Hook 重建为未跟踪文件必须阻断入栈！
        if existed_in_pre_tree && !exists_in_new_tree {
            let allowed_dir_replacement =
                post_fp.is_directory() && new_tree_dir_prefixes.contains(&raw_path);
            let preserved_pre_dirty = pre_dirty_map
                .get(&raw_path)
                .is_some_and(|(_, pre_fp)| pre_fp == &post_fp);
            if !matches!(post_fp, CapturedWorktreeEntryFingerprint::Missing)
                && !allowed_dir_replacement
                && !is_valid_case_rename_alias
                && !preserved_pre_dirty
            {
                return Ok(Err(format!(
                    "合并删除的路径「{display_path}」在写后工作区仍存在内容（{}，可能由 post-merge Hook 重建为未跟踪文件），为防止撤销时静默覆盖该文件已阻断本次撤销记录",
                    post_fp.display_label()
                )));
            }
        }

        let plan = if let Some((pre_state, pre_fp)) = pre_dirty_map.remove(&raw_path) {
            if pre_fp == post_fp {
                // P0-02：合并前已有本地工作区改动且快进合并完整保留了它 -> 撤销时绝不覆盖工作区！
                MergePathRestorePlan::PreservePreExistingWorktree {
                    post_fingerprint: post_fp,
                }
            } else {
                // R3-05：原脏路径写后工作区与写前不一致时，不得因原路径本就为脏而豁免归属核验！
                // 若该路径存在于新树中，且写后工作区仍相对新树为脏、带跳过 diff 标志、或写前 Index 已等于新树（Git 双树合并
                // `keep_entry` 语义不会改动工作区），说明修改来自 post-merge Hook 等外部来源，必须跳过本次撤销记录防覆写！
                if exists_in_new_tree {
                    let post_idx_has_semantic_flags = post_idx_map
                        .get(raw_path.as_slice())
                        .is_some_and(|e| e.semantic_flags != 0);
                    let pre_idx_already_matched_new_tree = match (
                        pre_idx_map.get(raw_path.as_slice()).copied(),
                        new_tree_map.get(raw_path.as_slice()).copied(),
                    ) {
                        (Some(pe), Some((nm, no))) => {
                            !pe.is_intent_to_add() && pe.mode == nm && pe.blob_oid == no
                        }
                        _ => false,
                    };
                    if post_dirty_wt_set.contains(&raw_path)
                        || post_idx_has_semantic_flags
                        || pre_idx_already_matched_new_tree
                    {
                        return Ok(Err(format!(
                            "合并完成后检测到原脏路径「{display_path}」在写后工作区存在无法归属的额外修改（可能由 post-merge Hook 改写），为防止撤销时覆盖最新工作区内容已阻断本次撤销记录"
                        )));
                    }
                }
                // 合并改动了原先已脏的路径 -> 撤销时恢复合并前精确备份
                MergePathRestorePlan::RestoreCapturedState {
                    pre_state,
                    post_fingerprint: post_fp,
                }
            }
        } else if existed_in_pre_tree {
            MergePathRestorePlan::RestoreFromPreTree {
                post_fingerprint: post_fp,
            }
        } else {
            MergePathRestorePlan::RemoveAddedPath {
                post_fingerprint: post_fp,
            }
        };
        affected_paths.push(MergeAffectedPath {
            raw_path_bytes: raw_path,
            display_path,
            plan,
        });
    }

    let summary = format!("合并分支「{}」", pre.source_ref);
    Ok(Ok(Some(build_record(
        handle,
        ctx,
        UndoActionKind::Merge,
        summary,
        UndoPayload::Merge {
            source_ref: pre.source_ref,
            pre_head: pre.pre_head,
            pre_index: pre.pre_index,
            post_head,
            post_index_sha256: post_index.sha256_hex,
            affected_paths,
        },
    ))))
}

// ============================================================================
// 3. Reset (Soft / Mixed / Hard，严格识别并保护 160000 gitlink，P1-08 / P1-09)
// ============================================================================

/// Reset 写前状态快照（Hard 模式额外捕获非 gitlink 工作区未暂存 tracked 修改/删除）
pub(crate) struct ResetUndoPreState {
    pub(crate) mode: ResetMode,
    pub(crate) target_oid: String,
    pub(crate) pre_head: CapturedHeadState,
    pub(crate) pre_index: CapturedIndexSnapshot,
    pub(crate) dirty_worktree_capture: Result<Vec<CapturedFileUndoItem>, String>,
}

/// 在 `git reset` 写前捕获 HEAD、权威 Index 及 Hard 模式下的非 gitlink 工作区未暂存 tracked 与 ITA 改动（P1-09 / R2-11 / R2-21）
pub(crate) async fn capture_reset_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    mode: ResetMode,
    target_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedPreStateOrSkip<ResetUndoPreState>, AppError> {
    capture_or_skip(async {
        let pctx = make_probe_ctx(ctx);
        let pre_head = read_head_state_readonly(&pctx, cancel).await?;
        let max_idx = index_stdout_budget_for_handle(handle);
        let pre_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, cancel).await?;

        let dirty_worktree_capture = if mode == ResetMode::Hard {
            // P1-09 / R2-11：过滤全部 mode == 160000 的子模块 gitlink，同时显式纳入全部 intent-to-add 路径以便完整恢复被 Hard Reset 删除的 ITA 文件
            let pre_gitlinks: HashSet<Vec<u8>> = pre_index
                .entries
                .iter()
                .filter(|e| e.is_gitlink())
                .map(|e| e.raw_path.clone())
                .collect();
            let mut dirty_set: BTreeSet<Vec<u8>> =
                list_dirty_tracked_worktree_paths_readonly(&pctx, cancel)
                    .await?
                    .into_iter()
                    .filter(|p| !pre_gitlinks.contains(p))
                    .collect();
            for entry in &pre_index.entries {
                if entry.is_intent_to_add() && !entry.is_gitlink() {
                    dirty_set.insert(entry.raw_path.clone());
                }
            }
            let dirty_paths: Vec<Vec<u8>> = dirty_set.into_iter().collect();

            let wt = ctx.worktree_root.clone();
            let store = std::sync::Arc::clone(handle.undo_stack());
            let mut acc = pre_index.exact_bytes();
            tokio::task::spawn_blocking(move || -> Result<Vec<CapturedFileUndoItem>, String> {
                let mut items = Vec::with_capacity(dirty_paths.len());
                for raw_path in dirty_paths {
                    let display_path = String::from_utf8_lossy(&raw_path).into_owned();
                    let repo_path = reader::encode_repo_path_bytes(&raw_path);
                    let pre_state = match capture_worktree_entry_state_sync(
                        &wt,
                        &raw_path,
                        &display_path,
                        &store,
                        &mut acc,
                    ) {
                        Ok(state) => state,
                        Err(err) => return Err(err.message),
                    };
                    items.push(CapturedFileUndoItem {
                        repo_path,
                        raw_path_bytes: raw_path,
                        display_path,
                        is_tracked: true,
                        pre_state,
                        post_fingerprint: CapturedWorktreeEntryFingerprint::Missing,
                        trashed_path: None,
                    });
                }
                Ok(items)
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("捕获 Hard Reset 写前工作区改动失败: {err}"))
            })?
        } else {
            Ok(Vec::new())
        };

        Ok(ResetUndoPreState {
            mode,
            target_oid: target_oid.to_ascii_lowercase(),
            pre_head,
            pre_index,
            dirty_worktree_capture,
        })
    })
    .await
}

/// 在 `git reset` 成功后核验写后 HEAD、暂存区与受影响工作区归属（R2-10）并装配撤销记录
pub(crate) async fn finalize_reset_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre_or_skip: CapturedPreStateOrSkip<ResetUndoPreState>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let pre = match pre_or_skip {
        CapturedPreStateOrSkip::Captured(p) => p,
        CapturedPreStateOrSkip::Skipped(reason) => return Ok(Err(reason)),
    };
    let pctx = make_probe_ctx(ctx);
    let post_head = read_head_state_readonly(&pctx, None).await?;
    let max_idx = index_stdout_budget_for_handle(handle);
    let post_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, None).await?;

    // R2-10：校验写后 HEAD 严格等于目标提交 OID 且分支名未发生意外漂移
    if post_head.oid() != Some(pre.target_oid.as_str())
        || post_head.branch_ref() != pre.pre_head.branch_ref()
    {
        return Ok(Err(format!(
            "Reset 完成后检测到 HEAD 指向 {} 与目标提交 {} 不一致，已跳过本次撤销记录",
            post_head.display_label(),
            short_oid(&pre.target_oid)
        )));
    }
    match pre.mode {
        ResetMode::Soft => {
            if post_index.sha256_hex != pre.pre_index.sha256_hex {
                return Ok(Err(
                    "Soft Reset 完成后检测到暂存区发生意外外部变更，已跳过本次撤销记录"
                        .to_string(),
                ));
            }
        }
        ResetMode::Mixed | ResetMode::Hard => {
            let staged_diff = list_staged_diff_paths_readonly(&pctx, &pre.target_oid, None).await?;
            if !staged_diff.is_empty() {
                return Ok(Err(
                    "Reset 完成后检测到暂存区与目标提交树存在意外差异，已跳过本次撤销记录"
                        .to_string(),
                ));
            }
        }
    }

    let (action_kind, mode_label) = match pre.mode {
        ResetMode::Soft => (UndoActionKind::ResetSoft, "Soft"),
        ResetMode::Mixed => (UndoActionKind::ResetMixed, "Mixed"),
        ResetMode::Hard => (UndoActionKind::ResetHard, "Hard"),
    };
    let summary = format!("重置提交（{mode_label}）至 {}", short_oid(&pre.target_oid));

    match pre.mode {
        ResetMode::Soft | ResetMode::Mixed => Ok(Ok(Some(build_record(
            handle,
            ctx,
            action_kind,
            summary,
            UndoPayload::ResetSoftOrMixed {
                pre_head: pre.pre_head,
                pre_index: pre.pre_index,
                post_head,
                post_index_sha256: post_index.sha256_hex,
            },
        )))),
        ResetMode::Hard => {
            let mut dirty_worktree_files = match pre.dirty_worktree_capture {
                Ok(items) => items,
                Err(reason) => return Ok(Err(reason)),
            };

            let pre_map: BTreeMap<&[u8], &CapturedIndexEntry> = pre
                .pre_index
                .entries
                .iter()
                .filter(|e| e.stage == 0)
                .map(|e| (e.raw_path.as_slice(), e))
                .collect();
            let post_map: BTreeMap<&[u8], &CapturedIndexEntry> = post_index
                .entries
                .iter()
                .filter(|e| e.stage == 0)
                .map(|e| (e.raw_path.as_slice(), e))
                .collect();

            let mut restore_from_pre_index_paths = Vec::new();
            let mut remove_only_in_post_index_paths = Vec::new();
            let mut all_affected_paths = BTreeSet::new();

            for (&path, &pre_e) in &pre_map {
                let post_opt = post_map.get(path).copied();
                // P1-09：子模块 gitlink（160000）绝不经工作区文件删除或 checkout-index 破坏
                if pre_e.is_gitlink() {
                    if let Some(post_e) = post_opt {
                        if !post_e.is_gitlink() {
                            return Ok(Err(format!(
                                "Hard Reset 涉及子模块「{}」与普通条目的类型转换，已跳过撤销记录以保护子模块",
                                String::from_utf8_lossy(path)
                            )));
                        }
                    } else {
                        return Ok(Err(format!(
                            "Hard Reset 移除了子模块条目「{}」，为保护子模块工作区已跳过自动撤销记录",
                            String::from_utf8_lossy(path)
                        )));
                    }
                    continue;
                }
                if let Some(post_e) = post_opt {
                    if post_e.is_gitlink() {
                        return Ok(Err(format!(
                            "Hard Reset 将普通条目「{}」转换为子模块，已跳过撤销记录以保护子模块",
                            String::from_utf8_lossy(path)
                        )));
                    }
                }
                // R2-11：ITA 条目没有真实树 blob，由 dirty_worktree_files 精确恢复其工作区内容，绝不走 checkout-index
                if pre_e.is_intent_to_add() {
                    all_affected_paths.insert(path.to_vec());
                    continue;
                }
                let changed = match post_opt {
                    Some(post_e) => post_e.mode != pre_e.mode || post_e.blob_oid != pre_e.blob_oid,
                    None => true,
                };
                if changed {
                    restore_from_pre_index_paths.push(path.to_vec());
                    all_affected_paths.insert(path.to_vec());
                }
            }
            for (&path, &post_e) in &post_map {
                if !pre_map.contains_key(path) {
                    if post_e.is_gitlink() {
                        return Ok(Err(format!(
                            "Hard Reset 新增了子模块条目「{}」，为保护子模块工作区已跳过自动撤销记录",
                            String::from_utf8_lossy(path)
                        )));
                    }
                    remove_only_in_post_index_paths.push(path.to_vec());
                    all_affected_paths.insert(path.to_vec());
                }
            }
            for item in &dirty_worktree_files {
                all_affected_paths.insert(item.raw_path_bytes.clone());
            }

            // R2-10：Hard Reset 刚完成后，所有受影响非 gitlink 跟踪路径在工作区中应与目标树完全干净一致；
            // 若此时瞬间已脏，说明发生了外部保存或 Hook 改写，直接阻断入栈以免将其误吸收为正常写后基线
            let post_gitlinks: HashSet<&[u8]> = post_index
                .entries
                .iter()
                .filter(|e| e.is_gitlink())
                .map(|e| e.raw_path.as_slice())
                .collect();
            let post_dirty_paths: HashSet<Vec<u8>> =
                list_dirty_tracked_worktree_paths_readonly(&pctx, None)
                    .await?
                    .into_iter()
                    .filter(|p| !post_gitlinks.contains(p.as_slice()))
                    .collect();
            if let Some(unexpected_dirty) = all_affected_paths
                .iter()
                .find(|p| post_dirty_paths.contains(*p))
            {
                return Ok(Err(format!(
                    "Hard Reset 完成后检测到受影响工作区路径「{}」存在额外修改，为保护这些修改已跳过本次撤销记录",
                    String::from_utf8_lossy(unexpected_dirty)
                )));
            }

            let mut post_index_dir_prefixes: HashSet<Vec<u8>> = HashSet::new();
            let mut post_index_folded_paths: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
            for &p in post_map.keys() {
                let mut idx = 0usize;
                while let Some(slash) = p[idx..].iter().position(|&b| b == b'/') {
                    let end = idx + slash;
                    post_index_dir_prefixes.insert(p[..end].to_vec());
                    idx = end + 1;
                }
                post_index_folded_paths
                    .entry(fold_case_insensitive_path_key(p))
                    .or_default()
                    .push(p.to_vec());
            }
            let post_present_keys: HashSet<Vec<u8>> =
                post_map.keys().map(|p| p.to_vec()).collect();

            let wt = ctx.worktree_root.clone();
            let affected_vec: Vec<Vec<u8>> = all_affected_paths.into_iter().collect();
            let post_fps_check = tokio::task::spawn_blocking(
                move || -> Result<
                    Result<Vec<WorktreePathFingerprintEntry>, String>,
                    AppError,
                > {
                    let case_sensitive = crate::platform::is_dir_case_sensitive(&wt);
                    let mut fps = Vec::with_capacity(affected_vec.len());
                    for raw in affected_vec {
                        let disp = String::from_utf8_lossy(&raw).into_owned();
                        let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                        // R3-05：Hard Reset 从索引中删除的跟踪/ITA 路径写后工作区必须为 Missing
                        // （合法文件→目录转换及大小写不敏感卷同物理节点重命名除外），防止把写后瞬间重建的未跟踪文件吸收为正常写后基线
                        if !post_present_keys.contains(&raw)
                            && !matches!(fp, CapturedWorktreeEntryFingerprint::Missing)
                        {
                            let allowed_dir =
                                fp.is_directory() && post_index_dir_prefixes.contains(&raw);
                            let valid_case_alias = !case_sensitive
                                && post_index_folded_paths
                                    .get(&fold_case_insensitive_path_key(&raw))
                                    .is_some_and(|cands| {
                                        let Ok(rel_a) =
                                            crate::platform::path_buf_from_raw_bytes(&raw)
                                        else {
                                            return false;
                                        };
                                        let Ok(id_a) = crate::platform::symlink_file_identity(
                                            &wt.join(rel_a),
                                        ) else {
                                            return false;
                                        };
                                        cands.iter().any(|cand| {
                                            cand != &raw
                                                && crate::platform::path_buf_from_raw_bytes(cand)
                                                    .ok()
                                                    .and_then(|rel_b| {
                                                        crate::platform::symlink_file_identity(
                                                            &wt.join(rel_b),
                                                        )
                                                        .ok()
                                                    })
                                                    .is_some_and(|id_b| id_b == id_a)
                                        })
                                    });
                            if !allowed_dir && !valid_case_alias {
                                return Ok(Err(format!(
                                    "Hard Reset 移除的路径「{disp}」在写后工作区仍存在内容（{}，可能被外部进程重建为未跟踪文件），为保护这些内容已跳过本次撤销记录",
                                    fp.display_label()
                                )));
                            }
                        }
                        fps.push(WorktreePathFingerprintEntry {
                            raw_path_bytes: raw,
                            display_path: disp,
                            fingerprint: fp,
                        });
                    }
                    Ok(Ok(fps))
                },
            )
            .await
            .map_err(|err| {
                AppError::internal_error(format!("采集 Hard Reset 写后工作区指纹失败: {err}"))
            })??;
            let post_fps = match post_fps_check {
                Ok(v) => v,
                Err(skip_reason) => return Ok(Err(skip_reason)),
            };

            for item in &mut dirty_worktree_files {
                if let Some(entry) = post_fps
                    .iter()
                    .find(|e| e.raw_path_bytes == item.raw_path_bytes)
                {
                    item.post_fingerprint = entry.fingerprint.clone();
                }
            }

            Ok(Ok(Some(build_record(
                handle,
                ctx,
                action_kind,
                summary,
                UndoPayload::ResetHard {
                    pre_head: pre.pre_head,
                    pre_index: pre.pre_index,
                    post_head,
                    post_index_sha256: post_index.sha256_hex,
                    restore_from_pre_index_paths,
                    remove_only_in_post_index_paths,
                    dirty_worktree_files,
                    post_affected_fingerprints: post_fps,
                },
            ))))
        }
    }
}

// ============================================================================
// 4. Checkout 分支 / 引用（含受影响与脏路径内容指纹及 Unborn 切出记录，P0-01 / P1-13）
// ============================================================================

/// Checkout 写前状态快照（含冻结预期目标 HEAD、切前已脏路径及相对原 HEAD 存在暂存差异的路径工作区备份，R2-18 / R3-06）
pub(crate) struct CheckoutUndoPreState {
    pub(crate) target_label: String,
    pub(crate) expected_post_head: CapturedHeadState,
    pub(crate) pre_head: CapturedHeadState,
    pub(crate) pre_index: CapturedIndexSnapshot,
    /// 切换前工作区相对 Index 已脏的跟踪路径集合（用于 R3-06 区分写前原有脏文件与 post-checkout Hook 新增修改）
    pub(crate) pre_dirty_worktree_paths: HashSet<Vec<u8>>,
    /// 仅当 `pre_head` 为 `Unborn` 时记录切前工作区中已存在的相对路径集合（用于精准辨别本次检出新创建的文件，P1-13）
    pub(crate) pre_existing_worktree_paths_for_unborn: HashSet<Vec<u8>>,
    /// 切换前相对 `pre_head` 存在暂存差异的非 gitlink 路径原始集合及其工作区精确备份（用于恢复与目标分支重合的暂存文件，R2-18）
    pub(crate) pre_staged_paths: HashSet<Vec<u8>>,
    pub(crate) pre_staged_worktree_states:
        Result<HashMap<Vec<u8>, CapturedWorktreeEntryState>, String>,
}

/// 在 `git switch` / `git checkout` 写前捕获原 HEAD、权威 Index、预期目标 HEAD、Unborn 切前存在路径及切前暂存差异文件工作区状态（预算超限降级跳过，不阻断正常切分支，P0-01 / P1-13 / R2-18 / R2-21 / R3-06）
pub(crate) async fn capture_checkout_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    target_label: &str,
    expected_post_head: CapturedHeadState,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedPreStateOrSkip<CheckoutUndoPreState>, AppError> {
    capture_or_skip(async {
        let pctx = make_probe_ctx(ctx);
        let pre_head = read_head_state_readonly(&pctx, cancel).await?;
        let max_idx = index_stdout_budget_for_handle(handle);
        let pre_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, cancel).await?;
        let pre_dirty_worktree_paths: HashSet<Vec<u8>> =
            list_dirty_tracked_worktree_paths_readonly(&pctx, cancel)
                .await?
                .into_iter()
                .collect();

        let pre_existing_worktree_paths_for_unborn =
            if matches!(pre_head, CapturedHeadState::Unborn { .. }) {
                let (_, changed_paths) =
                    read_worktree_status_fingerprint_readonly(&pctx, cancel).await?;
                let mut set: HashSet<Vec<u8>> =
                    changed_paths.into_iter().map(String::into_bytes).collect();
                for e in &pre_index.entries {
                    set.insert(e.raw_path.clone());
                }
                set
            } else {
                HashSet::new()
            };

        // R2-18：捕获切换前相对 pre_head 存在暂存差异的路径工作区精确状态（防切回原分支时与目标树重合的暂存文件被覆写回旧树版本）
        let gitlink_paths: HashSet<Vec<u8>> = pre_index
            .entries
            .iter()
            .filter(|e| e.is_gitlink())
            .map(|e| e.raw_path.clone())
            .collect();
        let staged_vec: Vec<Vec<u8>> = if let Some(head_oid) = pre_head.oid() {
            list_staged_diff_paths_readonly(&pctx, head_oid, cancel)
                .await?
                .into_iter()
                .filter(|p| !gitlink_paths.contains(p))
                .collect()
        } else {
            Vec::new()
        };
        let pre_staged_paths: HashSet<Vec<u8>> = staged_vec.iter().cloned().collect();
        let pre_staged_worktree_states = if staged_vec.is_empty() {
            Ok(HashMap::new())
        } else {
            let wt = ctx.worktree_root.clone();
            let store = std::sync::Arc::clone(handle.undo_stack());
            let mut acc = pre_index.exact_bytes();
            tokio::task::spawn_blocking(
                move || -> Result<HashMap<Vec<u8>, CapturedWorktreeEntryState>, String> {
                    let mut map = HashMap::with_capacity(staged_vec.len());
                    for raw in staged_vec {
                        let disp = String::from_utf8_lossy(&raw).into_owned();
                        let state = match capture_worktree_entry_state_sync(
                            &wt, &raw, &disp, &store, &mut acc,
                        ) {
                            Ok(s) => s,
                            Err(err) => return Err(err.message),
                        };
                        map.insert(raw, state);
                    }
                    Ok(map)
                },
            )
            .await
            .map_err(|err| AppError::internal_error(format!("捕获切换前暂存文件工作区状态失败: {err}")))?
        };

        Ok(CheckoutUndoPreState {
            target_label: target_label.to_string(),
            expected_post_head,
            pre_head,
            pre_index,
            pre_dirty_worktree_paths,
            pre_existing_worktree_paths_for_unborn,
            pre_staged_paths,
            pre_staged_worktree_states,
        })
    })
    .await
}

/// 在 Checkout 成功后严格核验目标 HEAD、预期写后 Index 与受影响路径归属（拦截 post-checkout Hook 新增暂存或改写），再装配撤销记录（P0-01 / P1-13 / R2-18 / R3-06）
pub(crate) async fn finalize_checkout_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre_or_skip: CapturedPreStateOrSkip<CheckoutUndoPreState>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let pre = match pre_or_skip {
        CapturedPreStateOrSkip::Captured(p) => p,
        CapturedPreStateOrSkip::Skipped(reason) => return Ok(Err(reason)),
    };
    let pctx = make_probe_ctx(ctx);
    let post_head = read_head_state_readonly(&pctx, None).await?;
    let max_idx = index_stdout_budget_for_handle(handle);
    let post_index = read_index_snapshot_readonly_bounded(&pctx, None, max_idx, None).await?;
    if post_head == pre.pre_head && post_index.sha256_hex == pre.pre_index.sha256_hex {
        return Ok(Ok(None));
    }

    // R3-06：严格核验实际写后 HEAD 等于正向切换冻结的目标 HEAD（拦截 post-checkout Hook 切换分支或追加提交）
    if post_head != pre.expected_post_head {
        return Ok(Err(format!(
            "切换分支完成后检测到 HEAD 指向 {} 与目标 {} 不一致（可能由 post-checkout Hook 改动），为保护额外变更已跳过本次撤销记录",
            post_head.display_label(),
            pre.expected_post_head.display_label()
        )));
    }

    // R3-06：基于写前提交树、目标提交树与写前确认 Index 推导唯一允许的写后 Index，
    // 绝不盲目采纳 post-checkout Hook 之后的 Index，防止撤销时静默清除 Hook 新增暂存！
    let pre_tree_entries = match pre.pre_head.oid() {
        Some(oid) => read_commit_tree_entries_readonly(&pctx, oid, max_idx, None).await?,
        None => Vec::new(),
    };
    let post_tree_entries = match post_head.oid() {
        Some(oid) => read_commit_tree_entries_readonly(&pctx, oid, max_idx, None).await?,
        None => Vec::new(),
    };
    let expected_post_index =
        derive_expected_checkout_index_snapshot(&pre_tree_entries, &post_tree_entries, &pre.pre_index);
    if post_index.sha256_hex != expected_post_index.sha256_hex
        || post_index.entries != expected_post_index.entries
    {
        return Ok(Err(
            "切换分支完成后检测到暂存区存在额外变更（可能由 post-checkout Hook 新增或修改了暂存内容），为防止撤销时静默清除这些暂存内容已跳过本次撤销记录"
                .to_string(),
        ));
    }

    let mut post_tree_dir_prefixes: HashSet<Vec<u8>> = HashSet::new();
    let mut post_tree_folded_paths: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
    for (p, _, _) in &post_tree_entries {
        let mut idx = 0usize;
        while let Some(slash) = p[idx..].iter().position(|&b| b == b'/') {
            let end = idx + slash;
            post_tree_dir_prefixes.insert(p[..end].to_vec());
            idx = end + 1;
        }
        post_tree_folded_paths
            .entry(fold_case_insensitive_path_key(p))
            .or_default()
            .push(p.clone());
    }

    // 1. 计算本次 Checkout 受影响的树路径清单（支持普通分支间切换与 Unborn -> 已有分支切换，P0-01 / P1-13）
    let mut raw_affected: Vec<(Vec<u8>, bool, bool, bool)> = Vec::new();
    match (&pre.pre_head, &post_head) {
        (CapturedHeadState::Unborn { .. }, _) => {
            if let Some(new_oid) = post_head.oid() {
                let tree_paths = list_commit_tree_paths_readonly(&pctx, new_oid, None).await?;
                for raw in tree_paths {
                    let created_from_unborn =
                        !pre.pre_existing_worktree_paths_for_unborn.contains(&raw);
                    raw_affected.push((raw, false, true, created_from_unborn));
                }
            }
        }
        _ => {
            if let (Some(old_oid), Some(new_oid)) = (pre.pre_head.oid(), post_head.oid()) {
                if old_oid != new_oid {
                    for (raw, existed_in_old, exists_in_new) in
                        list_tree_diff_paths_readonly(&pctx, old_oid, new_oid, None).await?
                    {
                        raw_affected.push((raw, existed_in_old, exists_in_new, false));
                    }
                }
            }
        }
    }

    // R2-18：如果受分支差异影响的路径中存在切前已暂存差异的文件，必须具备其切前工作区状态备份（预算超限时跳过入栈以防恢复不准确）
    let has_overlapping_staged = raw_affected
        .iter()
        .any(|(raw, _, _, _)| pre.pre_staged_paths.contains(raw));
    let mut pre_staged_map = match pre.pre_staged_worktree_states {
        Ok(m) => m,
        Err(reason) => {
            if has_overlapping_staged {
                return Ok(Err(reason));
            }
            HashMap::new()
        }
    };

    // 2. 采集切后所有 dirty tracked 文件与受影响路径的精确内容/类型/权限指纹（P0-01 / R3-06）
    let post_dirty_paths = list_dirty_tracked_worktree_paths_readonly(&pctx, None).await?;
    let post_dirty_set: HashSet<&[u8]> = post_dirty_paths.iter().map(Vec::as_slice).collect();
    let post_gitlinks: HashSet<&[u8]> = post_index
        .entries
        .iter()
        .filter(|e| e.is_gitlink())
        .map(|e| e.raw_path.as_slice())
        .collect();
    for (raw, _, exists_in_new, _) in &raw_affected {
        if *exists_in_new
            && !post_gitlinks.contains(raw.as_slice())
            && !pre.pre_dirty_worktree_paths.contains(raw)
            && !pre.pre_staged_paths.contains(raw)
            && post_dirty_set.contains(raw.as_slice())
        {
            return Ok(Err(format!(
                "切换分支完成后检测到受影响文件「{}」存在额外工作区修改（可能由 post-checkout Hook 改写），为保护这些修改已跳过本次撤销记录",
                String::from_utf8_lossy(raw)
            )));
        }
    }
    let (post_wt_status_sha, _) = read_worktree_status_fingerprint_readonly(&pctx, None).await?;

    type ProbedCheckoutOutcome =
        Result<(Vec<CheckoutAffectedPath>, Vec<WorktreePathFingerprintEntry>), String>;
    let pre_dirty_set_for_check = pre.pre_dirty_worktree_paths;
    let pre_staged_set_for_check = pre.pre_staged_paths;
    let wt = ctx.worktree_root.clone();
    let probed_res = tokio::task::spawn_blocking(
        move || -> Result<ProbedCheckoutOutcome, AppError> {
            let case_sensitive = crate::platform::is_dir_case_sensitive(&wt);
            let mut affected = Vec::with_capacity(raw_affected.len());
            for (raw, existed_in_pre_tree, exists_in_new_tree, created_from_unborn) in raw_affected
            {
                let disp = String::from_utf8_lossy(&raw).into_owned();
                let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                if existed_in_pre_tree
                    && !exists_in_new_tree
                    && !pre_dirty_set_for_check.contains(&raw)
                    && !pre_staged_set_for_check.contains(&raw)
                    && !matches!(fp, CapturedWorktreeEntryFingerprint::Missing)
                {
                    let allowed_dir = fp.is_directory() && post_tree_dir_prefixes.contains(&raw);
                    let valid_case_alias = !case_sensitive
                        && post_tree_folded_paths
                            .get(&fold_case_insensitive_path_key(&raw))
                            .is_some_and(|cands| {
                                let Ok(rel_a) = crate::platform::path_buf_from_raw_bytes(&raw)
                                else {
                                    return false;
                                };
                                let Ok(id_a) =
                                    crate::platform::symlink_file_identity(&wt.join(rel_a))
                                else {
                                    return false;
                                };
                                cands.iter().any(|cand| {
                                    cand != &raw
                                        && crate::platform::path_buf_from_raw_bytes(cand)
                                            .ok()
                                            .and_then(|rel_b| {
                                                crate::platform::symlink_file_identity(
                                                    &wt.join(rel_b),
                                                )
                                                .ok()
                                            })
                                            .is_some_and(|id_b| id_b == id_a)
                                })
                            });
                    if !allowed_dir && !valid_case_alias {
                        return Ok(Err(format!(
                            "切换分支删除的路径「{disp}」在写后工作区仍存在内容（{}，可能由 post-checkout Hook 重建为未跟踪文件），为保护这些内容已跳过本次撤销记录",
                            fp.display_label()
                        )));
                    }
                }
                let pre_staged_worktree_state = pre_staged_map.remove(&raw);
                // R4-01：重合暂存路径在正向切分支期间遵循 Git 双树 keep_entry 语义，工作区内容必须与切前捕获状态严格一致；
                // 若 post-checkout Hook 仅修改了工作区（例如将原本 v2 改为 v3，不执行 git add），必须跳过本次撤销记录，
                // 防止后续 R3-13 归位与恢复流程用旧备份静默覆盖 Hook 写入的新版本（保留写前写后均为 v3 的合法 R3-13 场景）
                if let Some(ref pre_state) = pre_staged_worktree_state {
                    if !worktree_state_matches_live_fingerprint(pre_state, &fp) {
                        return Ok(Err(format!(
                            "切换分支完成后检测到重合暂存路径「{disp}」的工作区状态与切换前不一致（可能由 post-checkout Hook 改写），为保护最新工作区内容已跳过本次撤销记录"
                        )));
                    }
                }
                affected.push(CheckoutAffectedPath {
                    raw_path_bytes: raw,
                    display_path: disp,
                    existed_in_pre_tree,
                    created_from_unborn,
                    post_fingerprint: fp,
                    pre_staged_worktree_state,
                });
            }
            let mut dirty_fps = Vec::with_capacity(post_dirty_paths.len());
            for raw in post_dirty_paths {
                let disp = String::from_utf8_lossy(&raw).into_owned();
                let fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                dirty_fps.push(WorktreePathFingerprintEntry {
                    raw_path_bytes: raw,
                    display_path: disp,
                    fingerprint: fp,
                });
            }
            Ok(Ok((affected, dirty_fps)))
        },
    )
    .await
    .map_err(|err| AppError::internal_error(format!("采集切换分支写后文件指纹失败: {err}")))??;

    let (affected_paths, post_dirty_fingerprints) = match probed_res {
        Ok(pair) => pair,
        Err(skip_reason) => return Ok(Err(skip_reason)),
    };

    let summary = format!("切换至「{}」", pre.target_label);
    Ok(Ok(Some(build_record(
        handle,
        ctx,
        UndoActionKind::CheckoutBranch,
        summary,
        UndoPayload::CheckoutBranch {
            pre_head: pre.pre_head,
            pre_index: pre.pre_index,
            post_head,
            post_index_sha256: post_index.sha256_hex,
            affected_paths,
            post_dirty_fingerprints,
            post_worktree_status_sha256: post_wt_status_sha,
        },
    ))))
}

// ============================================================================
// 5. Delete 分支（完整捕获与重验整个 `branch.<name>.*` 本地配置节，P1-05）
// ============================================================================

/// Delete Branch 写前状态快照
pub(crate) struct DeleteBranchUndoPreState {
    pub(crate) branch_name: String,
    pub(crate) full_ref: String,
    pub(crate) deleted_oid: String,
    pub(crate) pre_config_entries: Vec<CapturedBranchConfigEntry>,
}

/// 在删除本地分支前捕获目标 OID 及完整 `--local` 分支配置节（预算超限降级跳过，不阻断正常删分支，P1-05 / R2-21）
pub(crate) async fn capture_delete_branch_pre_state(
    ctx: &WriteContext,
    branch_name: &str,
    full_ref: &str,
    deleted_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedPreStateOrSkip<DeleteBranchUndoPreState>, AppError> {
    capture_or_skip(async {
        let pctx = make_probe_ctx(ctx);
        let pre_config_entries =
            read_branch_local_config_section_readonly(&pctx, branch_name, cancel).await?;
        Ok(DeleteBranchUndoPreState {
            branch_name: branch_name.to_string(),
            full_ref: full_ref.to_string(),
            deleted_oid: deleted_oid.to_ascii_lowercase(),
            pre_config_entries,
        })
    })
    .await
}

/// 在删除本地分支并清理本地配置节之后，真实读取写后配置并生成撤销记录（P1-05）
pub(crate) async fn finalize_delete_branch_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre_or_skip: CapturedPreStateOrSkip<DeleteBranchUndoPreState>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let pre = match pre_or_skip {
        CapturedPreStateOrSkip::Captured(p) => p,
        CapturedPreStateOrSkip::Skipped(reason) => return Ok(Err(reason)),
    };
    let pctx = make_probe_ctx(ctx);
    let post_config_entries =
        read_branch_local_config_section_readonly(&pctx, &pre.branch_name, None).await?;
    let summary = format!("删除分支「{}」", pre.branch_name);
    Ok(Ok(Some(build_record(
        handle,
        ctx,
        UndoActionKind::DeleteBranch,
        summary,
        UndoPayload::DeleteBranch {
            branch_name: pre.branch_name,
            full_ref: pre.full_ref,
            deleted_oid: pre.deleted_oid,
            pre_config_entries: pre.pre_config_entries,
            post_config_entries,
        },
    ))))
}

// ============================================================================
// 6. Drop Stash（严格核验最终定位轮次写前/写后完整列表与原始 reflog 字节，R2-01 / R2-02）
// ============================================================================

/// 在 Drop Stash 成功后，基于最终成功定位轮次的写前完整列表、精确位置与 `logs/refs/stash` 原始字节装配撤销记录：
/// 仅当写后实时 Stash 列表（含 OID 与消息）严格等于写前列表移除目标条目时才允许入栈，绝不覆盖并发新增的 Stash（R2-01 / R2-02）
pub(crate) async fn finalize_drop_stash_undo_record_verified(
    handle: &RepoHandle,
    ctx: &WriteContext,
    expected_dropped_oid: &str,
    pre_stash_entries: Vec<CapturedStashEntry>,
    dropped_index: usize,
    is_files_backend: bool,
    pre_logs_bytes: Option<Vec<u8>>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let pctx = make_probe_ctx(ctx);
    let dropped_oid_lower = expected_dropped_oid.to_ascii_lowercase();
    let post_stash_entries = read_stash_entries_readonly(&pctx, None).await?;

    if let Err(mismatch_reason) = verify_drop_stash_before_after_relation(
        &dropped_oid_lower,
        &pre_stash_entries,
        dropped_index,
        &post_stash_entries,
    ) {
        return Ok(Err(mismatch_reason));
    }

    let stash_message = pre_stash_entries[dropped_index].message.clone();
    let max_logs_budget = handle
        .undo_stack()
        .config()
        .max_entry_total_bytes
        .min(16 * 1024 * 1024);

    let (eff_pre_logs, eff_post_logs) = if is_files_backend {
        let pre_ok = pre_logs_bytes.filter(|b| b.len() <= max_logs_budget);
        let logs_path = ctx.common_dir.join("logs").join("refs").join("stash");
        let post_read = tokio::task::spawn_blocking(move || {
            read_optional_file_bounded_sync(&logs_path, max_logs_budget, "logs/refs/stash")
        })
        .await
        .map_err(|err| AppError::internal_error(format!("读取写后 Stash reflog 任务失败: {err}")))?;
        let post_ok = match post_read {
            Ok(opt) => opt,
            Err(err) if is_undo_capture_skippable_error(&err) => None,
            Err(err) => return Err(err),
        };
        (pre_ok, post_ok)
    } else {
        (None, None)
    };

    let summary = format!("删除贮藏「{stash_message}」");
    Ok(Ok(Some(build_record(
        handle,
        ctx,
        UndoActionKind::DropStash,
        summary,
        UndoPayload::DropStash {
            stash_oid: dropped_oid_lower,
            stash_message,
            dropped_index,
            pre_stash_entries,
            post_stash_entries,
            is_files_backend,
            pre_logs_bytes: eff_pre_logs,
            post_logs_bytes: eff_post_logs,
        },
    ))))
}

// ============================================================================
// 7. File Discard / Hunk Discard / 预留 Line Discard（逐项写后实时指纹零采集窗口，P0-09 / P0-10 / P1-10）
// ============================================================================

/// 单条待捕获工作区文件的元信息输入
#[derive(Debug, Clone)]
pub(crate) struct WorktreeFileCaptureInput {
    pub(crate) repo_path: String,
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) display_path: String,
    pub(crate) is_tracked: bool,
}

/// 工作区文件类 Discard 写前状态快照（供 File / Hunk / 预留 Line Discard 共用）
pub(crate) struct WorktreeDiscardUndoPreState {
    pub(crate) action_kind: UndoActionKind,
    pub(crate) summary: String,
    /// `Ok(items)` 表示全部文件在字节上限内捕获成功；`Err(reason)` 表示因大文件超限等拒绝记录
    pub(crate) captured_files:
        Result<Vec<(WorktreeFileCaptureInput, CapturedWorktreeEntryState)>, String>,
}

async fn capture_worktree_files_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    action_kind: UndoActionKind,
    summary: String,
    inputs: Vec<WorktreeFileCaptureInput>,
    cancel: Option<&CancellationToken>,
) -> Result<WorktreeDiscardUndoPreState, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "捕获工作区文件撤销快照已取消",
            None,
            None,
        ));
    }
    let wt = ctx.worktree_root.clone();
    let store = std::sync::Arc::clone(handle.undo_stack());

    let captured_files = tokio::task::spawn_blocking(
        move || -> Result<Vec<(WorktreeFileCaptureInput, CapturedWorktreeEntryState)>, String> {
            let mut acc = 0usize;
            let mut out = Vec::with_capacity(inputs.len());
            for input in inputs {
                let state = match capture_worktree_entry_state_sync(
                    &wt,
                    &input.raw_path_bytes,
                    &input.display_path,
                    &store,
                    &mut acc,
                ) {
                    Ok(s) => s,
                    Err(err) => return Err(err.message),
                };
                out.push((input, state));
            }
            Ok(out)
        },
    )
    .await
    .map_err(|err| AppError::internal_error(format!("捕获工作区文件写前快照失败: {err}")))?;

    Ok(WorktreeDiscardUndoPreState {
        action_kind,
        summary,
        captured_files,
    })
}

async fn finalize_worktree_files_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre: WorktreeDiscardUndoPreState,
    completed_filter: Option<&HashMap<String, Option<String>>>,
    precomputed_post_fps: Option<&HashMap<String, CapturedWorktreeEntryFingerprint>>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let captured = match pre.captured_files {
        Ok(items) => items,
        Err(reason) => return Ok(Err(reason)),
    };
    let pctx = make_probe_ctx(ctx);
    let post_head = match read_head_state_readonly(&pctx, None).await {
        Ok(h) => h,
        Err(err) if is_undo_capture_skippable_error(&err) => return Ok(Err(err.message)),
        Err(err) => return Err(err),
    };
    let max_idx = index_stdout_budget_for_handle(handle);
    let post_index = match read_index_snapshot_readonly_bounded(&pctx, None, max_idx, None).await {
        Ok(i) => i,
        Err(err) if is_undo_capture_skippable_error(&err) => return Ok(Err(err.message)),
        Err(err) => return Err(err),
    };

    let filtered: Vec<(
        WorktreeFileCaptureInput,
        CapturedWorktreeEntryState,
        Option<String>,
        Option<CapturedWorktreeEntryFingerprint>,
    )> = match completed_filter {
        Some(map) => captured
            .into_iter()
            .filter_map(|(input, state)| {
                map.get(&input.repo_path).map(|trashed| {
                    let known_fp = precomputed_post_fps
                        .and_then(|fps| fps.get(&input.repo_path))
                        .cloned();
                    (input, state, trashed.clone(), known_fp)
                })
            })
            .collect(),
        None => captured
            .into_iter()
            .map(|(input, state)| {
                let known_fp = precomputed_post_fps
                    .and_then(|fps| fps.get(&input.repo_path))
                    .cloned();
                (input, state, None, known_fp)
            })
            .collect(),
    };

    if filtered.is_empty() {
        return Ok(Ok(None));
    }

    // R2-08：所有 Discard 项必须具备写锁内即时记录或发布前确定的可信写后指纹，严禁以事后延迟读盘补作预期值！
    let mut files = Vec::with_capacity(filtered.len());
    for (input, pre_state, trashed_path, known_fp) in filtered {
        let Some(post_fingerprint) = known_fp else {
            return Ok(Err(format!(
                "路径「{}」缺少发布时即时确定的可信写后指纹，为避免将发布后外部编辑误作正常基线已跳过本次撤销记录",
                input.display_path
            )));
        };
        files.push(CapturedFileUndoItem {
            repo_path: input.repo_path,
            raw_path_bytes: input.raw_path_bytes,
            display_path: input.display_path,
            is_tracked: input.is_tracked,
            pre_state,
            post_fingerprint,
            trashed_path,
        });
    }

    Ok(Ok(Some(build_record(
        handle,
        ctx,
        pre.action_kind,
        pre.summary,
        UndoPayload::WorktreeFiles {
            post_head,
            post_index_sha256: post_index.sha256_hex,
            files,
        },
    ))))
}

/// 在 File Discard 执行前捕获全部计划路径的写前精确状态
pub(crate) async fn capture_file_discard_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    inputs: Vec<WorktreeFileCaptureInput>,
    cancel: Option<&CancellationToken>,
) -> Result<WorktreeDiscardUndoPreState, AppError> {
    let summary = if inputs.len() == 1 {
        format!("丢弃文件「{}」的更改", inputs[0].display_path)
    } else {
        format!("丢弃 {} 个文件的更改", inputs.len())
    };
    capture_worktree_files_pre_state(
        handle,
        ctx,
        UndoActionKind::FileDiscard,
        summary,
        inputs,
        cancel,
    )
    .await
}

/// 在 File Discard 完成后仅对实际完成项使用逐项实时记录的写后指纹装配撤销记录（P0-09）
pub(crate) async fn finalize_file_discard_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre: WorktreeDiscardUndoPreState,
    completed_results: &[crate::ipc::DiscardFileResult],
    per_item_post_fps: &HashMap<String, CapturedWorktreeEntryFingerprint>,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let completed_map: HashMap<String, Option<String>> = completed_results
        .iter()
        .map(|r| (r.repo_path.clone(), r.trashed_path.clone()))
        .collect();
    finalize_worktree_files_undo_record(
        handle,
        ctx,
        pre,
        Some(&completed_map),
        Some(per_item_post_fps),
    )
    .await
}

/// 在 Hunk Discard 执行前捕获受影响文件的写前精确状态
pub(crate) async fn capture_hunk_discard_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    repo_path: &str,
    raw_path_bytes: Vec<u8>,
    hunk_index: u32,
    cancel: Option<&CancellationToken>,
) -> Result<WorktreeDiscardUndoPreState, AppError> {
    let display_path = String::from_utf8_lossy(&raw_path_bytes).into_owned();
    let summary = format!("丢弃代码块「{display_path}」(#{hunk_index})");
    let input = WorktreeFileCaptureInput {
        repo_path: repo_path.to_string(),
        raw_path_bytes,
        display_path,
        is_tracked: true,
    };
    capture_worktree_files_pre_state(
        handle,
        ctx,
        UndoActionKind::HunkDiscard,
        summary,
        vec![input],
        cancel,
    )
    .await
}

/// 在 Hunk Discard 成功后使用原子发布前确定计算好的写后指纹装配撤销记录（绝不延迟重读磁盘，R2-08）
pub(crate) async fn finalize_hunk_discard_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre: WorktreeDiscardUndoPreState,
    repo_path: &str,
    published_post_fp: CapturedWorktreeEntryFingerprint,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let mut fps = HashMap::with_capacity(1);
    fps.insert(repo_path.to_string(), published_post_fp);
    finalize_worktree_files_undo_record(handle, ctx, pre, None, Some(&fps)).await
}

/// Wave 3A 预留钩子：在 Line Discard 执行前捕获受影响文件的写前精确状态
#[allow(dead_code)]
pub(crate) async fn capture_line_discard_pre_state(
    handle: &RepoHandle,
    ctx: &WriteContext,
    repo_path: &str,
    raw_path_bytes: Vec<u8>,
    selected_line_count: usize,
    cancel: Option<&CancellationToken>,
) -> Result<WorktreeDiscardUndoPreState, AppError> {
    let display_path = String::from_utf8_lossy(&raw_path_bytes).into_owned();
    let summary = format!("丢弃「{display_path}」中 {selected_line_count} 行更改");
    let input = WorktreeFileCaptureInput {
        repo_path: repo_path.to_string(),
        raw_path_bytes,
        display_path,
        is_tracked: true,
    };
    capture_worktree_files_pre_state(
        handle,
        ctx,
        UndoActionKind::LineDiscard,
        summary,
        vec![input],
        cancel,
    )
    .await
}

/// Wave 3A 预留钩子：在 Line Discard 成功后使用确定写后指纹装配撤销记录
#[allow(dead_code)]
pub(crate) async fn finalize_line_discard_undo_record(
    handle: &RepoHandle,
    ctx: &WriteContext,
    pre: WorktreeDiscardUndoPreState,
    repo_path: &str,
    published_post_fp: CapturedWorktreeEntryFingerprint,
) -> Result<Result<Option<UndoRecord>, String>, AppError> {
    let mut fps = HashMap::with_capacity(1);
    fps.insert(repo_path.to_string(), published_post_fp);
    finalize_worktree_files_undo_record(handle, ctx, pre, None, Some(&fps)).await
}
