//! Wave 3A 共享子模块 gitlink 与嵌套 Git 仓库边界守卫（W3A-R2-P0-09 / W3A-R6-P0-01 / W3A-R7-P0-01）：
//! - 由 Hard Reset、首次 Revert、Revert Continue、Revert Abort 与 Stash Save 共同复用；
//! - 同时核对目标树条目与受保护边界（现有 gitlink + 磁盘嵌套仓库）之间的同名、祖先与后代关系，
//!   并在目标条目将以非目录覆盖磁盘现有目录时深度探测其子树内的嵌套仓库，彻底防止 Git `entry.c:remove_subtree` 递归销毁嵌套仓库；
//! - 拒绝时返回结构化 `RepoConflict`，放行时冻结所有保留边界的磁盘存在性与物理节点身份供临写前零 `.await` 复核。

use super::stage_state::insert_parent_dir_prefixes;
use super::wave3a_support::{
    build_isolated_odb_aux_git_command, git_rel_bytes_to_worktree_path,
    is_nested_git_repo_dir_sync, probe_frozen_path_presence_sync, DiskEntryKind,
    FrozenPathPresence,
};
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// 受保护嵌套仓库/子模块边界与对应冻结磁盘存在性返回类型
pub(super) type GitlinkTransitionBaseline = (HashSet<Vec<u8>>, Vec<(Vec<u8>, FrozenPathPresence)>);

/// 非目录替换现有目录时递归探测嵌套 `.git` 仓库的最大安全深度
const MAX_NESTED_REPO_PROBE_DEPTH: usize = 64;

/// 判断 `child` 是否严格位于 `parent` 路径之下（即 `child` 以 `parent/` 开头）
pub(super) fn is_descendant_raw_path(parent: &[u8], child: &[u8]) -> bool {
    child.len() > parent.len() && child.starts_with(parent) && child[parent.len()] == b'/'
}

/// 解析 `git ls-tree -r -t -z` 输出为 `(mode, obj_type, raw_path)` 列表
pub(super) fn parse_ls_tree_with_types_z(stdout: &[u8]) -> Vec<(String, String, Vec<u8>)> {
    let mut entries = Vec::new();
    for rec in stdout.split(|&b| b == 0) {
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
    entries
}

/// 纯只读枚举指定树或提交的全部文件、符号链接、gitlink 与目录条目 `(mode, obj_type, raw_path)`（支持隔离 ODB）
pub(super) async fn read_tree_entries_with_types_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tree_or_commit_oid: &str,
    isolated_odb_dir: Option<&Path>,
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
    let cmd = match isolated_odb_dir {
        Some(odb_dir) => {
            build_isolated_odb_aux_git_command(runner, ctx, odb_dir, &args, extra_envs)?
        }
        None => build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?,
    };
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取目标树条目用于嵌套仓库边界校验已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-tree -r -t (gitlink boundary check)",
        ));
    }
    Ok(parse_ls_tree_with_types_z(&out.stdout))
}

/// 纯只读读取当前 Index 全部 stage（0..=3）中的 `160000` gitlink 路径集合
pub(super) async fn read_index_gitlink_paths_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashSet<Vec<u8>>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取当前暂存区 gitlink 列表已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files --stage (gitlink boundary check)",
        ));
    }
    let mut gitlinks = HashSet::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(_oid), Some(_stage)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if mode == "160000" {
            let path = &rec[tab_idx + 1..];
            if !path.is_empty() {
                gitlinks.insert(path.to_vec());
            }
        }
    }
    Ok(gitlinks)
}

/// 将 Index stage-0 映射展开为 `(mode, obj_type, raw_path)`（补全所有父目录 `040000 tree` 供边界校验）
pub(super) fn build_tree_entries_from_index_stage0(
    index_entries: &BTreeMap<Vec<u8>, (String, String)>,
) -> Vec<(String, String, Vec<u8>)> {
    let mut entries = Vec::with_capacity(index_entries.len() * 2);
    let mut dirs: HashSet<Vec<u8>> = HashSet::new();
    for (path, (mode, _oid)) in index_entries {
        if path.is_empty() {
            continue;
        }
        let obj_type = if mode == "160000" {
            "commit"
        } else if mode == "040000" {
            "tree"
        } else {
            "blob"
        };
        entries.push((mode.clone(), obj_type.to_string(), path.clone()));
        insert_parent_dir_prefixes(path, &mut dirs);
    }
    for dir in dirs {
        entries.push(("040000".to_string(), "tree".to_string(), dir));
    }
    entries
}

/// 当目标树条目将以非目录覆盖磁盘现有目录时，有界 DFS 探测其子树内是否存在任何未登记嵌套 Git 仓库（防 `remove_subtree` 递归销毁）
fn collect_nested_git_repos_under_dir_sync(
    root_raw: &[u8],
    root_full: &Path,
    out_protected: &mut HashSet<Vec<u8>>,
) {
    if is_nested_git_repo_dir_sync(root_full) {
        out_protected.insert(root_raw.to_vec());
        return;
    }

    let mut stack: Vec<(Vec<u8>, PathBuf, usize)> =
        vec![(root_raw.to_vec(), root_full.to_path_buf(), 0)];
    while let Some((cur_raw, cur_full, depth)) = stack.pop() {
        if depth >= MAX_NESTED_REPO_PROBE_DEPTH {
            // 超出安全深度无法排除嵌套仓库，保守登记为受保护边界
            out_protected.insert(cur_raw);
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&cur_full) else {
            out_protected.insert(cur_raw);
            continue;
        };
        for entry_res in read_dir {
            let Ok(entry) = entry_res else {
                out_protected.insert(cur_raw.clone());
                continue;
            };
            let file_name = entry.file_name();
            let name_bytes = file_name.as_encoded_bytes();
            if name_bytes.is_empty() {
                continue;
            }
            let child_full = cur_full.join(&file_name);
            let Ok(meta) = fs::symlink_metadata(&child_full) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let mut child_raw = Vec::with_capacity(cur_raw.len() + 1 + name_bytes.len());
            child_raw.extend_from_slice(&cur_raw);
            child_raw.push(b'/');
            child_raw.extend_from_slice(name_bytes);
            if is_nested_git_repo_dir_sync(&child_full) {
                out_protected.insert(child_raw);
            } else {
                stack.push((child_raw, child_full, depth + 1));
            }
        }
    }
}

/// 共享子模块 gitlink 与嵌套 Git 仓库边界类型转换校验（W3A-R2-P0-09 / W3A-R6-P0-01 / W3A-R7-P0-01）：
/// - 同时检查目标路径本身、祖先路径替换为非目录以及后代路径覆盖子模块/嵌套仓库内部三种破坏场景；
/// - 当目标树包含非目录非 gitlink 条目且磁盘对应路径为真实目录时，额外扫描其子树内的未登记嵌套仓库；
/// - 放行时冻结全部受保护边界路径的磁盘存在性与物理节点身份（存在且非目录时同样拒绝）。
#[allow(clippy::too_many_arguments)]
pub(super) fn check_gitlink_and_nested_repo_transitions_sync(
    worktree_root: &Path,
    existing_gitlinks: &HashSet<Vec<u8>>,
    target_tree_entries: &[(String, String, Vec<u8>)],
    operation_id: &str,
    base_state_version: u64,
    base_index_version: u64,
    op_label: &str,
    error_reason: &str,
) -> Result<GitlinkTransitionBaseline, AppError> {
    let mut blocked_reasons: BTreeSet<String> = BTreeSet::new();
    let mut conflicting_paths: BTreeSet<String> = BTreeSet::new();

    // 1. 收集受保护边界：现有 gitlink + 目标路径及其祖先上的嵌套仓库 + 被非目录目标覆盖目录子树内的嵌套仓库
    let mut protected_nested_dirs: HashSet<Vec<u8>> = existing_gitlinks.clone();
    let mut candidate_dirs: HashSet<Vec<u8>> = HashSet::new();
    for (t_mode, _obj_type, path) in target_tree_entries {
        candidate_dirs.insert(path.clone());
        insert_parent_dir_prefixes(path, &mut candidate_dirs);

        if t_mode != "040000" && t_mode != "160000" {
            if let Ok(full) = git_rel_bytes_to_worktree_path(worktree_root, path) {
                if let Ok(meta) = fs::symlink_metadata(&full) {
                    if !meta.file_type().is_symlink() && meta.is_dir() {
                        collect_nested_git_repos_under_dir_sync(
                            path,
                            &full,
                            &mut protected_nested_dirs,
                        );
                    }
                }
            }
        }
    }
    for cand in &candidate_dirs {
        if let Ok(full) = git_rel_bytes_to_worktree_path(worktree_root, cand) {
            if is_nested_git_repo_dir_sync(&full) {
                protected_nested_dirs.insert(cand.clone());
            }
        }
    }

    // 2. 逐项核对每个受保护 gitlink / 已初始化子模块 / 嵌套仓库边界与目标树的转换关系（同名 / 后代 / 祖先）
    for boundary in &protected_nested_dirs {
        let boundary_display = String::from_utf8_lossy(boundary).into_owned();
        let mut boundary_parents: HashSet<Vec<u8>> = HashSet::new();
        insert_parent_dir_prefixes(boundary, &mut boundary_parents);

        for (t_mode, _t_type, t_path) in target_tree_entries {
            if t_path == boundary {
                if t_mode != "160000" {
                    conflicting_paths.insert(boundary_display.clone());
                    blocked_reasons.insert(format!(
                        "{boundary_display}（目标模式 {t_mode} 将替换子模块/嵌套仓库）"
                    ));
                }
            } else if is_descendant_raw_path(boundary, t_path) {
                conflicting_paths.insert(boundary_display.clone());
                blocked_reasons.insert(format!(
                    "{boundary_display}（目标树包含后代路径 '{}'，将覆盖子模块/嵌套仓库）",
                    String::from_utf8_lossy(t_path)
                ));
            } else if boundary_parents.contains(t_path) && t_mode != "040000" {
                conflicting_paths.insert(boundary_display.clone());
                blocked_reasons.insert(format!(
                    "{boundary_display}（祖先路径 '{}' 在目标中为非目录模式 {t_mode}，可能触发递归删除嵌套仓库）",
                    String::from_utf8_lossy(t_path)
                ));
            }
        }
    }

    if !blocked_reasons.is_empty() {
        let reasons_vec: Vec<String> = blocked_reasons.into_iter().collect();
        let paths_vec: Vec<String> = conflicting_paths.into_iter().collect();
        let preview = reasons_vec
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        return Err(AppError::repo_conflict(
            format!(
                "执行{op_label}涉及子模块 gitlink 或嵌套 Git 仓库类型转换（{preview}），即使禁用子模块递归仍可能递归清除嵌套仓库内部提交与本地文件，已拒绝执行以保护数据"
            ),
            Some(operation_id.to_string()),
            Some(base_state_version),
            Some(base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": error_reason,
            "blockedTransitions": reasons_vec,
            "conflictingPaths": paths_vec,
        })));
    }

    // 3. 冻结所有保留边界路径的磁盘存在性与物理节点身份（防止 spawn 前发生类型漂移）
    let mut frozen = Vec::with_capacity(protected_nested_dirs.len());
    for boundary in &protected_nested_dirs {
        let presence = probe_frozen_path_presence_sync(worktree_root, boundary)?;
        if let FrozenPathPresence::Present { kind, .. } = presence {
            if kind != DiskEntryKind::Dir {
                return Err(AppError::repo_conflict(
                    format!(
                        "子模块 gitlink 路径 '{}' 当前在磁盘上不是目录（类型 {:?}），已拒绝执行{op_label}",
                        String::from_utf8_lossy(boundary),
                        kind
                    ),
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": error_reason,
                    "conflictingPaths": [String::from_utf8_lossy(boundary).into_owned()],
                })));
            }
        }
        frozen.push((boundary.clone(), presence));
    }

    Ok((protected_nested_dirs, frozen))
}
