//! 暂存与撤暂存路径分类：扩展重命名对、校验路径集合并判定写入状态。

use super::stage_state::{
    AuthoritativeHeadTreeState, AuthoritativeIndexState, StageConflictContext, StagePathPlan,
    ValidatedWritePath,
};
use crate::git::reader;
use crate::ipc::AppError;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

fn is_safe_rename_pair_path(raw_bytes: &[u8]) -> bool {
    if raw_bytes.is_empty() || raw_bytes.contains(&0) {
        return false;
    }
    let is_windows = crate::platform::current_platform() == crate::platform::PlatformTarget::Windows;
    if raw_bytes[0] == b'/' || (is_windows && raw_bytes[0] == b'\\') {
        return false;
    }
    if is_windows && raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return false;
    }
    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." || seg.eq_ignore_ascii_case(b".git") {
            return false;
        }
    }
    if is_windows {
        for seg in raw_bytes.split(|&b| b == b'/' || b == b'\\') {
            if seg.is_empty() || seg == b"." || seg == b".." || seg.eq_ignore_ascii_case(b".git") {
                return false;
            }
        }
    }
    true
}

/// 合并实时权威 `git diff --cached` 与快照中的重命名对，仅保留配对删除/新增仍在 Index 中生效且路径安全的重命名对
pub(super) fn collect_verified_staged_rename_pairs(
    live_pairs: Vec<(Vec<u8>, Vec<u8>)>,
    snapshot_hints: &[(String, String)],
    index_state: &AuthoritativeIndexState,
    head_state: &AuthoritativeHeadTreeState,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut seen: HashSet<(Vec<u8>, Vec<u8>)> = HashSet::new();
    let mut verified: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();

    let mut try_add = |old_path: Vec<u8>, new_path: Vec<u8>| {
        if old_path == new_path
            || !is_safe_rename_pair_path(&old_path)
            || !is_safe_rename_pair_path(&new_path)
        {
            return;
        }
        if index_state.has_dir_prefix(&old_path)
            || index_state.has_dir_prefix(&new_path)
            || head_state.dir_prefixes.contains(&old_path)
            || head_state.dir_prefixes.contains(&new_path)
        {
            return;
        }
        // 配对删除仍在 Index 中（old 存在于 HEAD 但不存在于 Index）且配对新增仍在 Index 中（new 存在于 Index）
        let old_deleted_in_index = !index_state.exact_entries.contains_key(&old_path)
            && head_state.exact_entries.contains(&old_path);
        let new_present_in_index = index_state.exact_entries.contains_key(&new_path);
        if old_deleted_in_index
            && new_present_in_index
            && seen.insert((old_path.clone(), new_path.clone()))
        {
            verified.push((old_path, new_path));
        }
    };

    for (old_path, new_path) in live_pairs {
        try_add(old_path, new_path);
    }
    for (old_encoded, new_encoded) in snapshot_hints {
        if let (Ok(old_bytes), Ok(new_bytes)) = (
            reader::decode_repo_path_bytes(old_encoded),
            reader::decode_repo_path_bytes(new_encoded),
        ) {
            try_add(old_bytes, new_bytes);
        }
    }

    verified
}

/// 当调用方仅传入重命名新路径（或旧路径）时自动补全成对 `[old_path, new_path]` 并去重保序，杜绝遗留孤立删除或新增
pub(super) fn expand_unstage_paths_with_rename_pairs(
    raw_paths: Vec<Vec<u8>>,
    verified_pairs: &[(Vec<u8>, Vec<u8>)],
) -> Vec<Vec<u8>> {
    if verified_pairs.is_empty() {
        return raw_paths;
    }

    let cap = raw_paths.len().saturating_mul(2);
    let mut expanded = Vec::with_capacity(cap);
    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(cap);

    for path in raw_paths {
        let mut matched_any = false;
        for (old_path, new_path) in verified_pairs {
            if path == *new_path || path == *old_path {
                matched_any = true;
                if seen.insert(old_path.clone()) {
                    expanded.push(old_path.clone());
                }
                if seen.insert(new_path.clone()) {
                    expanded.push(new_path.clone());
                }
            }
        }
        if !matched_any && seen.insert(path.clone()) {
            expanded.push(path);
        }
    }

    expanded
}

pub(super) async fn classify_stage_paths_async(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: AuthoritativeIndexState,
    head_state: Option<AuthoritativeHeadTreeState>,
    conflict_ctx: StageConflictContext,
) -> Result<StagePathPlan, AppError> {
    let wt = worktree_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        classify_stage_paths_sync(&wt, paths, &index_state, head_state.as_ref(), &conflict_ctx)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining authoritative stage path verification: {err}"
        ))
    })?
}

fn classify_stage_paths_sync(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: &AuthoritativeIndexState,
    head_state: Option<&AuthoritativeHeadTreeState>,
    conflict_ctx: &StageConflictContext,
) -> Result<StagePathPlan, AppError> {
    let mut plan = StagePathPlan::default();

    // 第一阶段：按工作区真实文件类型与 Index 精确条目完成路径分流（禁止递归暂存目录）
    for path in paths {
        let display = String::from_utf8_lossy(&path.raw_bytes);
        let full_path = worktree_root.join(&path.rel_path);

        match fs::symlink_metadata(&full_path) {
            Ok(meta) if meta.is_dir() => {
                // 工作区是真实目录（非符号链接）：
                // 若它同时是 Index 中已追踪子项的祖先目录，则直接拒绝目录递归；
                // 仅当它是 Index 中精确存在的常规/符号链接文件（已追踪文件被删除且被同名目录取代）时，
                // 走精确索引移除，绝不走会递归扫描目录的 `git add`
                if index_state.has_dir_prefix(&path.raw_bytes) {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory in the index; file-level staging does not allow recursive directory paths"
                    )));
                }
                if index_state
                    .exact_entries
                    .get(&path.raw_bytes)
                    .copied()
                    .unwrap_or(false)
                {
                    plan.force_remove_paths.push(path.raw_bytes);
                } else {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory; file-level staging does not allow recursive directory paths"
                    )));
                }
            }
            Ok(_) => {
                // 工作区为普通文件或符号链接（符号链接本身按单文件暂存，不跟随目标目录）；
                // 即使该路径在 Index 中是目录前缀，也交由第二阶段核查是否已显式选中全部子项
                plan.add_paths.push(path.raw_bytes);
            }
            Err(err)
                if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::NotADirectory =>
            {
                if index_state.has_dir_prefix(&path.raw_bytes) {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory in the index; file-level staging does not allow recursive directory paths"
                    )));
                }
                // 工作区不存在（或祖先目录已被同名文件替换）：仅允许对 Index 中精确存在的已追踪删除项走精确移除
                if index_state.exact_entries.contains_key(&path.raw_bytes) {
                    plan.force_remove_paths.push(path.raw_bytes);
                } else {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' does not exist in worktree or index"
                    )));
                }
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed inspecting worktree path '{display}': {err}"
                )));
            }
        }
    }

    // 第二阶段：双向文件-目录祖先冲突校验，阻止 `git add` 隐式连带删除未选中的 Index 条目
    let force_remove_set: HashSet<&[u8]> =
        plan.force_remove_paths.iter().map(Vec::as_slice).collect();

    for add_path in &plan.add_paths {
        let requested_display = String::from_utf8_lossy(add_path);
        let requested_encoded = reader::encode_repo_path_bytes(add_path);

        // 方向 A（祖先文件冲突）：请求暂存 `d/private.txt`，但祖先 `d` 仍是 Index 中的文件且未被本次请求显式移除
        for (idx, &b) in add_path.iter().enumerate() {
            if b != b'/' || idx == 0 {
                continue;
            }
            let ancestor = &add_path[..idx];
            if index_state.exact_entries.contains_key(ancestor)
                && !force_remove_set.contains(ancestor)
            {
                let anc_display = String::from_utf8_lossy(ancestor);
                let anc_encoded = reader::encode_repo_path_bytes(ancestor);
                let in_head = head_state.is_some_and(|h| h.exact_entries.contains(ancestor));
                let head_suffix = if in_head {
                    " (also tracked in HEAD)"
                } else {
                    ""
                };
                return Err(AppError::repo_conflict(
                    format!(
                        "Cannot stage '{requested_display}': ancestor path '{anc_display}' is a tracked file in the index{head_suffix} and was not selected; staging would implicitly remove '{anc_display}'"
                    ),
                    Some(conflict_ctx.operation_id.clone()),
                    Some(conflict_ctx.base_state_version),
                    Some(conflict_ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "file_directory_ancestor_conflict",
                    "direction": "ancestor_file_in_index",
                    "requestedPath": requested_encoded,
                    "conflictingPaths": [anc_encoded],
                    "totalConflictingCount": 1,
                    "inHead": in_head,
                })));
            }
        }

        // 方向 B（后代文件冲突）：请求暂存普通文件/符号链接 `d`，但 Index 中仍存在未选中的子项（如 `d/file.txt`）
        if let Some(descendants) = index_state.dir_prefix_descendants.get(add_path.as_slice()) {
            let mut unselected: Vec<&[u8]> = descendants
                .iter()
                .map(Vec::as_slice)
                .filter(|desc| !force_remove_set.contains(*desc))
                .collect();
            if !unselected.is_empty() {
                unselected.sort_unstable();
                let total_count = unselected.len();
                let any_in_head = head_state
                    .is_some_and(|h| unselected.iter().any(|d| h.exact_entries.contains(*d)));
                let preview_names: Vec<String> = unselected
                    .iter()
                    .take(5)
                    .map(|d| format!("'{}'", String::from_utf8_lossy(d)))
                    .collect();
                let preview_str = if total_count > 5 {
                    format!(
                        "{}, ... (+{} more)",
                        preview_names.join(", "),
                        total_count - 5
                    )
                } else {
                    preview_names.join(", ")
                };
                let encoded_conflicts: Vec<String> = unselected
                    .iter()
                    .copied()
                    .take(32)
                    .map(reader::encode_repo_path_bytes)
                    .collect();
                return Err(AppError::repo_conflict(
                    format!(
                        "Cannot stage file '{requested_display}': index contains unselected descendant file(s) {preview_str}; staging would implicitly remove them"
                    ),
                    Some(conflict_ctx.operation_id.clone()),
                    Some(conflict_ctx.base_state_version),
                    Some(conflict_ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "file_directory_ancestor_conflict",
                    "direction": "descendant_files_in_index",
                    "requestedPath": requested_encoded,
                    "conflictingPaths": encoded_conflicts,
                    "totalConflictingCount": total_count,
                    "inHead": any_in_head,
                })));
            }
        }
    }

    Ok(plan)
}

pub(super) async fn validate_unstage_paths_async(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: AuthoritativeIndexState,
    head_state: Option<AuthoritativeHeadTreeState>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let wt = worktree_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        validate_unstage_paths_sync(&wt, paths, &index_state, head_state.as_ref())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining authoritative unstage path verification: {err}"
        ))
    })?
}

fn validate_unstage_paths_sync(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: &AuthoritativeIndexState,
    head_state: Option<&AuthoritativeHeadTreeState>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let mut raw_paths = Vec::with_capacity(paths.len());

    for path in paths {
        let display = String::from_utf8_lossy(&path.raw_bytes);

        if index_state.has_dir_prefix(&path.raw_bytes) {
            return Err(AppError::invalid_input(format!(
                "Repository path '{display}' is a directory in the index; file-level unstaging does not allow recursive directory paths"
            )));
        }
        if head_state.is_some_and(|h| h.dir_prefixes.contains(&path.raw_bytes)) {
            return Err(AppError::invalid_input(format!(
                "Repository path '{display}' is a directory in HEAD; file-level unstaging does not allow recursive directory paths"
            )));
        }

        let in_index = index_state.exact_entries.contains_key(&path.raw_bytes);
        let in_head = head_state.is_some_and(|h| h.exact_entries.contains(&path.raw_bytes));
        if !in_index && !in_head {
            let full_path = worktree_root.join(&path.rel_path);
            if let Ok(meta) = fs::symlink_metadata(&full_path) {
                if meta.is_dir() {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory; file-level unstaging does not allow directory paths"
                    )));
                }
            }
        }

        raw_paths.push(path.raw_bytes);
    }

    Ok(raw_paths)
}
