//! Merge / Hard Reset 工作区范围证明、祖先普通文件阻挡检测与隔离暂存区一次发布引擎（R2-05 / R2-06 / R2-15 / R2-17）
//!
//! 关键安全保证：
//! - 区分路径真正缺失与“祖先段被普通文件占用”（例如恢复 `d/f` 时磁盘存在用户新建的普通文件 `d`），
//!   祖先普通文件若不在本次操作的精确可移除集合内，预览硬阻断、执行零删除（R2-05）；
//! - 文件↔目录类型转换（例如恢复文件 `node` 时磁盘存在目录 `node/`）：仅当该目录树下 100% 全部非目录叶节点均属于
//!   本次操作精确可移除集合且无额外未跟踪文件（如 `node/private`）或嵌套 `.git` 时才放行；存在任何范围外条目即硬阻断（R2-05）；
//! - 从提交树或预恢复索引恢复工作区文件时，先在独占隔离暂存目录中离线、禁外部过滤器地一次性准备好全部目标文件，
//!   随后合并去重（确保每个目标路径只向真实工作区发布一次，绝不先 `checkout-index` 再二次覆写）并通过 `WorktreeRestoreGuard`
//!   逐项复核取消态、会话态、物理身份与预期指纹后流式 O(1) 原子发布（R2-06 / R2-15 / R2-17）。

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::env_fix::ProcessRunner;
use crate::git::cli_writer::{path_for_git_env, run_command_with_stdin_file};
use crate::git::reader;
use crate::ipc::AppError;
use crate::platform::{self, ExclusiveTempDir, FileIdentity};
use crate::repo_manager::WriteContext;

use super::fs_safe::{
    ensure_safe_parent_pinned_for_write, ensure_symlink_target_within_worktree,
    hash_open_file_streaming, parse_safe_worktree_components, probe_worktree_entry_fingerprint_sync,
    restore_single_worktree_entry_state_sync, restore_symlink_entry_atomic_nofollow,
    GuardedWorktreeBatchOutcome, WorktreeRestoreGuard,
};
use super::git_exec::{
    build_local_undo_write_git_command_with_filters, run_local_undo_write_git_with_filters_and_env,
    UNDO_WRITE_TIMEOUT,
};
use super::types::{
    CapturedFileUndoItem, CapturedWorktreeEntryFingerprint, CapturedWorktreeEntryState,
};

/// 仅测试用：在批量隔离工作区发布每项之前触发的可控同步屏障（用于复现两项发布之间重新保存/取消/关仓，R2-06）
#[cfg(test)]
type WorktreePublishItemHook = Box<dyn FnMut(&str) + Send + 'static>;

#[cfg(test)]
static WORKTREE_PUBLISH_ITEM_HOOK: std::sync::Mutex<Option<WorktreePublishItemHook>> =
    std::sync::Mutex::new(None);

/// 仅测试用：位于内存备份/暂存文件刷盘完成之后、原子替换发布目标之前触发（用于复现 R3-03 刷盘后发布前原地重新保存）
#[cfg(test)]
static WORKTREE_AFTER_TEMP_SYNCED_HOOK: std::sync::Mutex<Option<WorktreePublishItemHook>> =
    std::sync::Mutex::new(None);

/// 仅测试用：位于 Hard Reset 离线隔离检出工作区文件阶段触发（用于复现 R3-20 准备阶段取消或磁盘写入失败）
#[cfg(test)]
type WorktreeStageHook = Box<dyn FnOnce() -> Result<(), AppError> + Send + 'static>;

#[cfg(test)]
static WORKTREE_STAGE_FROM_INDEX_HOOK: std::sync::Mutex<Option<WorktreeStageHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_worktree_publish_item_hook_for_test(hook: Option<WorktreePublishItemHook>) {
    let mut g = WORKTREE_PUBLISH_ITEM_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

#[cfg(test)]
pub(crate) fn fire_worktree_publish_item_hook_for_test(display_path: &str) {
    let mut g = WORKTREE_PUBLISH_ITEM_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(ref mut f) = *g {
        f(display_path);
    }
}

#[cfg(test)]
pub(crate) fn set_worktree_after_temp_synced_hook_for_test(hook: Option<WorktreePublishItemHook>) {
    let mut g = WORKTREE_AFTER_TEMP_SYNCED_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

#[cfg(test)]
pub(crate) fn fire_worktree_after_temp_synced_hook_for_test(display_path: &str) {
    let mut g = WORKTREE_AFTER_TEMP_SYNCED_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(ref mut f) = *g {
        f(display_path);
    }
}

#[cfg(test)]
pub(crate) fn set_worktree_stage_from_index_hook_for_test(hook: Option<WorktreeStageHook>) {
    let mut g = WORKTREE_STAGE_FROM_INDEX_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

/// 生成大小写不敏感卷的路径折叠比较键（零平台条件分支，供 R3-05 / R3-19 复用）
pub(crate) fn fold_case_insensitive_path_key(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).to_lowercase()
}

/// 检测在大小写不敏感卷上，待恢复的目标路径集合内部是否存在仅大小写不同而互相碰撞的路径（R3-19）
pub(crate) fn detect_case_insensitive_restore_collisions(
    worktree_root: &Path,
    restore_targets: &[Vec<u8>],
) -> Option<(String, String)> {
    if platform::is_dir_case_sensitive(worktree_root) || restore_targets.len() < 2 {
        return None;
    }
    let mut seen: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for raw in restore_targets {
        let key = fold_case_insensitive_path_key(raw);
        if let Some(prev) = seen.get(&key) {
            if prev != raw {
                return Some((
                    String::from_utf8_lossy(prev).into_owned(),
                    String::from_utf8_lossy(raw).into_owned(),
                ));
            }
        } else {
            seen.insert(key, raw.clone());
        }
    }
    None
}

/// 在大小写不敏感卷上，收集与 `removed_paths` 互为大小写别名（不同字节但同一折叠键）的待恢复目标路径（R3-19）
pub(crate) fn collect_case_alias_targets_for_removed_paths(
    worktree_root: &Path,
    removed_paths: &[Vec<u8>],
    restore_targets: &[Vec<u8>],
) -> Vec<Vec<u8>> {
    if platform::is_dir_case_sensitive(worktree_root)
        || removed_paths.is_empty()
        || restore_targets.is_empty()
    {
        return Vec::new();
    }
    let removed_keys: BTreeSet<String> = removed_paths
        .iter()
        .map(|p| fold_case_insensitive_path_key(p))
        .collect();
    let removed_exact: BTreeSet<&[u8]> = removed_paths.iter().map(Vec::as_slice).collect();
    let mut aliases = Vec::new();
    for target in restore_targets {
        if !removed_exact.contains(target.as_slice())
            && removed_keys.contains(&fold_case_insensitive_path_key(target))
        {
            aliases.push(target.clone());
        }
    }
    aliases.sort();
    aliases.dedup();
    aliases
}

/// 探测待恢复路径 `raw_path_bytes` 的严格祖先中是否存在非目录普通文件/符号链接阻挡（R2-05）：
/// - 若存在符号链接/重解析点祖先，立即返回安全错误；
/// - 若某严格祖先为常规文件或特殊非目录文件，返回 `Ok(Some((ancestor_raw_bytes, fingerprint)))`；
/// - 否则返回 `Ok(None)`。
pub(crate) fn probe_ancestor_file_blocker_sync(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
) -> Result<Option<(Vec<u8>, CapturedWorktreeEntryFingerprint)>, AppError> {
    let display_path = String::from_utf8_lossy(raw_path_bytes).into_owned();
    let (_, segments) = parse_safe_worktree_components(raw_path_bytes)?;
    if segments.len() <= 1 {
        return Ok(None);
    }
    let canon_root = fs::canonicalize(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "规范化工作区根目录 '{}' 失败: {err}",
            worktree_root.display()
        ))
    })?;
    let mut cursor = canon_root.clone();
    let mut anc_raw = Vec::new();
    for seg in &segments[..segments.len() - 1] {
        if !anc_raw.is_empty() {
            anc_raw.push(b'/');
        }
        anc_raw.extend_from_slice(seg.as_encoded_bytes());
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let is_reparse = platform::is_symlink_or_reparse_point(&cursor).map_err(|err| {
                    AppError::io_error(format!(
                        "检查路径「{display_path}」祖先重解析点属性失败: {err}"
                    ))
                })?;
                if meta.file_type().is_symlink() || is_reparse {
                    return Err(AppError::invalid_input(format!(
                        "路径「{display_path}」的祖先目录包含符号链接或重解析点，已拒绝操作以防仓外逃逸"
                    )));
                }
                if !meta.file_type().is_dir() {
                    let fp = probe_worktree_entry_fingerprint_sync(&canon_root, &anc_raw)?;
                    return Ok(Some((anc_raw, fp)));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "检查路径「{display_path}」祖先元数据失败: {err}"
                )));
            }
        }
    }
    Ok(None)
}

/// 递归证明磁盘目录 `dir_raw_path` 仅包含属于 `allowed_removable_paths` 的受控节点，
/// 不含任何额外未跟踪/外部用户文件（例如 `node/private`）、多余空子目录或嵌套 `.git`（R2-05）
pub(crate) fn verify_directory_only_contains_allowed_paths_sync(
    worktree_root: &Path,
    dir_raw_path: &[u8],
    allowed_removable_paths: &BTreeSet<Vec<u8>>,
) -> Result<(), String> {
    let dir_display = String::from_utf8_lossy(dir_raw_path);
    let (_, segments) = parse_safe_worktree_components(dir_raw_path).map_err(|e| e.message)?;
    let canon_root = fs::canonicalize(worktree_root)
        .map_err(|err| format!("规范化工作区根目录失败: {err}"))?;

    let mut root_full = canon_root.clone();
    for seg in &segments {
        root_full.push(seg);
        let meta = fs::symlink_metadata(&root_full)
            .map_err(|err| format!("检查目录「{dir_display}」元数据失败: {err}"))?;
        let is_reparse = platform::is_symlink_or_reparse_point(&root_full)
            .map_err(|err| format!("检查目录「{dir_display}」重解析点属性失败: {err}"))?;
        if meta.file_type().is_symlink() || is_reparse || !meta.file_type().is_dir() {
            return Err(format!("路径「{dir_display}」不是受控仓内常规目录"));
        }
    }

    // 预计算允许移除集合对应的合法目录前缀集合
    let mut allowed_dir_prefixes: BTreeSet<Vec<u8>> = BTreeSet::new();
    for p in allowed_removable_paths {
        let mut idx = 0usize;
        while let Some(slash) = p[idx..].iter().position(|&b| b == b'/') {
            let end = idx + slash;
            allowed_dir_prefixes.insert(p[..end].to_vec());
            idx = end + 1;
        }
    }
    if !allowed_dir_prefixes.contains(dir_raw_path) {
        return Err(format!(
            "目录「{dir_display}」不包含本次操作可移除的受控路径"
        ));
    }

    let mut stack: Vec<(Vec<u8>, PathBuf)> = vec![(dir_raw_path.to_vec(), root_full)];
    while let Some((cur_raw, cur_full)) = stack.pop() {
        let rd = fs::read_dir(&cur_full).map_err(|err| {
            format!(
                "扫描目录「{}」内容失败: {err}",
                String::from_utf8_lossy(&cur_raw)
            )
        })?;
        for entry_res in rd {
            let entry = entry_res.map_err(|err| {
                format!(
                    "遍历目录「{}」子项失败: {err}",
                    String::from_utf8_lossy(&cur_raw)
                )
            })?;
            let name = entry.file_name();
            let name_bytes = name.as_encoded_bytes();
            if name_bytes.eq_ignore_ascii_case(b".git") {
                return Err(format!(
                    "目录「{}」内包含嵌套 Git 仓库标记 .git",
                    String::from_utf8_lossy(&cur_raw)
                ));
            }
            let mut child_raw = Vec::with_capacity(cur_raw.len() + 1 + name_bytes.len());
            child_raw.extend_from_slice(&cur_raw);
            child_raw.push(b'/');
            child_raw.extend_from_slice(name_bytes);
            let child_full = cur_full.join(&name);
            let child_disp = String::from_utf8_lossy(&child_raw);

            let meta = fs::symlink_metadata(&child_full)
                .map_err(|err| format!("读取子项「{child_disp}」元数据失败: {err}"))?;
            let is_reparse = platform::is_symlink_or_reparse_point(&child_full)
                .map_err(|err| format!("检查子项「{child_disp}」重解析点属性失败: {err}"))?;
            if !meta.file_type().is_symlink() && !is_reparse && meta.file_type().is_dir() {
                if !allowed_dir_prefixes.contains(&child_raw) {
                    return Err(format!(
                        "目录包含恢复范围外的子目录「{child_disp}」"
                    ));
                }
                stack.push((child_raw, child_full));
            } else if !allowed_removable_paths.contains(&child_raw) {
                return Err(format!(
                    "目录包含恢复范围外的额外文件或条目「{child_disp}」"
                ));
            }
        }
    }

    Ok(())
}

/// 在独占隔离暂存目录中离线检出指定树或索引中的路径列表（全程绝不触碰真实工作区，禁外部过滤器，R2-06 / R2-15）
pub(crate) struct StagedWorktreeFiles {
    _tmp_dir: ExclusiveTempDir,
    staging_wt: PathBuf,
    staged_paths: BTreeSet<Vec<u8>>,
}

impl StagedWorktreeFiles {
    /// 将指定提交树 `source_oid` 下的 `paths` 离线检出到独占隔离暂存目录（用于 Merge 恢复，R2-06 / R2-15）
    pub(crate) async fn stage_from_commit_tree(
        runner: &ProcessRunner,
        ctx: &WriteContext,
        source_oid: &str,
        paths: &[Vec<u8>],
        filter_disable_args: &[OsString],
        extra_envs: &[(OsString, OsString)],
    ) -> Result<Self, AppError> {
        let (tmp_dir, staging_wt, tmp_idx, stdin_file, staged_paths) =
            prepare_staging_dir_and_stdin("turret-undo-stage-tree", paths).await?;
        let env_override = [
            (OsString::from("GIT_INDEX_FILE"), path_for_git_env(&tmp_idx)),
            (
                OsString::from("GIT_WORK_TREE"),
                path_for_git_env(&staging_wt),
            ),
        ];

        // 1. 将目标提交树读入临时索引（不触碰真实工作区与真实 Index）
        let read_tree_args = [OsString::from("read-tree"), OsString::from(source_oid)];
        run_local_undo_write_git_with_filters_and_env(
            runner,
            ctx,
            &read_tree_args,
            filter_disable_args,
            extra_envs,
            &env_override,
            "在隔离临时索引加载原提交树",
        )
        .await?;

        // 2. 从临时索引将所需路径离线检出至隔离暂存目录
        run_checkout_index_into_staging(
            runner,
            ctx,
            &staging_wt,
            &tmp_idx,
            stdin_file,
            filter_disable_args,
            extra_envs,
        )
        .await?;

        Ok(Self {
            _tmp_dir: tmp_dir,
            staging_wt,
            staged_paths,
        })
    }

    /// 返回隔离暂存工作区根目录路径（供离线计算预期切回指纹使用，R3-07）
    pub(crate) fn staging_worktree_root(&self) -> &Path {
        &self.staging_wt
    }

    /// 从指定的已验证不可变临时索引文件（在修改真实 HEAD 与真实 Index 之前）将 `paths` 离线检出到独占隔离暂存目录（用于 Hard Reset 恢复，R2-06 / R2-15 / R3-20）
    pub(crate) async fn stage_from_index_file(
        runner: &ProcessRunner,
        ctx: &WriteContext,
        index_file: &Path,
        paths: &[Vec<u8>],
        filter_disable_args: &[OsString],
        extra_envs: &[(OsString, OsString)],
    ) -> Result<Self, AppError> {
        #[cfg(test)]
        {
            let hook = WORKTREE_STAGE_FROM_INDEX_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(f) = hook {
                f()?;
            }
        }

        let (tmp_dir, staging_wt, _unused_idx, stdin_file, staged_paths) =
            prepare_staging_dir_and_stdin("turret-undo-stage-idx", paths).await?;

        run_checkout_index_into_staging(
            runner,
            ctx,
            &staging_wt,
            index_file,
            stdin_file,
            filter_disable_args,
            extra_envs,
        )
        .await?;

        Ok(Self {
            _tmp_dir: tmp_dir,
            staging_wt,
            staged_paths,
        })
    }

    /// 逐项带取消/会话/物理身份/精确指纹重验，将所有已暂存文件与捕获内存备份合并去重后，
    /// 对每个目标路径仅原子发布一次，并返回实际修改了磁盘的路径集合（供精确计算 `overwroteExternalChanges`，R2-06 / R2-17）
    pub(crate) async fn publish_all_once_guarded(
        self,
        guard: WorktreeRestoreGuard,
        captured_overrides: Vec<CapturedFileUndoItem>,
    ) -> Result<Vec<Vec<u8>>, AppError> {
        tokio::task::spawn_blocking(move || -> Result<Vec<Vec<u8>>, AppError> {
            // 统一合并去重：若某路径同时在 captured_overrides（写前脏备份）与 staged_paths 中，仅发布一次 captured_overrides！
            enum SingleTarget {
                Captured(Box<CapturedFileUndoItem>),
                Staged {
                    raw_path_bytes: Vec<u8>,
                    display_path: String,
                    staged_full_path: PathBuf,
                },
            }

            let mut plan_map: BTreeMap<Vec<u8>, SingleTarget> = BTreeMap::new();
            for raw in &self.staged_paths {
                let (rel, _) = parse_safe_worktree_components(raw)?;
                let staged_full_path = self.staging_wt.join(rel);
                let display_path = String::from_utf8_lossy(raw).into_owned();
                plan_map.insert(
                    raw.clone(),
                    SingleTarget::Staged {
                        raw_path_bytes: raw.clone(),
                        display_path,
                        staged_full_path,
                    },
                );
            }
            for item in captured_overrides {
                plan_map.insert(item.raw_path_bytes.clone(), SingleTarget::Captured(Box::new(item)));
            }

            let ordered_targets: Vec<SingleTarget> = plan_map.into_values().collect();
            let display_all: Vec<String> = ordered_targets
                .iter()
                .map(|t| match t {
                    SingleTarget::Captured(c) => c.display_path.clone(),
                    SingleTarget::Staged { display_path, .. } => display_path.clone(),
                })
                .collect();

            let mut completed_displays = Vec::with_capacity(ordered_targets.len());
            let mut mutated_paths: Vec<Vec<u8>> = Vec::new();

            for (idx, target) in ordered_targets.into_iter().enumerate() {
                let remaining = &display_all[idx + 1..];
                let display_path = &display_all[idx];

                #[cfg(test)]
                fire_worktree_publish_item_hook_for_test(display_path);

                guard.check_pre_item(display_path, &completed_displays, remaining)?;

                match target {
                    SingleTarget::Captured(boxed_item) => {
                        let item = *boxed_item;
                        let live_fp = guard.verify_item_fingerprint_unchanged(
                            &item.raw_path_bytes,
                            &item.display_path,
                            &completed_displays,
                            remaining,
                        )?;
                        let mutated = restore_single_worktree_entry_state_sync(
                            &guard,
                            &item.raw_path_bytes,
                            &item.display_path,
                            item.pre_state,
                            &live_fp,
                            &completed_displays,
                            remaining,
                        )?;
                        if mutated {
                            mutated_paths.push(item.raw_path_bytes);
                        }
                        completed_displays.push(item.display_path);
                    }
                    SingleTarget::Staged {
                        raw_path_bytes,
                        display_path,
                        staged_full_path,
                    } => {
                        let live_fp = guard.verify_item_fingerprint_unchanged(
                            &raw_path_bytes,
                            &display_path,
                            &completed_displays,
                            remaining,
                        )?;
                        let mutated = publish_staged_entry_streaming_atomic_sync(
                            &guard,
                            &raw_path_bytes,
                            &display_path,
                            &staged_full_path,
                            &live_fp,
                            &completed_displays,
                            remaining,
                        )?;
                        if mutated {
                            mutated_paths.push(raw_path_bytes);
                        }
                        completed_displays.push(display_path);
                    }
                }
            }

            Ok(mutated_paths)
        })
        .await
        .map_err(|err| AppError::internal_error(format!("等待隔离暂存区批量发布任务失败: {err}")))?
    }

    /// 逐项带取消/会话/物理身份/指纹重验将隔离暂存目录中的文件发布至工作区，并实时记录每条实际落盘路径的确定性发布指纹（R4-02 / R4-03）。
    /// 即使中途因取消、漂移或 I/O 错误停止，仍会完整返回已落盘的路径与确定性指纹集合及首个错误，供调用方执行受指纹保护的补偿回滚，
    /// 绝不在批量完成后重新读取磁盘作为回滚许可基线。
    pub(crate) async fn publish_staged_entries_tracking_progress(
        self,
        guard: WorktreeRestoreGuard,
    ) -> Result<GuardedWorktreeBatchOutcome, AppError> {
        tokio::task::spawn_blocking(
            move || -> Result<GuardedWorktreeBatchOutcome, AppError> {
                let mut ordered_targets: Vec<(Vec<u8>, String, PathBuf)> =
                    Vec::with_capacity(self.staged_paths.len());
                for raw in &self.staged_paths {
                    let (rel, _) = parse_safe_worktree_components(raw)?;
                    let staged_full_path = self.staging_wt.join(rel);
                    let display_path = String::from_utf8_lossy(raw).into_owned();
                    ordered_targets.push((raw.clone(), display_path, staged_full_path));
                }

                let display_all: Vec<String> = ordered_targets
                    .iter()
                    .map(|(_, disp, _)| disp.clone())
                    .collect();
                let mut completed_displays = Vec::with_capacity(ordered_targets.len());
                let mut published_entries: Vec<(Vec<u8>, CapturedWorktreeEntryFingerprint)> =
                    Vec::new();

                for (idx, (raw_path_bytes, display_path, staged_full_path)) in
                    ordered_targets.into_iter().enumerate()
                {
                    let remaining = &display_all[idx + 1..];

                    #[cfg(test)]
                    fire_worktree_publish_item_hook_for_test(&display_path);

                    if let Err(err) =
                        guard.check_pre_item(&display_path, &completed_displays, remaining)
                    {
                        return Ok((published_entries, Some(err)));
                    }
                    let live_fp = match guard.verify_item_fingerprint_unchanged(
                        &raw_path_bytes,
                        &display_path,
                        &completed_displays,
                        remaining,
                    ) {
                        Ok(fp) => fp,
                        Err(err) => return Ok((published_entries, Some(err))),
                    };
                    match publish_staged_entry_streaming_atomic_with_fp_sync(
                        &guard,
                        &raw_path_bytes,
                        &display_path,
                        &staged_full_path,
                        &live_fp,
                        &completed_displays,
                        remaining,
                    ) {
                        Ok(Some(published_fp)) => {
                            published_entries.push((raw_path_bytes, published_fp));
                            completed_displays.push(display_path);
                        }
                        Ok(None) => {
                            completed_displays.push(display_path);
                        }
                        Err(err) => {
                            return Ok((published_entries, Some(err)));
                        }
                    }
                }

                Ok((published_entries, None))
            },
        )
        .await
        .map_err(|err| AppError::internal_error(format!("等待隔离暂存区进度追踪发布任务失败: {err}")))?
    }
}

async fn prepare_staging_dir_and_stdin(
    prefix: &str,
    paths: &[Vec<u8>],
) -> Result<(ExclusiveTempDir, PathBuf, PathBuf, fs::File, BTreeSet<Vec<u8>>), AppError> {
    let mut staged_set = BTreeSet::new();
    let mut nul_buf = Vec::new();
    for p in paths {
        if staged_set.insert(p.clone()) {
            nul_buf.extend_from_slice(p);
            nul_buf.push(0);
        }
    }
    let prefix_owned = prefix.to_string();
    tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let tmp_dir = ExclusiveTempDir::new(&prefix_owned)
            .map_err(|err| AppError::io_error(format!("创建隔离工作区暂存目录失败: {err}")))?;
        let staging_wt = tmp_dir.path().join("wt");
        platform::create_private_dir_exclusive(&staging_wt)
            .map_err(|err| AppError::io_error(format!("创建隔离工作区子目录失败: {err}")))?;
        let tmp_idx = tmp_dir.path().join("stage.index");
        let list_path = tmp_dir.path().join("paths.nul");
        let mut f = platform::create_private_file_new(&list_path)
            .map_err(|err| AppError::io_error(format!("创建隔离检出路径清单失败: {err}")))?;
        f.write_all(&nul_buf)
            .map_err(|err| AppError::io_error(format!("写入隔离检出路径清单失败: {err}")))?;
        drop(f);
        let read_file = fs::File::open(&list_path)
            .map_err(|err| AppError::io_error(format!("打开隔离检出路径清单失败: {err}")))?;
        Ok((tmp_dir, staging_wt, tmp_idx, read_file, staged_set))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备隔离暂存目录任务失败: {err}")))?
}

#[allow(clippy::too_many_arguments)]
async fn run_checkout_index_into_staging(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    staging_wt: &Path,
    index_file: &Path,
    stdin_file: fs::File,
    filter_disable_args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let mut prefix_arg = OsString::from("--prefix=");
    let mut wt_with_sep = staging_wt.as_os_str().to_os_string();
    wt_with_sep.push(std::path::MAIN_SEPARATOR_STR);
    prefix_arg.push(path_for_git_env(Path::new(&wt_with_sep)));

    let env_override = [
        (
            OsString::from("GIT_INDEX_FILE"),
            path_for_git_env(index_file),
        ),
        (
            OsString::from("GIT_WORK_TREE"),
            path_for_git_env(staging_wt),
        ),
    ];
    let mut cmd = build_local_undo_write_git_command_with_filters(
        runner,
        ctx,
        &[
            OsString::from("--literal-pathspecs"),
            OsString::from("checkout-index"),
            OsString::from("-f"),
            prefix_arg,
            OsString::from("-z"),
            OsString::from("--stdin"),
        ],
        filter_disable_args,
        extra_envs,
        &env_override,
    )?;
    cmd.current_dir(staging_wt);
    let out = run_command_with_stdin_file(
        &ctx.env_state,
        cmd,
        stdin_file,
        ctx.cancel.as_ref(),
        Some(UNDO_WRITE_TIMEOUT),
    )
    .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "在隔离暂存目录准备恢复文件已取消（真实工作区完好未动）",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            "在隔离暂存目录准备恢复文件失败（真实工作区完好未动）",
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}

/// 将隔离暂存目录中准备好的单个文件或符号链接以 O(1) 流式原子替换发布到真实工作区（不覆写目录，已达目标状态时跳过写入）
#[allow(clippy::too_many_arguments)]
fn publish_staged_entry_streaming_atomic_sync(
    guard: &WorktreeRestoreGuard,
    raw_path_bytes: &[u8],
    display_path: &str,
    staged_full_path: &Path,
    live_fp: &CapturedWorktreeEntryFingerprint,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<bool, AppError> {
    publish_staged_entry_streaming_atomic_with_fp_sync(
        guard,
        raw_path_bytes,
        display_path,
        staged_full_path,
        live_fp,
        completed_paths,
        remaining_paths,
    )
    .map(|opt| opt.is_some())
}

/// 将隔离暂存目录中准备好的单个文件或符号链接流式原子发布到真实工作区，并在实际写入时返回直接由本次独占临时文件/暂存目标推导的确定性指纹（R4-02）
#[allow(clippy::too_many_arguments)]
fn publish_staged_entry_streaming_atomic_with_fp_sync(
    guard: &WorktreeRestoreGuard,
    raw_path_bytes: &[u8],
    display_path: &str,
    staged_full_path: &Path,
    live_fp: &CapturedWorktreeEntryFingerprint,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<Option<CapturedWorktreeEntryFingerprint>, AppError> {
    let staged_meta = fs::symlink_metadata(staged_full_path).map_err(|err| {
        AppError::io_error(format!(
            "读取隔离暂存文件「{display_path}」元数据失败: {err}"
        ))
    })?;
    let staged_is_reparse = platform::is_symlink_or_reparse_point(staged_full_path)
        .map_err(|err| AppError::io_error(format!("检查暂存文件重解析点属性失败: {err}")))?;

    if staged_meta.file_type().is_symlink() || staged_is_reparse {
        let target = fs::read_link(staged_full_path).map_err(|err| {
            AppError::io_error(format!("读取隔离暂存符号链接「{display_path}」目标失败: {err}"))
        })?;
        let target_sha =
            super::fs_safe::sha256_bytes_hex(target.as_os_str().as_encoded_bytes());
        let empty_xattrs = reader::compute_xattrs_digest_from_list(&[]);
        if matches!(
            live_fp,
            CapturedWorktreeEntryFingerprint::Symlink {
                target_sha256,
                xattrs_digest,
            } if target_sha256 == &target_sha && xattrs_digest == &empty_xattrs
        ) {
            return Ok(None);
        }
        let target_is_dir = fs::metadata(staged_full_path).is_ok_and(|m| m.is_dir());
        let (pinned_parent, leaf_name, full_path) =
            ensure_safe_parent_pinned_for_write(&guard.worktree_root, raw_path_bytes, display_path)?;
        let canon_root = fs::canonicalize(&guard.worktree_root)
            .map_err(|err| AppError::io_error(format!("规范化工作区根目录失败: {err}")))?;
        ensure_symlink_target_within_worktree(&canon_root, &full_path, &target, display_path)?;
        restore_symlink_entry_atomic_nofollow(
            &pinned_parent,
            &leaf_name,
            &full_path,
            raw_path_bytes,
            &target,
            target_is_dir,
            display_path,
            guard,
            completed_paths,
            remaining_paths,
        )?;
        return Ok(Some(CapturedWorktreeEntryFingerprint::Symlink {
            target_sha256: target_sha,
            xattrs_digest: empty_xattrs,
        }));
    }

    if !staged_meta.file_type().is_file() {
        return Err(AppError::invalid_input(format!(
            "隔离暂存目标「{display_path}」不是受支持的常规文件或符号链接"
        )));
    }

    // 先流式计算待发布文件的精确指纹，若真实工作区已完全处于该目标状态则无需覆写（R2-17）
    let mut staged_file_for_hash = fs::File::open(staged_full_path).map_err(|err| {
        AppError::io_error(format!("打开隔离暂存文件「{display_path}」失败: {err}"))
    })?;
    let (staged_len, staged_sha) =
        hash_open_file_streaming(&mut staged_file_for_hash, display_path)?;
    drop(staged_file_for_hash);
    let staged_perms = staged_meta.permissions();
    let staged_mode = platform::permissions_mode_fingerprint(&staged_perms);
    let empty_xattrs = reader::compute_xattrs_digest_from_list(&[]);
    if matches!(
        live_fp,
        CapturedWorktreeEntryFingerprint::RegularFile {
            byte_len,
            content_sha256,
            permissions_mode,
            xattrs_digest,
            acl_sha256,
        } if *byte_len == staged_len
            && content_sha256 == &staged_sha
            && *permissions_mode == staged_mode
            && xattrs_digest == &empty_xattrs
            && acl_sha256.is_none()
    ) {
        return Ok(None);
    }

    let (pinned_parent, leaf_name, full_path) =
        ensure_safe_parent_pinned_for_write(&guard.worktree_root, raw_path_bytes, display_path)?;

    // 检查目标位置当前状态：遇目录一律硬拒绝，绝不递归删除目录（R2-05 / P0-06）
    enum TargetKind {
        Missing,
        ExistingRegular(FileIdentity),
        ExistingSymlink(FileIdentity),
    }

    let target_kind = match fs::symlink_metadata(&full_path) {
        Ok(meta) => {
            let is_reparse = platform::is_symlink_or_reparse_point(&full_path)
                .map_err(|err| AppError::io_error(format!("检查目标路径重解析点失败: {err}")))?;
            if !meta.file_type().is_symlink() && !is_reparse && meta.file_type().is_dir() {
                return Err(AppError::repo_conflict(
                    format!(
                        "目标路径「{display_path}」当前仍被非空或受保护目录占用，已拒绝覆盖并保留目录内容（已完成 {} 项）",
                        completed_paths.len()
                    ),
                    Some(guard.operation_id.clone()),
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_target_occupied_by_directory",
                    "stoppedAtPath": display_path,
                    "completedPaths": completed_paths,
                    "remainingPaths": remaining_paths,
                })));
            }
            let id = platform::symlink_file_identity(&full_path)
                .map_err(|err| AppError::io_error(format!("读取目标文件节点身份失败: {err}")))?;
            if meta.file_type().is_symlink() || is_reparse {
                TargetKind::ExistingSymlink(id)
            } else if meta.file_type().is_file() {
                TargetKind::ExistingRegular(id)
            } else {
                return Err(AppError::repo_conflict(
                    format!("目标路径「{display_path}」当前为特殊文件类型，已拒绝覆盖"),
                    Some(guard.operation_id.clone()),
                    None,
                    None,
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => TargetKind::Missing,
        Err(err) => {
            return Err(AppError::io_error(format!(
                "检查目标路径「{display_path}」失败: {err}"
            )));
        }
    };

    // O(1) 内存流式复制到目标同目录独占私有临时文件并核验权限与刷盘
    let mut created = None;
    for _ in 0..8 {
        let cand = format!(".turret-undo-stage-{}", uuid::Uuid::new_v4().simple());
        match pinned_parent.create_child_file_exclusive_nofollow(&cand) {
            Ok((info, file)) => {
                created = Some((cand, info.identity, file));
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "创建恢复临时文件「{display_path}」失败: {err}"
                )));
            }
        }
    }
    let Some((tmp_name, tmp_identity, mut tmp_file)) = created else {
        return Err(AppError::io_error(format!(
            "无法分配独占恢复临时文件「{display_path}」"
        )));
    };

    let copy_and_prep = (|| -> Result<CapturedWorktreeEntryFingerprint, AppError> {
        let mut src = fs::File::open(staged_full_path)
            .map_err(|err| AppError::io_error(format!("打开暂存文件「{display_path}」失败: {err}")))?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => tmp_file
                    .write_all(&buf[..n])
                    .map_err(|err| AppError::io_error(format!("写入临时恢复文件失败: {err}")))?,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!("读取暂存文件失败: {err}")));
                }
            }
        }
        tmp_file.set_permissions(staged_perms).map_err(|err| {
            AppError::io_error(format!(
                "设置恢复文件「{display_path}」权限位（{:04o}）失败: {err}",
                staged_mode
            ))
        })?;
        let verified_mode = platform::permissions_mode_fingerprint(
            &tmp_file
                .metadata()
                .map_err(|err| AppError::io_error(format!("读回校验恢复文件权限失败: {err}")))?
                .permissions(),
        );
        if verified_mode != staged_mode {
            return Err(AppError::io_error(format!(
                "恢复文件「{display_path}」权限读回校验不一致（预期 {:04o}，实际 {:04o}）",
                staged_mode, verified_mode
            )));
        }
        tmp_file
            .sync_all()
            .map_err(|err| AppError::io_error(format!("刷盘恢复文件「{display_path}」失败: {err}")))?;
        // R4-02：在独占私有临时文件尚未原子改名暴露前直接采集其确定性元数据指纹，绝不在发布后重读目标路径！
        let tmp_xattrs = platform::read_file_xattrs(&tmp_file).map_err(|err| {
            AppError::io_error(format!(
                "读取临时恢复文件「{display_path}」扩展属性失败: {err}"
            ))
        })?;
        let xattrs_digest = reader::compute_xattrs_digest_from_list(&tmp_xattrs);
        let tmp_acl = platform::read_file_acl(&tmp_file).map_err(|err| {
            AppError::io_error(format!(
                "读取临时恢复文件「{display_path}」文件级 ACL 失败: {err}"
            ))
        })?;
        let acl_sha256 = tmp_acl.as_deref().map(super::fs_safe::sha256_bytes_hex);
        Ok(CapturedWorktreeEntryFingerprint::RegularFile {
            byte_len: staged_len,
            content_sha256: staged_sha,
            permissions_mode: verified_mode,
            xattrs_digest,
            acl_sha256,
        })
    })();

    let published_fp = match copy_and_prep {
        Ok(fp) => fp,
        Err(err) => {
            let _ = pinned_parent.dispose_open_child_file_handle(&tmp_name, tmp_identity, tmp_file);
            return Err(err);
        }
    };

    // 紧邻原子发布前再次复核取消态、会话态与目标实时指纹（R2-06 / R3-03）
    #[cfg(test)]
    fire_worktree_after_temp_synced_hook_for_test(display_path);

    if let Err(err) = guard
        .check_pre_item(display_path, completed_paths, remaining_paths)
        .and_then(|()| {
            guard
                .verify_item_fingerprint_unchanged(
                    raw_path_bytes,
                    display_path,
                    completed_paths,
                    remaining_paths,
                )
                .map(|_| ())
        })
    {
        let _ = pinned_parent.dispose_open_child_file_handle(&tmp_name, tmp_identity, tmp_file);
        return Err(err);
    }

    match target_kind {
        TargetKind::Missing => {
            pinned_parent
                .publish_new_child_from_verified_temp_no_replace_nofollow(
                    &tmp_name,
                    tmp_identity,
                    tmp_file,
                    &leaf_name,
                )
                .map_err(|err| {
                    AppError::io_error(format!(
                        "无覆盖原子发布恢复文件「{display_path}」失败: {err}"
                    ))
                })?;
        }
        TargetKind::ExistingRegular(orig_id) => {
            pinned_parent
                .replace_existing_child_with_verified_temp_nofollow(
                    &tmp_name,
                    tmp_identity,
                    tmp_file,
                    &leaf_name,
                    orig_id,
                )
                .map_err(|err| {
                    AppError::io_error(format!(
                        "原子替换恢复文件「{display_path}」失败: {err}"
                    ))
                })?;
        }
        TargetKind::ExistingSymlink(link_id) => {
            drop(tmp_file);
            if let Err(err) =
                pinned_parent.verify_pinned_child_identity_nofollow(&leaf_name, link_id, false, true)
            {
                let _ = pinned_parent.unlink_child_if_identity_matches(&tmp_name, tmp_identity);
                return Err(AppError::stale_state(
                    format!("原子替换前符号链接「{display_path}」身份已变化: {err}"),
                    Some(guard.operation_id.clone()),
                    None,
                    None,
                ));
            }
            let tmp_full = pinned_parent.path().join(&tmp_name);
            if let Err(err) = platform::atomic_replace_file(&tmp_full, &full_path) {
                let _ = pinned_parent.unlink_child_if_identity_matches(&tmp_name, tmp_identity);
                return Err(AppError::io_error(format!(
                    "原子替换符号链接恢复文件「{display_path}」失败: {err}"
                )));
            }
        }
    }
    Ok(Some(published_fp))
}

/// 判断给定 `CapturedWorktreeEntryState` 与当前盘面 `live_fp` 是否已 100% 等价（用于 R2-17 精准判定是否实际发生覆写）
pub(crate) fn worktree_state_matches_live_fingerprint(
    pre_state: &CapturedWorktreeEntryState,
    live_fp: &CapturedWorktreeEntryFingerprint,
) -> bool {
    match (pre_state, live_fp) {
        (CapturedWorktreeEntryState::Missing, CapturedWorktreeEntryFingerprint::Missing) => true,
        (
            CapturedWorktreeEntryState::RegularFile {
                content,
                content_sha256,
                permissions_mode,
                xattrs,
                acl_sha256,
                ..
            },
            CapturedWorktreeEntryFingerprint::RegularFile {
                byte_len,
                content_sha256: live_sha,
                permissions_mode: live_mode,
                xattrs_digest: live_xattrs,
                acl_sha256: live_acl,
            },
        ) => {
            let exp_xattrs = reader::compute_xattrs_digest_from_list(xattrs);
            *byte_len == content.len() as u64
                && live_sha == content_sha256
                && *live_mode == *permissions_mode
                && *live_xattrs == exp_xattrs
                && live_acl == acl_sha256
        }
        (
            CapturedWorktreeEntryState::Symlink { target_sha256, .. },
            CapturedWorktreeEntryFingerprint::Symlink {
                target_sha256: live_sha,
                xattrs_digest: live_xattrs,
            },
        ) => {
            let empty_xattrs = reader::compute_xattrs_digest_from_list(&[]);
            live_sha == target_sha256 && *live_xattrs == empty_xattrs
        }
        (
            CapturedWorktreeEntryState::UntrackedDirectory {
                root_permissions_mode,
                entries_sha256,
                ..
            },
            CapturedWorktreeEntryFingerprint::Directory {
                entries_sha256: live_sha,
                permissions_mode: live_mode,
            },
        ) => live_sha == entries_sha256 && *live_mode == *root_permissions_mode,
        _ => false,
    }
}
