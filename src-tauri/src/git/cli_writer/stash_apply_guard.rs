//! Stash Apply / Pop 写前工作区保护守卫与写后第二父独有暂存恢复验证（W3A-R3-P0-07 / W3A-R3-P0-11）：
//! - 写前收集 `p1 -> stash`（`--no-renames` 与 `-M`）、`p1 -> p2` Index 改动、可选第 3 父 `stash^3` 全部文件与目录及祖先目录前缀；
//! - 复用 `collect_protected_worktree_paths`（含不可验证路径 fail-closed）阻断覆盖本地未跟踪或被忽略文件；
//! - 复用 `is_nested_git_repo_dir_sync` 与当前 Index `160000` gitlink 阻断嵌套仓/子模块边界被非法替换或覆盖；
//! - 冻结全部受影响目标路径、祖先目录与嵌套仓边界，供 `pre_spawn_check` 零 `.await` 复核；
//! - Pop(`restoreIndex=true`) 在 Apply 干净无冲突后、执行 Drop 前，纯只读验证第二父独有暂存条目已真实恢复到 Index。

use super::stage_state::insert_parent_dir_prefixes;
use super::stash_apply_sim::{
    simulate_stash_apply_merge_targets_readonly, simulate_stash_index_restore_three_way_readonly,
};
use super::wave3a_merge_sim::find_protected_paths_matching_derived_family;
use super::wave3a_support::{
    capture_frozen_path_presences_sync, collect_protected_worktree_paths, expected_repo_oid_len,
    git_rel_bytes_to_worktree_path, is_nested_git_repo_dir_sync, is_valid_hex_oid, DiskEntryKind,
    FrozenPathPresence,
};
use super::write_errors::classify_git_write_error_with_common_dir;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader::{self, StashExpectedIndexEntry};
use crate::ipc::AppError;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;

/// Stash Apply / Pop 写前冻结保护上下文（供临写前零 `.await` 复核、写后 Index 复核与稀疏恢复完整性校验共享）
#[derive(Debug, Default)]
pub(super) struct StashApplyPreSpawnGuard {
    /// 全部受影响目标路径、祖先目录及嵌套仓/子模块边界的冻结磁盘存在性与物理节点身份
    pub(super) frozen_presences: Vec<(Vec<u8>, FrozenPathPresence)>,
    /// Apply 写前当前 Index 全部 stage-0 条目：`raw_path -> (mode, oid)`
    pub(super) pre_apply_index_entries: HashMap<Vec<u8>, (String, String)>,
    /// 目标 Stash 第一父（基准提交）、第二父（Index）与可选第三父（未跟踪树）OID
    pub(super) stash_p1_oid: String,
    pub(super) stash_p2_oid: Option<String>,
    pub(super) stash_p3_oid: Option<String>,
    /// 仓库是否启用 `core.sparseCheckout=true`（W3A-R7-P0-02）
    pub(super) sparse_checkout_active: bool,
    /// Apply 写前 Index 中带有 `CE_SKIP_WORKTREE` 标志的全部路径（W3A-R7-P0-02）
    pub(super) pre_apply_skip_worktree_paths: HashSet<Vec<u8>>,
    /// 稀疏检出场景下隔离模拟得到的合并结果树条目（供三方合并写后恢复完整性核验）
    pub(super) simulated_merge_result_entries: Option<HashMap<Vec<u8>, (String, String)>>,
}

/// 实时 Index 扫描结果（合并 stage-0、冲突路径、gitlink 与 `CE_SKIP_WORKTREE` 集合）
pub(super) struct LiveIndexStageSnapshot {
    pub(super) stage0: HashMap<Vec<u8>, (String, String)>,
    pub(super) unmerged: HashSet<Vec<u8>>,
    pub(super) gitlinks: HashSet<Vec<u8>>,
    pub(super) skip_worktree_paths: HashSet<Vec<u8>>,
}

/// 单条 `diff-tree --raw -z` 解析出的轻量路径与模式元组
pub(super) struct RawDiffTreeItem {
    pub(super) new_mode: Option<String>,
    pub(super) status_code: u8,
    pub(super) old_path_bytes: Vec<u8>,
    pub(super) new_path_bytes: Vec<u8>,
}

fn normalize_tree_mode(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().all(|b| b == b'0') {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 判断 `child` 是否严格位于 `parent` 路径之下（即 `child` 以 `parent/` 开头）
fn is_descendant_raw_path(parent: &[u8], child: &[u8]) -> bool {
    child.len() > parent.len()
        && child.starts_with(parent)
        && child[parent.len()] == b'/'
}

/// 解析 `git diff-tree -r ... -z --no-commit-id --raw --no-abbrev` 输出
pub(super) fn parse_diff_tree_raw_items(stdout: &[u8]) -> Vec<RawDiffTreeItem> {
    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    let mut items = Vec::new();
    let mut idx = 0usize;
    while idx < parts.len() {
        let meta_bytes = parts[idx];
        idx += 1;
        if meta_bytes.is_empty() || !meta_bytes.starts_with(b":") {
            continue;
        }
        let Ok(meta_str) = std::str::from_utf8(&meta_bytes[1..]) else {
            continue;
        };
        let mut fields = meta_str.split_ascii_whitespace();
        let (Some(_old_mode), Some(new_mode_raw), Some(_old_oid), Some(_new_oid), Some(status_raw)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let Some(&status_code) = status_raw.as_bytes().first() else {
            continue;
        };
        let (old_path_bytes, new_path_bytes) = if matches!(status_code, b'R' | b'C') {
            if idx + 1 >= parts.len() {
                break;
            }
            let old_p = parts[idx].to_vec();
            let new_p = parts[idx + 1].to_vec();
            idx += 2;
            (old_p, new_p)
        } else {
            if idx >= parts.len() {
                break;
            }
            let p = parts[idx].to_vec();
            idx += 1;
            (p.clone(), p)
        };
        items.push(RawDiffTreeItem {
            new_mode: normalize_tree_mode(new_mode_raw),
            status_code,
            old_path_bytes,
            new_path_bytes,
        });
    }
    items
}

/// 纯只读读取目标 Stash 提交的全部父提交 OID 列表（顺序对应 `p1`, `p2`, 可选 `p3`）
async fn read_stash_parent_oids_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    stash_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=tformat:%P"),
        OsString::from(stash_oid_lower),
        OsString::from("--"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取 Stash 父提交列表已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git log (stash parents for guard)",
        ));
    }
    let parents: Vec<String> = out
        .stdout_lossy()
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|tok| is_valid_hex_oid(tok))
        .collect();
    Ok(parents)
}

/// 纯只读运行 `git diff-tree -r (--no-renames|-M) -z --no-commit-id --raw --no-abbrev`
async fn read_diff_tree_raw_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    base_oid: &str,
    target_oid: &str,
    detect_renames: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<RawDiffTreeItem>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from(if detect_renames { "-M" } else { "--no-renames" }),
        OsString::from("-z"),
        OsString::from("--no-commit-id"),
        OsString::from("--raw"),
        OsString::from("--no-abbrev"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(base_oid),
        OsString::from(target_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "扫描 Stash 目标变更路径已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git diff-tree (stash apply guard)",
        ));
    }
    Ok(parse_diff_tree_raw_items(&out.stdout))
}

/// 纯只读运行 `git ls-tree -r -t -z` 收集指定树或提交的全部文件与目录条目 `(mode, obj_type, raw_path)`
async fn read_ls_tree_with_types_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tree_or_commit_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<(String, String, Vec<u8>)>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-t"),
        OsString::from("-z"),
        OsString::from("--"),
        OsString::from(tree_or_commit_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "扫描 Stash 第 3 父未跟踪树已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git ls-tree -r -t (stash apply guard)",
        ));
    }
    let mut entries = Vec::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(obj_type), Some(_oid)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let path = rec[tab_idx + 1..].to_vec();
        if !path.is_empty() {
            entries.push((mode.to_string(), obj_type.to_string(), path));
        }
    }
    Ok(entries)
}

/// 纯只读运行 `git ls-tree -r -z` 读取指定提交/树的全量叶节点条目：`raw_path -> (mode, oid_lower)`
pub(super) async fn read_ls_tree_entries_map_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tree_or_commit_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashMap<Vec<u8>, (String, String)>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from("--"),
        OsString::from(tree_or_commit_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, None, Some(AUX_GIT_TIMEOUT))
        .await?;
    if !out.success {
        return Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git ls-tree -r (stash index verify)",
        ));
    }
    let mut map = HashMap::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(_obj_type), Some(oid)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let path = rec[tab_idx + 1..].to_vec();
        if !path.is_empty() {
            map.insert(path, (mode.to_string(), oid.to_ascii_lowercase()));
        }
    }
    Ok(map)
}

/// 纯只读查询仓库是否启用 `core.sparseCheckout=true`（W3A-R7-P0-02）
async fn read_core_sparse_checkout_enabled_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--type=bool"),
        OsString::from("--get"),
        OsString::from("core.sparseCheckout"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查仓库 core.sparseCheckout 配置已取消",
            None,
            None,
        ));
    }
    if out.success {
        Ok(out.stdout_lossy().trim().eq_ignore_ascii_case("true"))
    } else if out.status_code == Some(1) {
        Ok(false)
    } else {
        Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git config core.sparseCheckout (stash guard)",
        ))
    }
}

/// 纯只读运行 `git --no-optional-locks ls-files --stage --debug -z`，
/// 一次采集 `stage0`、`unmerged`、`gitlinks` 与 `CE_SKIP_WORKTREE` 路径集合（W3A-R7-P0-02）
pub(super) async fn read_live_index_stage_entries_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    cancellable: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<LiveIndexStageSnapshot, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("--debug"),
        OsString::from("-z"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let cancel_opt = if cancellable {
        ctx.cancel.as_ref()
    } else {
        None
    };
    let out = runner
        .run_command(cmd, cancel_opt, Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取仓库暂存区条目已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git ls-files --stage --debug (stash guard)",
        ));
    }
    let debug_entries = reader::parse_ls_files_stage_debug_z(&out.stdout)?;
    let mut stage0 = HashMap::new();
    let mut unmerged = HashSet::new();
    let mut gitlinks = HashSet::new();
    let mut skip_worktree_paths = HashSet::new();
    for entry in debug_entries {
        if entry.raw_path.is_empty() {
            continue;
        }
        if (entry.flags & reader::CE_SKIP_WORKTREE_FLAG) != 0 {
            skip_worktree_paths.insert(entry.raw_path.clone());
        }
        if entry.stage == 0 {
            let mode_str = format!("{:06o}", entry.mode);
            if entry.mode == 0o160000 {
                gitlinks.insert(entry.raw_path.clone());
            }
            stage0.insert(
                entry.raw_path,
                (mode_str, entry.blob_oid.to_ascii_lowercase()),
            );
        } else {
            unmerged.insert(entry.raw_path);
        }
    }
    Ok(LiveIndexStageSnapshot {
        stage0,
        unmerged,
        gitlinks,
        skip_worktree_paths,
    })
}

/// 同步校验工作区嵌套 Git 仓库与现有 `160000` gitlink 边界不被 Stash Apply / Pop 非法替换或覆盖，
/// 并冻结全部受影响目标路径、祖先目录及嵌套仓边界的磁盘存在性与物理节点身份（W3A-R3-P0-11）
#[allow(clippy::too_many_arguments)]
fn check_nested_repo_boundaries_and_freeze_sync(
    worktree_root: &Path,
    existing_gitlinks: &HashSet<Vec<u8>>,
    target_file_paths: &HashSet<Vec<u8>>,
    target_dir_paths: &HashSet<Vec<u8>>,
    target_modes: &HashMap<Vec<u8>, HashSet<String>>,
    operation_id: &str,
    base_state_version: u64,
    base_index_version: u64,
    op_label: &str,
) -> Result<Vec<(Vec<u8>, FrozenPathPresence)>, AppError> {
    let mut all_targets: HashSet<Vec<u8>> =
        HashSet::with_capacity(target_file_paths.len() + target_dir_paths.len());
    for p in target_file_paths {
        all_targets.insert(p.clone());
        insert_parent_dir_prefixes(p, &mut all_targets);
    }
    for d in target_dir_paths {
        all_targets.insert(d.clone());
        insert_parent_dir_prefixes(d, &mut all_targets);
    }

    // 探测工作区中位于受影响路径及祖先目录上的嵌套 Git 仓库，并与当前 Index `160000` gitlink 合并为保护边界
    let mut protected_nested_dirs: HashSet<Vec<u8>> = existing_gitlinks.clone();
    for cand in &all_targets {
        if let Ok(full) = git_rel_bytes_to_worktree_path(worktree_root, cand) {
            if is_nested_git_repo_dir_sync(&full) {
                protected_nested_dirs.insert(cand.clone());
            }
        }
    }

    let mut blocked_reasons: BTreeSet<String> = BTreeSet::new();
    for boundary in &protected_nested_dirs {
        let boundary_display = String::from_utf8_lossy(boundary);
        let mut boundary_parents: HashSet<Vec<u8>> = HashSet::new();
        insert_parent_dir_prefixes(boundary, &mut boundary_parents);

        if target_file_paths.contains(boundary) {
            let replaces_non_gitlink = target_modes
                .get(boundary)
                .is_none_or(|set| set.iter().any(|m| m != "160000"));
            if replaces_non_gitlink {
                blocked_reasons.insert(format!(
                    "{boundary_display}（Stash 将以非 gitlink 条目替换或删除子模块/嵌套仓库边界）"
                ));
            }
        }

        for p in target_file_paths.iter().chain(target_dir_paths.iter()) {
            if is_descendant_raw_path(boundary, p) {
                blocked_reasons.insert(format!(
                    "{boundary_display}（Stash 包含后代路径 '{}'，将写入或覆盖子模块/嵌套仓库内部）",
                    String::from_utf8_lossy(p)
                ));
            }
        }

        for anc in &boundary_parents {
            if target_file_paths.contains(anc) {
                let replaces_with_non_dir = target_modes
                    .get(anc)
                    .is_some_and(|set| set.iter().any(|m| m != "040000"));
                if replaces_with_non_dir {
                    blocked_reasons.insert(format!(
                        "{boundary_display}（祖先路径 '{}' 在 Stash 中被替换为非目录条目）",
                        String::from_utf8_lossy(anc)
                    ));
                }
            }
        }
    }

    if !blocked_reasons.is_empty() {
        let reasons_vec: Vec<String> = blocked_reasons.into_iter().collect();
        let preview = reasons_vec
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        return Err(AppError::repo_conflict(
            format!(
                "执行{op_label}将替换或覆盖工作区中的子模块 gitlink 或嵌套 Git 仓库边界（{preview}），已拒绝执行以保护本地仓库数据"
            ),
            Some(operation_id.to_string()),
            Some(base_state_version),
            Some(base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "stash_apply_gitlink_or_nested_repo_blocked",
            "stashPreserved": true,
            "blockedTransitions": reasons_vec,
        })));
    }

    for boundary in &protected_nested_dirs {
        all_targets.insert(boundary.clone());
    }

    let frozen = capture_frozen_path_presences_sync(worktree_root, &all_targets)?;
    for (raw, presence) in &frozen {
        if let FrozenPathPresence::Present { kind, .. } = presence {
            if protected_nested_dirs.contains(raw) && *kind != DiskEntryKind::Dir {
                return Err(AppError::repo_conflict(
                    format!(
                        "子模块 gitlink / 嵌套仓库路径 '{}' 当前在磁盘上不是目录（类型 {:?}），已拒绝执行{op_label}",
                        String::from_utf8_lossy(raw),
                        kind
                    ),
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "stash_apply_gitlink_or_nested_repo_blocked",
                    "stashPreserved": true,
                })));
            }
        }
    }

    Ok(frozen)
}

/// 将一批 `diff-tree --raw` 条目登记到目标文件集合、祖先目录集合与目标模式表
fn record_diff_tree_targets(
    items: Vec<RawDiffTreeItem>,
    target_file_paths: &mut HashSet<Vec<u8>>,
    target_dir_paths: &mut HashSet<Vec<u8>>,
    target_modes: &mut HashMap<Vec<u8>, HashSet<String>>,
) {
    for item in items {
        if !item.new_path_bytes.is_empty() {
            if let Some(ref mode) = item.new_mode {
                target_modes
                    .entry(item.new_path_bytes.clone())
                    .or_default()
                    .insert(mode.clone());
            }
            insert_parent_dir_prefixes(&item.new_path_bytes, target_dir_paths);
            target_file_paths.insert(item.new_path_bytes);
        }
        if matches!(item.status_code, b'R' | b'C') && !item.old_path_bytes.is_empty() {
            insert_parent_dir_prefixes(&item.old_path_bytes, target_dir_paths);
            target_file_paths.insert(item.old_path_bytes);
        }
    }
}

/// 纯只读解析指定提交对应的树对象 OID（`<commit_oid>^{tree}`）
async fn resolve_commit_tree_oid_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    commit_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    let spec = format!("{commit_oid}^{{tree}}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("--quiet"),
        OsString::from(spec),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "解析提交对应树对象已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error_with_common_dir(
            &out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git rev-parse --verify ^{tree} (stash apply guard)",
        ));
    }
    let tree_oid = out.stdout_lossy().trim().to_ascii_lowercase();
    if !is_valid_hex_oid(&tree_oid) {
        return Err(AppError::git_error(
            format!("无法解析提交 '{commit_oid}' 对应的合法树对象 OID"),
            None,
            None,
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    }
    Ok(tree_oid)
}

/// 当启用 `restoreIndex=true` 时，防止 `git stash apply --index` 内部进入暂存补丁恢复与 `reset_head()` 分支
/// 后在合并失败时把用户操作前已存在的独有暂存内容静默重置回 HEAD（W3A-R5-P0-03）：
/// 仅当当前 Index 树等于 HEAD 树，或 Git 明确跳过暂存补丁恢复分支（`stash^1` 树等于 `stash^2` 树，或当前 Index 树已等于 `stash^2` 树）时放行。
#[allow(clippy::too_many_arguments)]
async fn ensure_restore_index_preserves_existing_staged_changes_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    restore_index: bool,
    pre_head_oid: Option<&str>,
    current_tree_oid: &str,
    p1_oid: &str,
    p2_oid: Option<&str>,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    if !restore_index {
        return Ok(());
    }

    let empty_tree = if expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir) == 64 {
        "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
    } else {
        reader::EMPTY_TREE_OID
    };
    let head_tree_oid = match pre_head_oid {
        Some(head_oid) => resolve_commit_tree_oid_readonly(runner, ctx, head_oid, extra_envs).await?,
        None => empty_tree.to_string(),
    };
    if current_tree_oid == head_tree_oid {
        return Ok(());
    }

    // 写前 Index 相对 HEAD 存在已暂存修改：对齐 `builtin/stash.c:574-600`，仅当 `b_tree == i_tree || c_tree == i_tree`
    // 时 Git 会关闭 `--index` 内部 `reset_head()` 分支；否则必须写前拒绝以防失败丢弃原暂存内容
    if let Some(second_parent) = p2_oid {
        let base_tree_oid = resolve_commit_tree_oid_readonly(runner, ctx, p1_oid, extra_envs).await?;
        let index_tree_oid =
            resolve_commit_tree_oid_readonly(runner, ctx, second_parent, extra_envs).await?;
        if base_tree_oid == index_tree_oid || current_tree_oid == index_tree_oid {
            return Ok(());
        }
    }

    Err(AppError::repo_conflict(
        format!(
            "当前暂存区存在相对 HEAD 的未提交改动，且目标 Stash 包含暂存区变更；在启用恢复暂存区（restoreIndex=true）执行{op_label}时，Git 内部会先重置暂存区，若合并失败将丢失你原有的独有暂存内容。请先提交、撤暂存当前暂存内容，或取消勾选恢复暂存区后重试"
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "stash_apply_restore_index_with_dirty_index_blocked",
        "stashPreserved": true,
    })))
}

/// 写前全面收集 Stash Apply / Pop 受影响目标路径，拦截工作区未跟踪/被忽略文件覆盖及嵌套仓边界破坏，
/// 并冻结全部受影响路径及祖先目录的磁盘物理身份与写前 Index 状态（W3A-R3-P0-11 / W3A-R3-P0-07 / W3A-R5-P0-01 / W3A-R5-P0-03）
#[allow(clippy::too_many_arguments)]
pub(super) async fn prepare_stash_apply_guard_and_check_conflicts(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    expected_stash_oid_lower: &str,
    restore_index: bool,
    pre_head_oid: Option<&str>,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<StashApplyPreSpawnGuard, AppError> {
    let parents =
        read_stash_parent_oids_readonly(runner, ctx, expected_stash_oid_lower, extra_envs).await?;
    let Some(p1_oid) = parents.first().cloned() else {
        return Err(AppError::git_error(
            format!(
                "无法读取目标 Stash（OID {expected_stash_oid_lower}）的基准父提交，已拒绝执行{op_label}"
            ),
            None,
            None,
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    };
    let p2_oid = parents.get(1).cloned();
    let p3_oid = parents.get(2).cloned();

    let mut target_file_paths: HashSet<Vec<u8>> = HashSet::new();
    let mut target_dir_paths: HashSet<Vec<u8>> = HashSet::new();
    let mut target_modes: HashMap<Vec<u8>, HashSet<String>> = HashMap::new();

    // 1. 收集 `p1 -> stash` tracked 改动（同时运行 `--no-renames` 与 `-M` 覆盖全部原路径与重命名目标路径）
    let wt_no_renames = read_diff_tree_raw_readonly(
        runner,
        ctx,
        &p1_oid,
        expected_stash_oid_lower,
        false,
        extra_envs,
    )
    .await?;
    record_diff_tree_targets(
        wt_no_renames,
        &mut target_file_paths,
        &mut target_dir_paths,
        &mut target_modes,
    );
    let wt_with_renames = read_diff_tree_raw_readonly(
        runner,
        ctx,
        &p1_oid,
        expected_stash_oid_lower,
        true,
        extra_envs,
    )
    .await?;
    record_diff_tree_targets(
        wt_with_renames,
        &mut target_file_paths,
        &mut target_dir_paths,
        &mut target_modes,
    );

    // 2. 收集 `p1 -> p2` Index 改动路径
    if let Some(ref second_parent) = p2_oid {
        let idx_no_renames =
            read_diff_tree_raw_readonly(runner, ctx, &p1_oid, second_parent, false, extra_envs)
                .await?;
        record_diff_tree_targets(
            idx_no_renames,
            &mut target_file_paths,
            &mut target_dir_paths,
            &mut target_modes,
        );
    }

    // 3. 若存在第 3 父 `stash^3`，收集全部未跟踪文件与目录
    if let Some(ref third_parent) = p3_oid {
        let p3_entries =
            read_ls_tree_with_types_readonly(runner, ctx, third_parent, extra_envs).await?;
        for (mode, obj_type, path) in p3_entries {
            if path.is_empty() {
                continue;
            }
            let is_tree = obj_type == "tree" || mode == "040000";
            target_modes
                .entry(path.clone())
                .or_default()
                .insert(if is_tree {
                    "040000".to_string()
                } else {
                    mode
                });
            insert_parent_dir_prefixes(&path, &mut target_dir_paths);
            if is_tree {
                target_dir_paths.insert(path);
            } else {
                target_file_paths.insert(path);
            }
        }
    }

    // 4. 提前采集写前 Index 全量条目、现有 `160000` gitlink 与 `CE_SKIP_WORKTREE` 稀疏路径，
    //    并经隔离 ODB `merge-tree` 推演实际合并落点（精准捕获 `merge.directoryRenames` 目录迁移与稀疏合并预期，W3A-R4-P0-02 / W3A-R7-P0-02）
    let sparse_checkout_active =
        read_core_sparse_checkout_enabled_readonly(runner, ctx, extra_envs).await?;
    let live_index_snap =
        read_live_index_stage_entries_readonly(runner, ctx, true, extra_envs).await?;
    let pre_apply_index_entries = live_index_snap.stage0;
    let existing_gitlinks = live_index_snap.gitlinks;
    let pre_apply_skip_worktree_paths = live_index_snap.skip_worktree_paths;
    let capture_result_tree = sparse_checkout_active || !pre_apply_skip_worktree_paths.is_empty();
    let merge_sim = simulate_stash_apply_merge_targets_readonly(
        runner,
        ctx,
        &p1_oid,
        expected_stash_oid_lower,
        &pre_apply_index_entries,
        capture_result_tree,
        op_label,
        extra_envs,
    )
    .await?;

    // 4b. W3A-R5-P0-03：当 `restoreIndex=true` 且 Git 将进入暂存补丁恢复及内部 `reset_head()` 分支时，
    //     若写前 Index 树相对 HEAD 存在未提交改动，必须在启动 Git 前拒绝执行，严防合并失败静默丢失原独有暂存内容
    ensure_restore_index_preserves_existing_staged_changes_readonly(
        runner,
        ctx,
        restore_index,
        pre_head_oid,
        &merge_sim.current_tree_oid,
        &p1_oid,
        p2_oid.as_deref(),
        op_label,
        extra_envs,
    )
    .await?;

    record_diff_tree_targets(
        merge_sim.diff_items,
        &mut target_file_paths,
        &mut target_dir_paths,
        &mut target_modes,
    );
    for conflict_path in merge_sim.conflict_paths {
        insert_parent_dir_prefixes(&conflict_path, &mut target_dir_paths);
        target_file_paths.insert(conflict_path);
    }

    // 5. 校验工作区未跟踪与被忽略文件覆盖碰撞（存在不可验证受保护路径时 fail-closed 拒写，
    //    同时登记当前已跟踪非 gitlink 条目以放行合法文件转目录转换，避免无关未跟踪文件引起 ENOTDIR 误拒，W3A-R4-P1-02；
    //    并额外校验真实 Stash 合并侧名称冲突派生路径族及递增后缀，W3A-R5-P0-01）
    let mut protected =
        collect_protected_worktree_paths(runner, ctx, true, true, extra_envs).await?;
    if !protected.is_empty() {
        let mut conflicts = BTreeSet::new();
        if protected.has_unverifiable_paths() {
            conflicts.extend(protected.unverifiable_paths().iter().cloned());
        } else {
            let tracked_non_gitlinks: HashSet<Vec<u8>> = pre_apply_index_entries
                .iter()
                .filter(|(_, (mode, _))| mode != "160000")
                .map(|(path, _)| path.clone())
                .collect();
            protected.set_replaceable_tracked_non_dirs(&ctx.worktree_root, &tracked_non_gitlinks);
            for p in &target_file_paths {
                if protected.conflicts_with_target_file(&ctx.worktree_root, p) {
                    conflicts.insert(String::from_utf8_lossy(p).into_owned());
                }
            }
            for d in &target_dir_paths {
                if protected.conflicts_with_target_dir(&ctx.worktree_root, d) {
                    conflicts.insert(String::from_utf8_lossy(d).into_owned());
                }
            }
            for family in &merge_sim.derived_families {
                conflicts.extend(find_protected_paths_matching_derived_family(
                    &protected, family,
                ));
            }
        }
        if !conflicts.is_empty() {
            let blocking_paths: Vec<String> = conflicts.into_iter().collect();
            let preview = blocking_paths
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(AppError::repo_conflict(
                format!(
                    "执行{op_label}将覆盖工作区中的未跟踪或被忽略本地路径（{preview}），已拒绝执行以保护本地文件"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "stash_apply_would_overwrite_untracked_or_ignored",
                "stashPreserved": true,
                "conflictingPaths": blocking_paths,
            })));
        }
    }

    // 6. 检查嵌套仓/子模块边界并冻结全部受影响目标路径与祖先目录（含合并目录迁移派生落点）
    let wt_owned = ctx.worktree_root.clone();
    let op_id = ctx.operation_id.clone();
    let base_s = ctx.base_state_version;
    let base_i = ctx.base_index_version;
    let op_label_owned = op_label.to_string();
    let frozen_presences = tokio::task::spawn_blocking(move || {
        check_nested_repo_boundaries_and_freeze_sync(
            &wt_owned,
            &existing_gitlinks,
            &target_file_paths,
            &target_dir_paths,
            &target_modes,
            &op_id,
            base_s,
            base_i,
            &op_label_owned,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("冻结 Stash Apply 保护路径身份失败: {err}"))
    })??;

    Ok(StashApplyPreSpawnGuard {
        frozen_presences,
        pre_apply_index_entries,
        stash_p1_oid: p1_oid,
        stash_p2_oid: p2_oid,
        stash_p3_oid: p3_oid,
        sparse_checkout_active,
        pre_apply_skip_worktree_paths,
        simulated_merge_result_entries: merge_sim.result_tree_entries,
    })
}

fn format_mode_oid(entry: Option<&(String, String)>) -> String {
    match entry {
        Some((mode, oid)) => {
            let short = if oid.len() >= 12 { &oid[..12] } else { oid };
            format!("{mode}:{short}")
        }
        None => "<absent>".to_string(),
    }
}

/// Pop(`restoreIndex=true`) 在 Apply 干净无冲突后、执行 Drop 前，纯只读复核第二父独有暂存条目已可靠恢复到实时 Index（W3A-R3-P0-07）：
/// - 返回 `Err(err)` 表示只读复核命令失败（fail-closed，必须跳过 Drop 并保留备份）；
/// - 返回 `Ok(Err(mismatches))` 表示一条或多条独有暂存未正确恢复到 Index（含 stage != 0 冲突、内容/权限不符或三方合并未生效）；
/// - 返回 `Ok(Ok(()))` 表示已可靠确认全部独有暂存条目恢复到位，允许继续执行 Drop。
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_stash_index_only_entries_restored(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    base_commit_oid: &str,
    index_parent_oid: &str,
    current_head_oid: Option<&str>,
    expected_entries: &[StashExpectedIndexEntry],
    pre_apply_index_entries: &HashMap<Vec<u8>, (String, String)>,
    extra_envs: &[(OsString, OsString)],
) -> Result<Result<(), Vec<String>>, AppError> {
    if expected_entries.is_empty() {
        return Ok(Ok(()));
    }

    let post_idx = read_live_index_stage_entries_readonly(runner, ctx, false, extra_envs).await?;
    let live_stage0 = post_idx.stage0;
    let live_unmerged = post_idx.unmerged;
    let base_tree =
        read_ls_tree_entries_map_readonly(runner, ctx, base_commit_oid, extra_envs).await?;
    let stash_idx_tree =
        read_ls_tree_entries_map_readonly(runner, ctx, index_parent_oid, extra_envs).await?;
    let head_tree = if let Some(head_oid) = current_head_oid {
        read_ls_tree_entries_map_readonly(runner, ctx, head_oid, extra_envs).await?
    } else {
        HashMap::new()
    };

    let mut mismatches: Vec<String> = Vec::new();
    let mut check_paths: Vec<(Vec<u8>, String)> = Vec::with_capacity(expected_entries.len() * 2);
    let mut seen_paths: HashSet<Vec<u8>> = HashSet::with_capacity(expected_entries.len() * 2);

    // 1. 交叉校验 `expected_entries` 自身元数据与 `stash^2` / `stash^1` 权威树一致，并展开全部待检路径（含重命名旧路径）
    for entry in expected_entries {
        let expected_pair = entry
            .expected_mode
            .as_ref()
            .zip(entry.expected_oid.as_ref())
            .map(|(m, o)| (m.clone(), o.clone()));
        let tree_expected = stash_idx_tree.get(&entry.raw_path_bytes);
        if expected_pair.as_ref() != tree_expected {
            mismatches.push(format!(
                "{}（stash^2 树条目与预检独有暂存元数据不一致：预期 {}，树实测 {}）",
                entry.display_path,
                format_mode_oid(expected_pair.as_ref()),
                format_mode_oid(tree_expected)
            ));
        }

        let base_pair = entry
            .base_mode
            .as_ref()
            .zip(entry.base_oid.as_ref())
            .map(|(m, o)| (m.clone(), o.clone()));
        if matches!(entry.status_code, b'R' | b'C') {
            if let Some(ref old_p) = entry.old_path_bytes {
                let tree_old_base = base_tree.get(old_p);
                if base_pair.as_ref() != tree_old_base {
                    mismatches.push(format!(
                        "{}（stash^1 旧路径 '{}' 基准条目与预检元数据不一致）",
                        entry.display_path,
                        String::from_utf8_lossy(old_p)
                    ));
                }
                if entry.status_code == b'R' && seen_paths.insert(old_p.clone()) {
                    check_paths.push((old_p.clone(), String::from_utf8_lossy(old_p).into_owned()));
                }
            }
        } else {
            let tree_base = base_tree.get(&entry.raw_path_bytes);
            if base_pair.as_ref() != tree_base {
                mismatches.push(format!(
                    "{}（stash^1 基准条目与预检元数据不一致）",
                    entry.display_path
                ));
            }
        }

        if seen_paths.insert(entry.raw_path_bytes.clone()) {
            check_paths.push((entry.raw_path_bytes.clone(), entry.display_path.clone()));
        }
    }

    // 2. 逐路径校验实时 Index：拦截 stage != 0 冲突、非三方精确 `(mode, oid)` 失配及三方隔离模拟精确 `(mode, oid)` 失配（W3A-R4-P0-01）
    let mut three_way_paths: Vec<(Vec<u8>, String)> = Vec::new();
    for (raw_path, display_path) in check_paths {
        if live_unmerged.contains(&raw_path) {
            mismatches.push(format!(
                "{display_path}（暂存区存在未合并的 stage != 0 冲突条目）"
            ));
            continue;
        }

        let base_val = base_tree.get(&raw_path);
        let expected_val = stash_idx_tree.get(&raw_path);
        let head_val = head_tree.get(&raw_path);
        let pre_val = pre_apply_index_entries.get(&raw_path);
        let live_val = live_stage0.get(&raw_path);

        if head_val == base_val && pre_val == base_val {
            // 当前 HEAD 与写前 Index 对该路径均未偏离 stash^1：实时 Index 必须精确等于 stash^2 的 (mode, oid)
            if live_val != expected_val {
                mismatches.push(format!(
                    "{display_path}（暂存区未精确恢复为 stash^2 预期状态：预期 {}，实时 {}）",
                    format_mode_oid(expected_val),
                    format_mode_oid(live_val)
                ));
            }
            continue;
        }

        three_way_paths.push((raw_path, display_path));
    }

    // 三方合并分支：在隔离 Index + 隔离 ODB 上以 `--whitespace=nowarn` 精确重演 `stash^1 -> stash^2`，
    // 严格核对每条独有暂存路径的实时 `(mode, oid)` 等于隔离模拟预期值；无法模拟确认时 fail-closed 保留原 Stash
    if !three_way_paths.is_empty() {
        match simulate_stash_index_restore_three_way_readonly(
            runner,
            ctx,
            base_commit_oid,
            index_parent_oid,
            pre_apply_index_entries,
            extra_envs,
        )
        .await
        {
            Ok(simulated_stage0) => {
                for (raw_path, display_path) in three_way_paths {
                    let expected_three_way = simulated_stage0.get(&raw_path);
                    let live_val = live_stage0.get(&raw_path);
                    if live_val != expected_three_way {
                        mismatches.push(format!(
                            "{display_path}（三方合并后暂存区未精确匹配预期独有暂存结果：预期 {}，实时 {}）",
                            format_mode_oid(expected_three_way),
                            format_mode_oid(live_val)
                        ));
                    }
                }
            }
            Err(sim_err) => {
                let affected = three_way_paths
                    .iter()
                    .take(5)
                    .map(|(_, d)| d.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                mismatches.push(format!(
                    "三方合并场景下无法经隔离暂存区精确确认独有暂存内容（{affected}）已无损恢复：{sim_err}"
                ));
            }
        }
    }

    if mismatches.is_empty() {
        Ok(Ok(()))
    } else {
        Ok(Err(mismatches))
    }
}
