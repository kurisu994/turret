//! Checkout 分支切换与撤销的预期 Index 推导、重合暂存文件受控归位与切回后指纹核验（R3-01 / R3-06 / R3-07 / R3-13）
//!
//! 关键安全保证：
//! - 严格遵循 Git 双树切换（`unpack_trees` / `twoway_merge`）语义，基于切换前提交树、切换后提交树与切换前确认 Index，
//!   确定性推导出切换后唯一允许出现的 Index 条目集合与 SHA-256，既用于正向 Checkout 拦截 `post-checkout` Hook 新增暂存（R3-06），
//!   也用于 Checkout 撤销 `git switch` 后向 `publish_atomic_verified` 提供可信基线（严禁把刚重读的 Index 当作可信基线，R3-01）；
//! - 对切换前相对原分支已暂存且与目标分支内容重合的路径（含“暂存后又继续编辑”的 R3-13 脏文件场景）：
//!   在切换前先验证其盘面仍匹配最终重验指纹，离线从 `pre_head` 提交树推导切回后唯一允许出现的工作区预期指纹（R3-07），
//!   将阻塞普通 `git switch` 的重合脏路径受控归位到当前 `live_head` 版本（若 `git switch` 失败则用内存备份还原），
//!   切回并恢复 Index 后严格核验盘面等于切前推导的 `pre_head` 树预期指纹，绝不把切后刚读到的用户新保存当作允许覆盖的基线。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};

use super::fs_safe::{
    hash_open_file_streaming, probe_worktree_entry_fingerprint_sync,
    remove_worktree_paths_guarded_tracking_progress, restore_worktree_files_guarded_async,
    sha256_bytes_hex, WorktreeRestoreGuard,
};
use super::git_exec::{read_head_state_readonly, UndoProbeContext};
use super::index_io::compute_index_entries_sha256;
use super::types::{
    CapturedFileUndoItem, CapturedHeadState, CapturedIndexEntry, CapturedIndexSnapshot,
    CapturedWorktreeEntryFingerprint, CheckoutAffectedPath, UndoEvaluationResult,
};
use super::worktree_plan::{worktree_state_matches_live_fingerprint, StagedWorktreeFiles};

/// 仅测试用：位于最终重验完成之后、Checkout 撤销执行 `git switch` / `git checkout --detach` 之前（R3-01）
#[cfg(test)]
type CheckoutUndoHook = Box<dyn FnOnce() -> Result<(), AppError> + Send + 'static>;

#[cfg(test)]
static CHECKOUT_BEFORE_SWITCH_HOOK: std::sync::Mutex<Option<CheckoutUndoHook>> =
    std::sync::Mutex::new(None);

/// 仅测试用：位于 Checkout 撤销执行 `git switch` + Index 恢复之后、恢复重合暂存工作区文件之前（R3-07）
#[cfg(test)]
static CHECKOUT_AFTER_SWITCH_BEFORE_OVERLAP_HOOK: std::sync::Mutex<Option<CheckoutUndoHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_checkout_before_switch_hook_for_test(hook: Option<CheckoutUndoHook>) {
    let mut g = CHECKOUT_BEFORE_SWITCH_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

#[cfg(test)]
pub(crate) fn set_checkout_after_switch_before_overlap_hook_for_test(
    hook: Option<CheckoutUndoHook>,
) {
    let mut g = CHECKOUT_AFTER_SWITCH_BEFORE_OVERLAP_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

#[cfg(test)]
pub(crate) fn fire_checkout_before_switch_hook_for_test() -> Result<(), AppError> {
    let hook = CHECKOUT_BEFORE_SWITCH_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(f) = hook {
        f()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fire_checkout_after_switch_before_overlap_hook_for_test() -> Result<(), AppError> {
    let hook = CHECKOUT_AFTER_SWITCH_BEFORE_OVERLAP_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(f) = hook {
        f()?;
    }
    Ok(())
}

/// 依据 Git 双树切换（`twoway_merge`）语义，从 `from_tree` 切换到 `to_tree` 时，
/// 基于切换前已确认的 `before_index` 确定性推导出切换后唯一允许出现的 Index 快照（R3-01 / R3-06）。
///
/// 规则（已与真实 Git 行为逐项对齐）：
/// - `stage != 0` 条目原样保留；
/// - `intent-to-add` 条目若目标树中不存在则原样保留，若目标树中存在则被目标树条目替代；
/// - `from_tree[p] == to_tree[p]`（含两者均缺失）：原样保留 `before_index` 中该路径条目（含扩展语义标志位）；
/// - `from_tree[p] != to_tree[p]`：
///   - 若 `to_tree[p]` 为 `Some((nm, no))` 且 `before_index[p]` 恰好已等于 `(nm, no)`，保留原条目及其语义标志位；
///   - 若 `to_tree[p]` 为 `Some((nm, no))` 且与原条目不同，更新为 `(p, stage=0, nm, no, semantic_flags=0)`；
///   - 若 `to_tree[p]` 为 `None`，从 Index 中移除该路径（若 `before_index[p]` 等于 `from_tree[p]`）。
pub(crate) fn derive_expected_checkout_index_snapshot(
    from_tree: &[(Vec<u8>, u32, String)],
    to_tree: &[(Vec<u8>, u32, String)],
    before_index: &CapturedIndexSnapshot,
) -> CapturedIndexSnapshot {
    let from_map: BTreeMap<&[u8], (u32, &str)> = from_tree
        .iter()
        .map(|(p, m, oid)| (p.as_slice(), (*m, oid.as_str())))
        .collect();
    let to_map: BTreeMap<&[u8], (u32, &str)> = to_tree
        .iter()
        .map(|(p, m, oid)| (p.as_slice(), (*m, oid.as_str())))
        .collect();

    let mut stage0_before: BTreeMap<&[u8], &CapturedIndexEntry> = BTreeMap::new();
    let mut non_stage0: Vec<CapturedIndexEntry> = Vec::new();
    for entry in &before_index.entries {
        if entry.stage == 0 {
            stage0_before.insert(entry.raw_path.as_slice(), entry);
        } else {
            non_stage0.push(entry.clone());
        }
    }

    let mut all_paths: BTreeSet<&[u8]> = BTreeSet::new();
    for &p in stage0_before.keys() {
        all_paths.insert(p);
    }
    for &p in to_map.keys() {
        all_paths.insert(p);
    }

    let mut out_entries = Vec::with_capacity(all_paths.len().saturating_add(non_stage0.len()));
    out_entries.extend(non_stage0);

    for path in all_paths {
        let old_opt = from_map.get(path).copied();
        let new_opt = to_map.get(path).copied();
        let idx_opt = stage0_before.get(path).copied();

        if let Some(idx) = idx_opt {
            if idx.is_intent_to_add() {
                if let Some((nm, no)) = new_opt {
                    out_entries.push(CapturedIndexEntry {
                        raw_path: path.to_vec(),
                        stage: 0,
                        mode: nm,
                        blob_oid: no.to_string(),
                        semantic_flags: 0,
                    });
                } else {
                    out_entries.push(idx.clone());
                }
                continue;
            }
        }

        if old_opt == new_opt {
            if let Some(idx) = idx_opt {
                out_entries.push(idx.clone());
            }
            continue;
        }

        match new_opt {
            Some((nm, no)) => {
                if let Some(idx) = idx_opt {
                    if idx.mode == nm && idx.blob_oid == no {
                        out_entries.push(idx.clone());
                        continue;
                    }
                }
                out_entries.push(CapturedIndexEntry {
                    raw_path: path.to_vec(),
                    stage: 0,
                    mode: nm,
                    blob_oid: no.to_string(),
                    semantic_flags: 0,
                });
            }
            None => {
                // 目标树不含该路径：若原条目与旧树相同则随切换移除；若原本就与旧树不同，保留以便严格暴露不一致
                if let Some(idx) = idx_opt {
                    let matches_old =
                        old_opt.is_some_and(|(om, oo)| idx.mode == om && idx.blob_oid == oo);
                    if !matches_old {
                        out_entries.push(idx.clone());
                    }
                }
            }
        }
    }

    out_entries.sort_by(|a, b| {
        a.raw_path
            .cmp(&b.raw_path)
            .then_with(|| a.stage.cmp(&b.stage))
    });
    let entry_count = out_entries.len();
    let sha256_hex = compute_index_entries_sha256(&out_entries);
    CapturedIndexSnapshot {
        entries: out_entries,
        sha256_hex,
        entry_count,
    }
}

/// 切回原分支（`pre_head`）后，重合暂存路径在工作区中唯一允许呈现的确定性状态（R3-07）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExpectedPostSwitchWorktreeEntry {
    /// 目标提交树不含该路径，切回后工作区必须为空（`Missing`）
    Missing,
    /// 目标提交树为常规文件，切回后工作区必须为常规文件且长度与 SHA-256 与离线检出结果严格一致
    RegularFile {
        byte_len: u64,
        content_sha256: String,
    },
    /// 目标提交树为符号链接，切回后工作区必须为符号链接且目标 SHA-256 严格一致
    Symlink { target_sha256: String },
}

impl ExpectedPostSwitchWorktreeEntry {
    fn matches_live(&self, live: &CapturedWorktreeEntryFingerprint) -> bool {
        match (self, live) {
            (Self::Missing, CapturedWorktreeEntryFingerprint::Missing) => true,
            (
                Self::RegularFile {
                    byte_len,
                    content_sha256,
                },
                CapturedWorktreeEntryFingerprint::RegularFile {
                    byte_len: live_len,
                    content_sha256: live_sha,
                    ..
                },
            ) => live_len == byte_len && live_sha == content_sha256,
            (
                Self::Symlink { target_sha256 },
                CapturedWorktreeEntryFingerprint::Symlink {
                    target_sha256: live_target_sha,
                    ..
                },
            ) => live_target_sha == target_sha256,
            _ => false,
        }
    }

    fn display_label(&self) -> String {
        match self {
            Self::Missing => "不存在".to_string(),
            Self::RegularFile {
                byte_len,
                content_sha256,
            } => format!(
                "文件（{byte_len} 字节，#{}）",
                &content_sha256[..content_sha256.len().min(12)]
            ),
            Self::Symlink { target_sha256 } => format!(
                "符号链接（#{}）",
                &target_sha256[..target_sha256.len().min(12)]
            ),
        }
    }
}

/// 切回分支前为重合暂存文件准备好的完整计划（涵盖 R3-07 预期切回指纹与 R3-13 / R4-01 / R4-02 / R4-03 受控归位及确定性失败补偿）
pub(crate) struct PreparedCheckoutOverlapPlan {
    /// 待在切回并恢复 Index 后还原的重合暂存路径及其写前工作区状态
    items: Vec<CapturedFileUndoItem>,
    /// 离线从 `pre_head` 提交树推导出的各路径切回后唯一允许的工作区状态（R3-07）
    expected_after_switch: HashMap<Vec<u8>, ExpectedPostSwitchWorktreeEntry>,
    /// 仅记录本次实际完成了 R3-13 归位的合法重合脏文件备份，供取消/失败时安全补偿
    pre_park_rollback_items: Vec<CapturedFileUndoItem>,
    /// 归位写入时由本次发布动作直接推导的确定性预期指纹（严禁在归位后重读磁盘构造，R4-02）
    parked_expected_fingerprints: HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
}

fn merge_checkout_error_details_map(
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

/// 从实际已完成归位的路径集合构造回滚条目与确定性预期指纹映射（仅纳入非外部确认覆盖的合法 R3-13 路径，R4-02 / R4-03）
fn build_park_rollback_plan(
    items: &[CapturedFileUndoItem],
    actually_parked_fps: &[(Vec<u8>, CapturedWorktreeEntryFingerprint)],
    external_changed_set: &BTreeSet<&[u8]>,
) -> (
    Vec<CapturedFileUndoItem>,
    HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
) {
    let mut rb_items = Vec::new();
    let mut rb_fps = HashMap::new();
    for (raw, fp) in actually_parked_fps {
        if external_changed_set.contains(raw.as_slice()) {
            continue;
        }
        if let Some(item) = items.iter().find(|i| &i.raw_path_bytes == raw) {
            rb_items.push(item.clone());
            rb_fps.insert(raw.clone(), fp.clone());
        }
    }
    (rb_items, rb_fps)
}

/// 在独立未取消上下文中，按归位写入时的确定性指纹逐项补偿已归位路径回原 v3（R4-02 / R4-03）：
/// 若某路径当前磁盘状态偏离本次归位写入的确定性指纹（例如期间用户新保存了 v4），绝不覆盖该路径，
/// 继续独立补偿其余仍匹配的已归位路径，并分别返回已恢复与未恢复路径清单。
async fn compensate_parked_by_exact_fingerprints(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    ctx: &WriteContext,
    rollback_items: &[CapturedFileUndoItem],
    expected_fps: &HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut restored = Vec::new();
    let mut unrestored = Vec::new();
    for item in rollback_items {
        let Some(expected_fp) = expected_fps.get(&item.raw_path_bytes) else {
            unrestored.push((
                item.display_path.clone(),
                "缺少归位写入时的确定性基线指纹，已保留当前工作区文件未覆盖".to_string(),
            ));
            continue;
        };
        let mut single_fp = HashMap::with_capacity(1);
        single_fp.insert(item.raw_path_bytes.clone(), expected_fp.clone());
        // 独立无取消上下文执行单路径补偿，避免取消令牌阻断已归位编辑的安全回写
        let guard = WorktreeRestoreGuard::new(
            handle,
            session_token,
            ctx.operation_id.clone(),
            None,
            single_fp,
        );
        match restore_worktree_files_guarded_async(guard, vec![item.clone()]).await {
            Ok(_) => restored.push(item.display_path.clone()),
            Err(err) => unrestored.push((item.display_path.clone(), err.message)),
        }
    }
    (restored, unrestored)
}

/// 切回 `pre_head` 后若 Index 校验或发布失败，在独立未取消上下文中按切前推导的 `expected_after_switch`
/// 逐项核验当前工作区归属并补偿已归位路径回原 v3（绝不覆盖期间用户新写入的 v4，R4-03）
async fn compensate_parked_by_post_switch_expectations(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    ctx: &WriteContext,
    rollback_items: &[CapturedFileUndoItem],
    expected_after_switch: &HashMap<Vec<u8>, ExpectedPostSwitchWorktreeEntry>,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut restored = Vec::new();
    let mut unrestored = Vec::new();
    for item in rollback_items {
        let Some(expected_post) = expected_after_switch.get(&item.raw_path_bytes) else {
            unrestored.push((
                item.display_path.clone(),
                "缺少切回后的确定性预期基线，已保留当前工作区文件未覆盖".to_string(),
            ));
            continue;
        };
        let wt = ctx.worktree_root.clone();
        let raw = item.raw_path_bytes.clone();
        let live_fp_res =
            tokio::task::spawn_blocking(move || probe_worktree_entry_fingerprint_sync(&wt, &raw))
                .await
                .map_err(|err| AppError::internal_error(format!("探测补偿路径实时指纹任务失败: {err}")))
                .and_then(|r| r);
        let live_fp = match live_fp_res {
            Ok(fp) => fp,
            Err(err) => {
                unrestored.push((item.display_path.clone(), err.message));
                continue;
            }
        };
        if !expected_post.matches_live(&live_fp) {
            unrestored.push((
                item.display_path.clone(),
                format!(
                    "当前工作区状态（{}）已偏离切回预期（{}），可能已被用户新保存，已保留当前最新内容未覆盖",
                    live_fp.display_label(),
                    expected_post.display_label()
                ),
            ));
            continue;
        }
        let mut single_fp = HashMap::with_capacity(1);
        single_fp.insert(item.raw_path_bytes.clone(), live_fp);
        let guard = WorktreeRestoreGuard::new(
            handle,
            session_token,
            ctx.operation_id.clone(),
            None,
            single_fp,
        );
        match restore_worktree_files_guarded_async(guard, vec![item.clone()]).await {
            Ok(_) => restored.push(item.display_path.clone()),
            Err(err) => unrestored.push((item.display_path.clone(), err.message)),
        }
    }
    (restored, unrestored)
}

/// 为已归位路径补偿结果补齐结构化错误详情与可读中文说明（含实际 HEAD、已恢复路径与未恢复路径，R4-02 / R4-03）
fn enrich_park_compensation_error(
    mut primary_err: AppError,
    actual_head_label: &str,
    head_moved: bool,
    restored_paths: Vec<String>,
    unrestored: Vec<(String, String)>,
) -> AppError {
    let unrestored_paths: Vec<String> = unrestored.iter().map(|(p, _)| p.clone()).collect();
    let partial_recovery = head_moved || !unrestored_paths.is_empty();

    let mut notes = vec![format!("当前 HEAD：{actual_head_label}")];
    if !restored_paths.is_empty() {
        notes.push(format!(
            "已补偿恢复原工作区编辑：{}",
            restored_paths.join("、")
        ));
    }
    if !unrestored_paths.is_empty() {
        notes.push(format!(
            "未覆盖且保留当前盘面的路径（检测到外部修改或补偿冲突）：{}",
            unrestored_paths.join("、")
        ));
    }
    primary_err.message = format!("{}（{}）", primary_err.message, notes.join("；"));

    let mut extra = serde_json::Map::new();
    extra.insert(
        "actualHead".to_string(),
        serde_json::Value::String(actual_head_label.to_string()),
    );
    extra.insert(
        "parkedWorktreeRestoredPaths".to_string(),
        serde_json::json!(restored_paths),
    );
    extra.insert(
        "parkedWorktreeUnrestoredPaths".to_string(),
        serde_json::json!(unrestored_paths),
    );
    extra.insert(
        "partialRecovery".to_string(),
        serde_json::Value::Bool(partial_recovery),
    );
    if !unrestored.is_empty() {
        let details_list: Vec<serde_json::Value> = unrestored
            .into_iter()
            .map(|(path, reason)| serde_json::json!({ "path": path, "reason": reason }))
            .collect();
        extra.insert(
            "parkedWorktreeUnrestoredDetails".to_string(),
            serde_json::Value::Array(details_list),
        );
    }
    primary_err.details = Some(merge_checkout_error_details_map(
        primary_err.details.take(),
        extra,
    ));
    primary_err
}

impl PreparedCheckoutOverlapPlan {
    /// 若 `git switch` / `git checkout --detach`（或其前驱钩子）失败或取消，在独立未取消上下文中
    /// 依据实际 HEAD 状态与确定性归位/切回预期指纹安全补偿已归位路径，绝不覆盖用户期间新保存的内容（R4-02 / R4-03）
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn rollback_parked_worktree_verified(
        self,
        handle: &RepoHandle,
        session_token: &Arc<RepoSessionToken>,
        ctx: &WriteContext,
        pctx: &UndoProbeContext,
        primary_err: AppError,
        expected_pre_switch_head: &CapturedHeadState,
        target_pre_head: &CapturedHeadState,
    ) -> AppError {
        if self.pre_park_rollback_items.is_empty() {
            return primary_err;
        }
        match read_head_state_readonly(pctx, None).await {
            Ok(ref live_head_now) if live_head_now == expected_pre_switch_head => {
                let (restored, unrestored) = compensate_parked_by_exact_fingerprints(
                    handle,
                    session_token,
                    ctx,
                    &self.pre_park_rollback_items,
                    &self.parked_expected_fingerprints,
                )
                .await;
                enrich_park_compensation_error(
                    primary_err,
                    &live_head_now.display_label(),
                    false,
                    restored,
                    unrestored,
                )
            }
            Ok(ref live_head_now) if live_head_now == target_pre_head => {
                let (restored, unrestored) = compensate_parked_by_post_switch_expectations(
                    handle,
                    session_token,
                    ctx,
                    &self.pre_park_rollback_items,
                    &self.expected_after_switch,
                )
                .await;
                enrich_park_compensation_error(
                    primary_err,
                    &live_head_now.display_label(),
                    true,
                    restored,
                    unrestored,
                )
            }
            Ok(ref live_head_now) => {
                let unrestored: Vec<(String, String)> = self
                    .pre_park_rollback_items
                    .iter()
                    .map(|i| {
                        (
                            i.display_path.clone(),
                            format!(
                                "当前 HEAD 已变为非预期的 {}，为防止误覆写工作区已保留当前盘面",
                                live_head_now.display_label()
                            ),
                        )
                    })
                    .collect();
                enrich_park_compensation_error(
                    primary_err,
                    &live_head_now.display_label(),
                    true,
                    Vec::new(),
                    unrestored,
                )
            }
            Err(head_err) => {
                let unrestored: Vec<(String, String)> = self
                    .pre_park_rollback_items
                    .iter()
                    .map(|i| {
                        (
                            i.display_path.clone(),
                            format!("补偿前读取实际 HEAD 失败（{}），已保留当前盘面", head_err.message),
                        )
                    })
                    .collect();
                enrich_park_compensation_error(
                    primary_err,
                    "未知 HEAD",
                    true,
                    Vec::new(),
                    unrestored,
                )
            }
        }
    }

    /// 切回 `pre_head` 成功但后续 Index 校验或发布失败/取消时，在独立未取消上下文中
    /// 按切前推导的 `expected_after_switch` 保护并补偿已归位路径回原 v3（R4-03）
    pub(crate) async fn compensate_parked_after_switch_failure(
        self,
        handle: &RepoHandle,
        session_token: &Arc<RepoSessionToken>,
        ctx: &WriteContext,
        primary_err: AppError,
        switched_head: &CapturedHeadState,
    ) -> AppError {
        if self.pre_park_rollback_items.is_empty() {
            return primary_err;
        }
        let (restored, unrestored) = compensate_parked_by_post_switch_expectations(
            handle,
            session_token,
            ctx,
            &self.pre_park_rollback_items,
            &self.expected_after_switch,
        )
        .await;
        enrich_park_compensation_error(
            primary_err,
            &switched_head.display_label(),
            true,
            restored,
            unrestored,
        )
    }

    /// 切回分支并恢复 `pre_index` 之后，严格核验各重合路径磁盘当前状态等于切前推导的 `expected_after_switch`（R3-07），
    /// 确认无并发用户保存后，再带 `WorktreeRestoreGuard` 原子恢复切前工作区状态（同时受 R3-03 刷盘后发布前重验保护）
    pub(crate) async fn restore_overlapping_worktree_verified(
        self,
        handle: &RepoHandle,
        session_token: &Arc<RepoSessionToken>,
        ctx: &WriteContext,
    ) -> Result<(), AppError> {
        if self.items.is_empty() {
            return Ok(());
        }

        #[cfg(test)]
        fire_checkout_after_switch_before_overlap_hook_for_test()?;

        let wt = ctx.worktree_root.clone();
        let expected_map = self.expected_after_switch;
        let check_list: Vec<(Vec<u8>, String)> = self
            .items
            .iter()
            .map(|i| (i.raw_path_bytes.clone(), i.display_path.clone()))
            .collect();
        let op_id = ctx.operation_id.clone();
        let base_state = ctx.base_state_version;
        let base_index = ctx.base_index_version;

        // 严格核验：磁盘当前状态必须匹配从 `pre_head` 提交树推导的预期状态，绝不把切后刚读到的用户新保存当预期值（R3-07）
        let verified_live_fps = tokio::task::spawn_blocking(
            move || -> Result<HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>, AppError> {
                let mut verified = HashMap::with_capacity(check_list.len());
                for (raw, disp) in check_list {
                    let Some(expected) = expected_map.get(&raw) else {
                        return Err(AppError::stale_state(
                            format!(
                                "重合暂存路径「{disp}」缺少切前推导的预期切回基线，为防止覆盖并发修改已中止工作区恢复"
                            ),
                            Some(op_id.clone()),
                            Some(base_state),
                            Some(base_index),
                        ));
                    };
                    let live_fp = probe_worktree_entry_fingerprint_sync(&wt, &raw)?;
                    if !expected.matches_live(&live_fp) {
                        return Err(AppError::stale_state(
                            format!(
                                "切回分支后检测到重合暂存路径「{disp}」偏离预期切回状态（预期 {}，实际 {}），可能已被外部编辑器重新保存，已中止覆盖以保留最新内容，请重新预览",
                                expected.display_label(),
                                live_fp.display_label()
                            ),
                            Some(op_id.clone()),
                            Some(base_state),
                            Some(base_index),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "undo_checkout_overlap_worktree_drifted_after_switch",
                            "path": disp,
                            "requiresRePreview": true,
                        })));
                    }
                    verified.insert(raw, live_fp);
                }
                Ok(verified)
            },
        )
        .await
        .map_err(|err| AppError::internal_error(format!("核验切回后重合路径状态任务失败: {err}")))??;

        let guard = WorktreeRestoreGuard::new(
            handle,
            session_token,
            ctx.operation_id.clone(),
            ctx.cancel.clone(),
            verified_live_fps,
        );
        let _ = restore_worktree_files_guarded_async(guard, self.items).await?;
        Ok(())
    }
}

/// 从隔离暂存目录中已离线检出的文件/符号链接计算确定性的 `ExpectedPostSwitchWorktreeEntry`
fn inspect_staged_file_expected_entry_sync(
    staging_root: &Path,
    raw_path: &[u8],
    display_path: &str,
) -> Result<ExpectedPostSwitchWorktreeEntry, AppError> {
    let (rel, _) = super::fs_safe::parse_safe_worktree_components(raw_path)?;
    let full = staging_root.join(rel);
    let meta = fs::symlink_metadata(&full).map_err(|err| {
        AppError::io_error(format!(
            "读取离线检出的切回预期文件「{display_path}」元数据失败: {err}"
        ))
    })?;
    let is_reparse = platform::is_symlink_or_reparse_point(&full).map_err(|err| {
        AppError::io_error(format!(
            "检查离线检出文件「{display_path}」重解析点属性失败: {err}"
        ))
    })?;
    if meta.file_type().is_symlink() || is_reparse {
        let target = fs::read_link(&full).map_err(|err| {
            AppError::io_error(format!(
                "读取离线检出符号链接「{display_path}」目标失败: {err}"
            ))
        })?;
        return Ok(ExpectedPostSwitchWorktreeEntry::Symlink {
            target_sha256: sha256_bytes_hex(target.as_os_str().as_encoded_bytes()),
        });
    }
    if meta.file_type().is_file() {
        let mut file = fs::File::open(&full).map_err(|err| {
            AppError::io_error(format!(
                "打开离线检出预期文件「{display_path}」失败: {err}"
            ))
        })?;
        let (byte_len, content_sha256) = hash_open_file_streaming(&mut file, display_path)?;
        return Ok(ExpectedPostSwitchWorktreeEntry::RegularFile {
            byte_len,
            content_sha256,
        });
    }
    Err(AppError::invalid_input(format!(
        "离线检出预期路径「{display_path}」不是常规文件或符号链接"
    )))
}

/// 在执行 `git switch` / `git checkout --detach` 之前：
/// 1. 离线推导所有重合暂存路径切回 `pre_head` 后的唯一合法预期状态（R3-07）；
/// 2. 针对 R3-13（重合文件在切换前“暂存后又继续编辑”，工作区相对当前 `live_head` 为脏导致普通 `git switch` 误拒）：
///    在确认盘面严格等于最终重验指纹（绝不覆盖外部修改）的前提下，将其临时受控归位为当前 `live_head` 树状态，
///    并保存内存回滚备份，保证 `git switch` 顺利通过且失败时无损复原。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_checkout_overlapping_worktree_plan(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pre_head: &CapturedHeadState,
    live_head: &CapturedHeadState,
    live_head_tree_paths: &BTreeSet<Vec<u8>>,
    affected_paths: &[CheckoutAffectedPath],
    live_eval: &UndoEvaluationResult,
    allow_overwrite: bool,
    current_worktree_fps: &mut HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
    filter_disable_args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> Result<PreparedCheckoutOverlapPlan, AppError> {
    let mut items: Vec<CapturedFileUndoItem> = Vec::new();
    let mut pre_tree_paths_to_stage: Vec<Vec<u8>> = Vec::new();
    let mut expected_after_switch: HashMap<Vec<u8>, ExpectedPostSwitchWorktreeEntry> =
        HashMap::new();

    for p in affected_paths {
        let Some(ref pre_state) = p.pre_staged_worktree_state else {
            continue;
        };
        items.push(CapturedFileUndoItem {
            repo_path: crate::git::reader::encode_repo_path_bytes(&p.raw_path_bytes),
            raw_path_bytes: p.raw_path_bytes.clone(),
            display_path: p.display_path.clone(),
            is_tracked: true,
            pre_state: pre_state.clone(),
            post_fingerprint: p.post_fingerprint.clone(),
            trashed_path: None,
        });
        if p.existed_in_pre_tree {
            pre_tree_paths_to_stage.push(p.raw_path_bytes.clone());
        } else {
            expected_after_switch.insert(
                p.raw_path_bytes.clone(),
                ExpectedPostSwitchWorktreeEntry::Missing,
            );
        }
    }

    if items.is_empty() {
        return Ok(PreparedCheckoutOverlapPlan {
            items,
            expected_after_switch,
            pre_park_rollback_items: Vec::new(),
            parked_expected_fingerprints: HashMap::new(),
        });
    }

    // 1. 离线从 `pre_head` 提交树检出全部存在的重合路径，计算确定性预期切回状态（R3-07）
    if !pre_tree_paths_to_stage.is_empty() {
        let pre_oid = pre_head.oid().ok_or_else(|| {
            AppError::internal_error("重合暂存路径标记存在于原提交树，但原 HEAD 缺少有效 OID")
        })?;
        let staged_pre = StagedWorktreeFiles::stage_from_commit_tree(
            runner,
            ctx,
            pre_oid,
            &pre_tree_paths_to_stage,
            filter_disable_args,
            extra_envs,
        )
        .await?;
        let staging_root = staged_pre.staging_worktree_root().to_path_buf();
        let pairs: Vec<(Vec<u8>, String)> = pre_tree_paths_to_stage
            .iter()
            .map(|r| (r.clone(), String::from_utf8_lossy(r).into_owned()))
            .collect();
        let computed = tokio::task::spawn_blocking(
            move || -> Result<Vec<(Vec<u8>, ExpectedPostSwitchWorktreeEntry)>, AppError> {
                let mut out = Vec::with_capacity(pairs.len());
                for (raw, disp) in pairs {
                    let exp = inspect_staged_file_expected_entry_sync(&staging_root, &raw, &disp)?;
                    out.push((raw, exp));
                }
                Ok(out)
            },
        )
        .await
        .map_err(|err| AppError::internal_error(format!("计算切回预期状态任务失败: {err}")))??;
        drop(staged_pre);
        for (raw, exp) in computed {
            expected_after_switch.insert(raw, exp);
        }
    }

    // 2. R3-13：检查重合路径中是否存在相对当前 `live_head` 为脏的文件（例如切前暂存 v2 后又在工作区编辑为 v3）
    //    先离线比对当前盘面与 `live_head` 树版本；对确实为脏且未被外部改动（或已被清理后仍需归位）的路径，
    //    在严格核验实时指纹不变的前提下受控归位为 `live_head` 树版本，并保留内存回滚备份。
    let mut live_tree_check_paths: Vec<Vec<u8>> = Vec::new();
    let mut missing_in_live_tree_paths: Vec<Vec<u8>> = Vec::new();
    for item in &items {
        if live_head_tree_paths.contains(&item.raw_path_bytes) {
            live_tree_check_paths.push(item.raw_path_bytes.clone());
        } else {
            missing_in_live_tree_paths.push(item.raw_path_bytes.clone());
        }
    }

    let mut need_park_to_live_tree: Vec<Vec<u8>> = Vec::new();
    let mut need_park_remove: Vec<Vec<u8>> = Vec::new();
    let mut staged_live_for_park: Option<StagedWorktreeFiles> = None;

    if !live_tree_check_paths.is_empty() {
        if let Some(live_oid) = live_head.oid() {
            let staged_live = StagedWorktreeFiles::stage_from_commit_tree(
                runner,
                ctx,
                live_oid,
                &live_tree_check_paths,
                filter_disable_args,
                extra_envs,
            )
            .await?;
            let staging_root = staged_live.staging_worktree_root().to_path_buf();
            let check_pairs: Vec<(Vec<u8>, String, Option<CapturedWorktreeEntryFingerprint>)> =
                live_tree_check_paths
                    .iter()
                    .map(|r| {
                        (
                            r.clone(),
                            String::from_utf8_lossy(r).into_owned(),
                            current_worktree_fps.get(r).cloned(),
                        )
                    })
                    .collect();
            let dirty_rel_live = tokio::task::spawn_blocking(
                move || -> Result<Vec<Vec<u8>>, AppError> {
                    let mut dirty = Vec::new();
                    for (raw, disp, cur_fp_opt) in check_pairs {
                        let live_tree_exp =
                            inspect_staged_file_expected_entry_sync(&staging_root, &raw, &disp)?;
                        let matches_live_tree = cur_fp_opt
                            .as_ref()
                            .is_some_and(|fp| live_tree_exp.matches_live(fp));
                        if !matches_live_tree {
                            dirty.push(raw);
                        }
                    }
                    Ok(dirty)
                },
            )
            .await
            .map_err(|err| AppError::internal_error(format!("比对重合路径与当前树状态任务失败: {err}")))??;

            if !dirty_rel_live.is_empty() {
                need_park_to_live_tree = dirty_rel_live;
                // 若只需归位其中部分路径，重新仅暂存需要归位的子集；若全集则直接复用 staged_live
                if need_park_to_live_tree.len() == live_tree_check_paths.len() {
                    staged_live_for_park = Some(staged_live);
                } else {
                    drop(staged_live);
                    staged_live_for_park = Some(
                        StagedWorktreeFiles::stage_from_commit_tree(
                            runner,
                            ctx,
                            live_oid,
                            &need_park_to_live_tree,
                            filter_disable_args,
                            extra_envs,
                        )
                        .await?,
                    );
                }
            }
        }
    }

    for raw in missing_in_live_tree_paths {
        let is_missing_now = matches!(
            current_worktree_fps.get(&raw),
            Some(CapturedWorktreeEntryFingerprint::Missing)
        );
        if !is_missing_now {
            need_park_remove.push(raw);
        }
    }

    let external_changed_set: BTreeSet<&[u8]> = live_eval
        .external_worktree_targets_changed
        .iter()
        .map(Vec::as_slice)
        .collect();

    // R4-01：在执行任何工作区归位写入前，严格核验每条待归位路径的当前工作区内容归属：
    // 除非该路径属于用户已显式确认覆盖（allow_overwrite）的外部修改，否则当前磁盘实时指纹必须与写前捕获状态
    // （pre_staged_worktree_state）100% 匹配，绝不静默归位并覆盖 post-checkout Hook 或外部新写入的版本！
    for raw in need_park_to_live_tree
        .iter()
        .chain(need_park_remove.iter())
    {
        let Some(item) = items.iter().find(|i| &i.raw_path_bytes == raw) else {
            continue;
        };
        if external_changed_set.contains(raw.as_slice()) {
            if !allow_overwrite {
                return Err(AppError::stale_state(
                    format!(
                        "重合暂存路径「{}」存在未确认的外部工作区修改，已拒绝自动归位以保护当前内容",
                        item.display_path
                    ),
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                ));
            }
            continue;
        }
        let matches_pre_state = current_worktree_fps
            .get(raw)
            .is_some_and(|live_fp| worktree_state_matches_live_fingerprint(&item.pre_state, live_fp));
        if !matches_pre_state {
            return Err(AppError::stale_state(
                format!(
                    "重合暂存路径「{}」当前工作区内容与切换前捕获的写前状态不一致（可能由 post-checkout Hook 或外部改写），为防止静默覆盖最新工作区内容已拒绝自动归位",
                    item.display_path
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_checkout_overlap_park_ownership_mismatch",
                "path": item.display_path,
                "requiresRePreview": true,
            })));
        }
    }

    // R4-02 & R4-03：逐项追踪实际完成归位的路径与本次归位写入时的确定性指纹；
    // 任意中途取消、外部漂移或失败立即通过独立未取消上下文补偿已归位路径，绝不重读磁盘作为回滚许可基线！
    let mut actually_parked_fps: Vec<(Vec<u8>, CapturedWorktreeEntryFingerprint)> = Vec::new();

    if let Some(staged_live) = staged_live_for_park {
        let guard = WorktreeRestoreGuard::new(
            handle,
            session_token,
            ctx.operation_id.clone(),
            ctx.cancel.clone(),
            current_worktree_fps.clone(),
        );
        let (published_entries, step1_err) = staged_live
            .publish_staged_entries_tracking_progress(guard)
            .await?;
        actually_parked_fps.extend(published_entries);
        if let Some(primary_err) = step1_err {
            let (rb_items, rb_fps) =
                build_park_rollback_plan(&items, &actually_parked_fps, &external_changed_set);
            if !rb_items.is_empty() {
                let (restored, unrestored) = compensate_parked_by_exact_fingerprints(
                    handle,
                    session_token,
                    ctx,
                    &rb_items,
                    &rb_fps,
                )
                .await;
                return Err(enrich_park_compensation_error(
                    primary_err,
                    &live_head.display_label(),
                    false,
                    restored,
                    unrestored,
                ));
            }
            return Err(primary_err);
        }
    }

    if !need_park_remove.is_empty() {
        let guard = WorktreeRestoreGuard::new(
            handle,
            session_token,
            ctx.operation_id.clone(),
            ctx.cancel.clone(),
            current_worktree_fps.clone(),
        );
        let (removed_entries, step2_err) =
            remove_worktree_paths_guarded_tracking_progress(guard, need_park_remove, true).await?;
        actually_parked_fps.extend(removed_entries);
        if let Some(primary_err) = step2_err {
            let (rb_items, rb_fps) =
                build_park_rollback_plan(&items, &actually_parked_fps, &external_changed_set);
            if !rb_items.is_empty() {
                let (restored, unrestored) = compensate_parked_by_exact_fingerprints(
                    handle,
                    session_token,
                    ctx,
                    &rb_items,
                    &rb_fps,
                )
                .await;
                return Err(enrich_park_compensation_error(
                    primary_err,
                    &live_head.display_label(),
                    false,
                    restored,
                    unrestored,
                ));
            }
            return Err(primary_err);
        }
    }

    // R4-02：直接基于归位写入时的确定性指纹构造回滚基线，严禁批量完成后重新读取磁盘，
    // 防止归位完成至 switch 失败回滚窗口期间用户新保存的 v4 被误当基线并用旧 v3 覆盖！
    let (pre_park_rollback_items, parked_expected_fingerprints) =
        build_park_rollback_plan(&items, &actually_parked_fps, &external_changed_set);
    for (raw, fp) in actually_parked_fps {
        current_worktree_fps.insert(raw, fp);
    }

    Ok(PreparedCheckoutOverlapPlan {
        items,
        expected_after_switch,
        pre_park_rollback_items,
        parked_expected_fingerprints,
    })
}

/// 归位路径辅助：从提交树条目列表提取路径集合
pub(crate) fn tree_entry_path_set(entries: &[(Vec<u8>, u32, String)]) -> BTreeSet<Vec<u8>> {
    entries.iter().map(|(p, _, _)| p.clone()).collect()
}
