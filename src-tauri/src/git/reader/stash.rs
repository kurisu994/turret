//! Stash 只读读取引擎：列表枚举（含稳定 OID 身份、第二父暂存识别、第 3 父未跟踪判定与轻量元数据读取）与详情/单文件 Diff 预览

use super::commit_meta::{
    fetch_commit_tree_numstat, fetch_commit_tree_raw_entries,
    fetch_commit_tree_raw_entries_no_renames, map_raw_diff_status_code,
};
use super::stash_diff::read_stash_file_diff_preview_readonly;
use super::{
    decode_repo_path_bytes, format_repo_and_display_path, is_valid_oid_bytes,
    parse_nul_delimited_log_records, run_readonly_git, select_empty_tree_oid, trim_ascii_bytes,
    validate_handle_repo_id, verify_active_repo_session, verify_live_handle_paths_and_binding,
    verify_live_repo_paths_match_handle_async, GitRepoBinding, TrackedRawDiffEntry,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::ipc::{
    validate_stash_detail_request, validate_stash_list_request, AppError, FileChangeStatus,
    StashDetailRequest, StashDetailResponse, StashEntry, StashFileEntry, StashFileSource,
    StashListRequest, StashListResponse,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;

/// 内部只读解析后的单条 Stash reflog 原始记录（保留全部三个父提交：基准、Index 与未跟踪树）
#[derive(Debug, Clone)]
struct RawStashRecord {
    stash_oid: String,
    stash_tree_oid: String,
    index: u32,
    ref_name: String,
    branch_name: Option<String>,
    message: String,
    timestamp_ms: i64,
    base_commit_oid: String,
    index_parent_oid: Option<String>,
    untracked_parent_oid: Option<String>,
}

/// 单条 Stash 的三类变更条目汇总（工作树追踪、仅存于第二父的独有暂存、第三父未跟踪）
struct CollectedStashEntries {
    tracked: Vec<TrackedRawDiffEntry>,
    index_only: Vec<TrackedRawDiffEntry>,
    untracked: Vec<TrackedRawDiffEntry>,
    has_index_changes: bool,
}

/// 从 `%gd`（如 `stash@{0}` 或 `refs/stash@{2}`）解析 0-based 序号并规范化为 `stash@{n}`
pub(crate) fn parse_stash_reflog_selector(raw_selector: &str, fallback_index: u32) -> (u32, String) {
    let trimmed = raw_selector.trim();
    if let Some(open_idx) = trimmed.rfind("@{") {
        if let Some(close_rel) = trimmed[open_idx + 2..].find('}') {
            let num_str = &trimmed[open_idx + 2..open_idx + 2 + close_rel];
            if let Ok(parsed) = num_str.parse::<u32>() {
                return (parsed, format!("stash@{{{parsed}}}"));
            }
        }
    }
    (fallback_index, format!("stash@{{{fallback_index}}}"))
}

/// 从 Stash reflog / commit subject 文本解析原分支名与面向用户的备注信息
///
/// 常见格式：
/// - `On <branch>: <custom message>` -> `(Some(branch), custom_message)`
/// - `WIP on <branch>: <short_sha> <subject>` -> `(Some(branch), full_subject)`
/// - `On (no branch): <msg>` / `WIP on (no branch): ...` -> `(None, ...)`
pub(crate) fn parse_stash_branch_and_message(raw_subject: &str) -> (Option<String>, String) {
    let single_line = raw_subject
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches('\r')
        .trim();

    if let Some(rest) = single_line.strip_prefix("On ") {
        if let Some((branch_raw, msg_raw)) = rest.split_once(": ") {
            let branch_trim = branch_raw.trim();
            let branch_name = if branch_trim.is_empty() || branch_trim == "(no branch)" {
                None
            } else {
                Some(branch_trim.to_string())
            };
            let msg_trim = msg_raw.trim();
            let message = if msg_trim.is_empty() {
                single_line.to_string()
            } else {
                msg_trim.to_string()
            };
            return (branch_name, message);
        }
    }

    if let Some(rest) = single_line.strip_prefix("WIP on ") {
        if let Some((branch_raw, _desc)) = rest.split_once(": ") {
            let branch_trim = branch_raw.trim();
            let branch_name = if branch_trim.is_empty() || branch_trim == "(no branch)" {
                None
            } else {
                Some(branch_trim.to_string())
            };
            return (branch_name, single_line.to_string());
        }
    }

    (None, single_line.to_string())
}

/// 检查 `refs/stash` 是否存在（不存在时安全返回 `Ok(false)`，绝不报错）
async fn refs_stash_exists_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from("refs/stash"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "查询 Stash 引用状态已取消",
            None,
            None,
        ));
    }
    if output.success {
        return Ok(true);
    }
    if output.status_code == Some(1) {
        return Ok(false);
    }
    Err(output.to_git_error("检查 refs/stash 引用存在性失败", None))
}

/// 纯只读枚举当前仓库 `refs/stash` reflog 中的全部 Stash 原始记录
async fn list_raw_stash_records_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    empty_tree_oid: &str,
) -> Result<Vec<RawStashRecord>, AppError> {
    if !refs_stash_exists_readonly(runner, binding).await? {
        return Ok(Vec::new());
    }

    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let args = [
        OsString::from("log"),
        OsString::from("-g"),
        OsString::from("--no-show-signature"),
        OsString::from("--format=tformat:%H%x00%T%x00%gd%x00%P%x00%at%x00%gs%x00%s%x00"),
        OsString::from("refs/stash"),
        OsString::from("--"),
    ];
    let output = run_readonly_git(
        runner,
        binding,
        &extra_global,
        &args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "读取 Stash 列表已取消",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error("读取 Stash 列表（git log -g refs/stash）失败", None));
    }

    let records = parse_nul_delimited_log_records(&output.stdout, 7, "git log -g refs/stash")?;
    let mut parsed_list = Vec::with_capacity(records.len());

    for (pos, fields) in records.into_iter().enumerate() {
        let stash_oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
        if !is_valid_oid_bytes(stash_oid.as_bytes()) {
            return Err(AppError::git_error(
                format!("Stash 列表中包含非法提交 OID '{stash_oid}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        }
        let stash_tree_oid =
            String::from_utf8_lossy(trim_ascii_bytes(fields[1])).to_ascii_lowercase();

        let selector_raw = String::from_utf8_lossy(fields[2]);
        let fallback_idx = u32::try_from(pos).unwrap_or(u32::MAX);
        let (index, ref_name) = parse_stash_reflog_selector(&selector_raw, fallback_idx);

        let parents_raw = String::from_utf8_lossy(fields[3]);
        let parent_oids: Vec<String> = parents_raw
            .split_ascii_whitespace()
            .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
            .map(str::to_ascii_lowercase)
            .collect();
        let base_commit_oid = parent_oids
            .first()
            .cloned()
            .unwrap_or_else(|| empty_tree_oid.to_string());
        let index_parent_oid = parent_oids.get(1).cloned();
        let untracked_parent_oid = parent_oids.get(2).cloned();

        let ts_sec_str = String::from_utf8_lossy(fields[4]);
        let ts_sec = ts_sec_str.trim().parse::<i64>().unwrap_or(0);
        let timestamp_ms = ts_sec.saturating_mul(1_000);

        let reflog_msg = String::from_utf8_lossy(fields[5]);
        let commit_subject = String::from_utf8_lossy(fields[6]);
        let raw_label = if reflog_msg.trim().is_empty() {
            commit_subject.as_ref()
        } else {
            reflog_msg.as_ref()
        };
        let (branch_name, message) = parse_stash_branch_and_message(raw_label);

        parsed_list.push(RawStashRecord {
            stash_oid,
            stash_tree_oid,
            index,
            ref_name,
            branch_name,
            message,
            timestamp_ms,
            base_commit_oid,
            index_parent_oid,
            untracked_parent_oid,
        });
    }

    Ok(parsed_list)
}

/// 批量通过单次 `git log --no-walk` 解析多个父提交的树 OID（大幅减少列表场景的子进程数量，W3A-P2-01）
async fn batch_resolve_commit_tree_oids_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    commit_oids: &[String],
) -> Result<HashMap<String, String>, AppError> {
    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for oid in commit_oids {
        if seen.insert(oid.as_str()) {
            unique.push(oid.clone());
        }
    }
    if unique.is_empty() {
        return Ok(HashMap::new());
    }

    let mut result = HashMap::with_capacity(unique.len());
    // 分批调用避免超长命令行（每批 128 个 OID，仅需极少进程即可完成全表树对比）
    for chunk in unique.chunks(128) {
        let mut args = vec![
            OsString::from("log"),
            OsString::from("--no-walk=unsorted"),
            OsString::from("--no-show-signature"),
            OsString::from("--format=tformat:%H%x00%T%x00"),
        ];
        for oid in chunk {
            args.push(OsString::from(oid));
        }
        args.push(OsString::from("--"));
        let out = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                None,
                "批量读取 Stash 父提交树信息已取消",
                None,
                None,
            ));
        }
        if !out.success {
            return Err(out.to_git_error("批量解析 Stash 父提交树 OID 失败", None));
        }
        let rows = parse_nul_delimited_log_records(&out.stdout, 2, "git log --no-walk")?;
        for fields in rows {
            let cid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
            let tid = String::from_utf8_lossy(trim_ascii_bytes(fields[1])).to_ascii_lowercase();
            if is_valid_oid_bytes(cid.as_bytes()) && is_valid_oid_bytes(tid.as_bytes()) {
                result.insert(cid, tid);
            }
        }
    }
    Ok(result)
}

/// 纯只读统计单条 Stash 的追踪变更、仅存于第二父的独有暂存变更与第 3 父提交未跟踪文件（W3A-P1-03）
async fn collect_stash_entries_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    record: &RawStashRecord,
    tree_oids: Option<&HashMap<String, String>>,
    empty_tree_oid: &str,
) -> Result<CollectedStashEntries, AppError> {
    let base_tree = tree_oids.and_then(|m| m.get(&record.base_commit_oid).map(String::as_str));
    let index_tree = record
        .index_parent_oid
        .as_deref()
        .and_then(|oid| tree_oids.and_then(|m| m.get(oid).map(String::as_str)));
    let untracked_tree = record
        .untracked_parent_oid
        .as_deref()
        .and_then(|oid| tree_oids.and_then(|m| m.get(oid).map(String::as_str)));

    let tracked = if base_tree.is_some_and(|bt| bt == record.stash_tree_oid) {
        Vec::new()
    } else {
        fetch_commit_tree_raw_entries(runner, binding, &record.base_commit_oid, &record.stash_oid)
            .await?
    };

    let (index_only, has_index_changes) = if let Some(ref second_parent) = record.index_parent_oid {
        let index_equals_base = match (base_tree, index_tree) {
            (Some(bt), Some(it)) => bt == it,
            _ => false,
        };
        if index_equals_base {
            (Vec::new(), false)
        } else {
            let index_entries = fetch_commit_tree_raw_entries(
                runner,
                binding,
                &record.base_commit_oid,
                second_parent,
            )
            .await?;
            let has_index = !index_entries.is_empty();
            let index_equals_wt = index_tree.is_some_and(|it| it == record.stash_tree_oid);
            if index_equals_wt || !has_index {
                (Vec::new(), has_index)
            } else {
                // W3A-R2-P0-07：按三棵树（Base / 第二父 Index / 工作树 Stash）的原始路径、blob OID、文件模式与重命名关系精确比较：
                // 凡是相对 Base 在 Index 发生变化（Base -> Index），且在 Index 与工作树之间（Index -> Worktree）
                // 该条目的原始新路径或旧路径存在任意内容/模式/存在性/重命名差异，均属于默认 `restoreIndex=false` 无法保留的独有暂存内容！
                // 覆盖 A->B->A、同路径 A->B->C、模式变化（如 100644->100755->100644）及重命名被工作树覆盖的全部场景。
                let wt_vs_index_raw = fetch_commit_tree_raw_entries_no_renames(
                    runner,
                    binding,
                    second_parent,
                    &record.stash_oid,
                )
                .await?;
                let mut wt_differs_from_index_paths: HashSet<Vec<u8>> =
                    HashSet::with_capacity(wt_vs_index_raw.len() * 2);
                for diff_entry in wt_vs_index_raw {
                    if !diff_entry.old_path_bytes.is_empty() {
                        wt_differs_from_index_paths.insert(diff_entry.old_path_bytes);
                    }
                    if !diff_entry.new_path_bytes.is_empty() {
                        wt_differs_from_index_paths.insert(diff_entry.new_path_bytes);
                    }
                }
                let only: Vec<TrackedRawDiffEntry> = index_entries
                    .into_iter()
                    .filter(|e| {
                        wt_differs_from_index_paths.contains(&e.new_path_bytes)
                            || (matches!(e.status_code, b'R' | b'C')
                                && wt_differs_from_index_paths.contains(&e.old_path_bytes))
                    })
                    .collect();
                (only, has_index)
            }
        }
    } else {
        (Vec::new(), false)
    };

    let untracked = if let Some(ref third_parent) = record.untracked_parent_oid {
        if untracked_tree.is_some_and(|ut| ut == empty_tree_oid) {
            Vec::new()
        } else {
            fetch_commit_tree_raw_entries(runner, binding, empty_tree_oid, third_parent).await?
        }
    } else {
        Vec::new()
    };

    Ok(CollectedStashEntries {
        tracked,
        index_only,
        untracked,
        has_index_changes,
    })
}

/// Stash 第二父（Index）相对基准提交存在、且未体现在工作树差异里的单条独有暂存预期条目（W3A-R3-P0-07）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StashExpectedIndexEntry {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) display_path: String,
    pub(crate) old_path_bytes: Option<Vec<u8>>,
    pub(crate) status_code: u8,
    pub(crate) base_mode: Option<String>,
    pub(crate) base_oid: Option<String>,
    pub(crate) expected_mode: Option<String>,
    pub(crate) expected_oid: Option<String>,
}

/// Stash 第二父（Index）独有暂存内容只读检查的强类型结果（绝不静默吞错或将缺失第二父当作无独有暂存，W3A-R3-P0-07）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StashSecondParentInspection {
    /// 已确认存在有效第二父提交，且不存在未体现在工作树差异里的独有暂存变更
    NoIndexOnlyChanges,
    /// 已确认存在有效第二父提交，且存在必须在 Pop 删除备份前确认恢复的独有暂存变更条目
    HasIndexOnlyChanges {
        base_commit_oid: String,
        index_parent_oid: String,
        entries: Vec<StashExpectedIndexEntry>,
    },
    /// 目标提交缺少标准 Stash 的第二父（Index）提交（如异常构造的单父或零父提交）
    MissingSecondParent { parent_count: usize },
}

/// 检查指定 Stash 是否包含仅保存于第二父（Index）且未体现在工作树差异里的独有暂存条目（供 Pop 防丢与写后 Index 复核护栏调用，W3A-R3-P0-07）
pub(crate) async fn inspect_stash_index_only_paths_readonly(
    runner: &ProcessRunner,
    worktree_root: &std::path::Path,
    git_dir: &std::path::Path,
    common_dir: &std::path::Path,
    is_linked_worktree: bool,
    stash_oid_lower: &str,
) -> Result<StashSecondParentInspection, AppError> {
    let binding = GitRepoBinding {
        worktree_root: worktree_root.to_path_buf(),
        git_dir: git_dir.to_path_buf(),
        common_dir: common_dir.to_path_buf(),
        is_linked_worktree,
    };
    let empty_tree_oid = select_empty_tree_oid(git_dir, common_dir);
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=tformat:%T%x00%P%x00"),
        OsString::from(stash_oid_lower),
        OsString::from("--"),
    ];
    let out = run_readonly_git(runner, &binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            None,
            "核验 Stash 第二父暂存内容已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(out.to_git_error("读取 Stash 父提交信息失败", None));
    }
    let rows = parse_nul_delimited_log_records(&out.stdout, 2, "git log stash parents")?;
    let Some(fields) = rows.first() else {
        return Err(AppError::git_error(
            format!("未能读取 Stash 提交（OID {stash_oid_lower}）的父提交元数据"),
            None,
            None,
            None,
            None,
            None,
        ));
    };
    let stash_tree_oid =
        String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
    if !is_valid_oid_bytes(stash_tree_oid.as_bytes()) {
        return Err(AppError::git_error(
            format!("Stash 提交（OID {stash_oid_lower}）包含非法树对象 OID '{stash_tree_oid}'"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let parents_raw = String::from_utf8_lossy(fields[1]);
    let parent_oids: Vec<String> = parents_raw
        .split_ascii_whitespace()
        .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
        .map(str::to_ascii_lowercase)
        .collect();
    if parent_oids.len() < 2 {
        return Ok(StashSecondParentInspection::MissingSecondParent {
            parent_count: parent_oids.len(),
        });
    }
    let base_commit_oid = parent_oids[0].clone();
    let index_parent_oid = parent_oids[1].clone();

    let tree_oids = batch_resolve_commit_tree_oids_readonly(
        runner,
        &binding,
        &[base_commit_oid.clone(), index_parent_oid.clone()],
    )
    .await?;
    if !tree_oids.contains_key(&index_parent_oid)
        || (base_commit_oid != empty_tree_oid && !tree_oids.contains_key(&base_commit_oid))
    {
        return Err(AppError::git_error(
            format!(
                "未能解析 Stash 提交（OID {stash_oid_lower}）第二父（OID {index_parent_oid}）或基准父提交树对象"
            ),
            None,
            None,
            None,
            None,
            None,
        ));
    }

    let record = RawStashRecord {
        stash_oid: stash_oid_lower.to_string(),
        stash_tree_oid,
        index: 0,
        ref_name: "stash@{0}".to_string(),
        branch_name: None,
        message: String::new(),
        timestamp_ms: 0,
        base_commit_oid: base_commit_oid.clone(),
        index_parent_oid: Some(index_parent_oid.clone()),
        untracked_parent_oid: None,
    };
    let collected = collect_stash_entries_readonly(
        runner,
        &binding,
        &record,
        Some(&tree_oids),
        empty_tree_oid,
    )
    .await?;
    if collected.index_only.is_empty() {
        return Ok(StashSecondParentInspection::NoIndexOnlyChanges);
    }

    let entries = collected
        .index_only
        .into_iter()
        .map(|entry| {
            let display_path = format_repo_and_display_path(&entry.new_path_bytes).1;
            let old_path_bytes = if matches!(entry.status_code, b'R' | b'C') {
                Some(entry.old_path_bytes)
            } else {
                None
            };
            StashExpectedIndexEntry {
                raw_path_bytes: entry.new_path_bytes,
                display_path,
                old_path_bytes,
                status_code: entry.status_code,
                base_mode: entry.old_mode,
                base_oid: entry.old_oid,
                expected_mode: entry.new_mode,
                expected_oid: entry.new_oid,
            }
        })
        .collect();
    Ok(StashSecondParentInspection::HasIndexOnlyChanges {
        base_commit_oid,
        index_parent_oid,
        entries,
    })
}

/// 纯只读列出当前仓库全部 Stash 条目（默认捕获当前活跃会话令牌）
pub async fn list_stashes(
    handle: &RepoHandle,
    request: StashListRequest,
) -> Result<StashListResponse, AppError> {
    list_stashes_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读列出当前仓库全部 Stash 条目（默认捕获当前活跃会话令牌）
pub async fn list_stashes_with_env(
    handle: &RepoHandle,
    request: StashListRequest,
    env_state: &EnvFixState,
) -> Result<StashListResponse, AppError> {
    let session_token = handle.session_token();
    list_stashes_for_session_with_env(handle, &session_token, request, env_state).await
}

/// 在不可变仓库会话令牌约束下纯只读列出当前仓库全部 Stash 条目（W3A-P1-10 / W3A-P2-01 / W3A-R2-P1-08）
pub async fn list_stashes_for_session_with_env(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashListRequest,
    env_state: &EnvFixState,
) -> Result<StashListResponse, AppError> {
    list_stashes_for_session_with_env_internal(handle, session_token, request, env_state, None)
        .await
}

#[cfg(test)]
pub(crate) async fn list_stashes_for_session_with_hook_for_test<H>(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashListRequest,
    env_state: &EnvFixState,
    after_final_path_await_hook: H,
) -> Result<StashListResponse, AppError>
where
    H: FnOnce() + Send + 'static,
{
    list_stashes_for_session_with_env_internal(
        handle,
        session_token,
        request,
        env_state,
        Some(Box::new(after_final_path_await_hook)),
    )
    .await
}

async fn list_stashes_for_session_with_env_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashListRequest,
    env_state: &EnvFixState,
    after_final_path_await_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<StashListResponse, AppError> {
    validate_stash_list_request(&request)?;
    validate_handle_repo_id(handle, &request.repo_id)?;
    verify_active_repo_session(handle, session_token, "list_stashes")?;

    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    verify_active_repo_session(handle, session_token, "list_stashes")?;
    let (state_version, _index_version) = handle.current_versions();
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let empty_tree_oid = select_empty_tree_oid(&live_paths.git_dir, &live_paths.common_dir);

    let raw_records = list_raw_stash_records_readonly(&runner, &binding, empty_tree_oid).await?;

    // 批量一次解析全部父提交的树 OID，避免每条 Stash 重复拉起多余 diff-tree 进程
    let mut parent_ids: Vec<String> = Vec::with_capacity(raw_records.len() * 3);
    for rec in &raw_records {
        if rec.base_commit_oid != empty_tree_oid {
            parent_ids.push(rec.base_commit_oid.clone());
        }
        if let Some(ref p2) = rec.index_parent_oid {
            parent_ids.push(p2.clone());
        }
        if let Some(ref p3) = rec.untracked_parent_oid {
            parent_ids.push(p3.clone());
        }
    }
    let tree_oids =
        batch_resolve_commit_tree_oids_readonly(&runner, &binding, &parent_ids).await?;

    let mut entries = Vec::with_capacity(raw_records.len());
    for record in raw_records {
        let collected = collect_stash_entries_readonly(
            &runner,
            &binding,
            &record,
            Some(&tree_oids),
            empty_tree_oid,
        )
        .await?;
        let has_untracked = !collected.untracked.is_empty();
        let file_count = u32::try_from(
            collected
                .tracked
                .len()
                .saturating_add(collected.index_only.len())
                .saturating_add(collected.untracked.len()),
        )
        .unwrap_or(u32::MAX);
        entries.push(StashEntry {
            stash_oid: record.stash_oid,
            index: record.index,
            ref_name: record.ref_name,
            branch_name: record.branch_name,
            message: record.message,
            timestamp_ms: record.timestamp_ms,
            base_commit_oid: record.base_commit_oid,
            has_untracked,
            has_index_changes: collected.has_index_changes,
            file_count,
        });
    }

    // W3A-R2-P1-08：先完成全部异步路径复核，再在最后一次 await 之后零 await 复核不可变原会话令牌代次
    verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;
    if let Some(hook) = after_final_path_await_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("执行 list_stashes 测试钩子失败: {err}"))
        })?;
    }
    verify_active_repo_session(handle, session_token, "list_stashes")?;

    Ok(StashListResponse {
        repo_id: handle.repo_id().to_string(),
        state_version,
        stashes: entries,
    })
}

/// 仅查询单条目标 OID 的 Stash 摘要元数据（供 Save 写后装配 `createdEntry`，避免在写锁内重扫全表，W3A-P2-01）
pub(crate) async fn read_single_stash_entry_summary_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    target_oid_lower: &str,
    env_state: &EnvFixState,
) -> Result<Option<StashEntry>, AppError> {
    verify_active_repo_session(handle, session_token, "read_single_stash_entry")?;
    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let empty_tree_oid = select_empty_tree_oid(&live_paths.git_dir, &live_paths.common_dir);

    let raw_records = list_raw_stash_records_readonly(&runner, &binding, empty_tree_oid).await?;
    let matched: Vec<RawStashRecord> = raw_records
        .into_iter()
        .filter(|rec| rec.stash_oid == target_oid_lower)
        .collect();
    if matched.len() != 1 {
        return Ok(None);
    }
    let record = matched.into_iter().next().expect("exactly one matched");
    let mut parent_ids = Vec::with_capacity(3);
    if record.base_commit_oid != empty_tree_oid {
        parent_ids.push(record.base_commit_oid.clone());
    }
    if let Some(ref p2) = record.index_parent_oid {
        parent_ids.push(p2.clone());
    }
    if let Some(ref p3) = record.untracked_parent_oid {
        parent_ids.push(p3.clone());
    }
    let tree_oids =
        batch_resolve_commit_tree_oids_readonly(&runner, &binding, &parent_ids).await?;
    let collected = collect_stash_entries_readonly(
        &runner,
        &binding,
        &record,
        Some(&tree_oids),
        empty_tree_oid,
    )
    .await?;

    let has_untracked = !collected.untracked.is_empty();
    let file_count = u32::try_from(
        collected
            .tracked
            .len()
            .saturating_add(collected.index_only.len())
            .saturating_add(collected.untracked.len()),
    )
    .unwrap_or(u32::MAX);

    verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;
    verify_active_repo_session(handle, session_token, "read_single_stash_entry")?;
    Ok(Some(StashEntry {
        stash_oid: record.stash_oid,
        index: record.index,
        ref_name: record.ref_name,
        branch_name: record.branch_name,
        message: record.message,
        timestamp_ms: record.timestamp_ms,
        base_commit_oid: record.base_commit_oid,
        has_untracked,
        has_index_changes: collected.has_index_changes,
        file_count,
    }))
}

/// 按 `expectedStashOid` 校验身份后纯只读获取指定 Stash 的元数据、文件变更列表与单文件 Diff 预览
pub async fn get_stash_detail(
    handle: &RepoHandle,
    request: StashDetailRequest,
) -> Result<StashDetailResponse, AppError> {
    get_stash_detail_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 按 `expectedStashOid` 纯只读获取指定 Stash 详情与 Diff 预览
pub async fn get_stash_detail_with_env(
    handle: &RepoHandle,
    request: StashDetailRequest,
    env_state: &EnvFixState,
) -> Result<StashDetailResponse, AppError> {
    let session_token = handle.session_token();
    get_stash_detail_for_session_with_env(handle, &session_token, request, env_state).await
}

/// 在不可变仓库会话令牌约束下按唯一 `expectedStashOid` 纯只读获取指定 Stash 详情与 Diff 预览（W3A-P1-02 / P1-03 / P1-05 / P1-06 / P1-10 / W3A-R2-P1-08）
pub async fn get_stash_detail_for_session_with_env(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDetailRequest,
    env_state: &EnvFixState,
) -> Result<StashDetailResponse, AppError> {
    get_stash_detail_for_session_with_env_internal(handle, session_token, request, env_state, None)
        .await
}

#[cfg(test)]
pub(crate) async fn get_stash_detail_for_session_with_hook_for_test<H>(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDetailRequest,
    env_state: &EnvFixState,
    after_final_path_await_hook: H,
) -> Result<StashDetailResponse, AppError>
where
    H: FnOnce() + Send + 'static,
{
    get_stash_detail_for_session_with_env_internal(
        handle,
        session_token,
        request,
        env_state,
        Some(Box::new(after_final_path_await_hook)),
    )
    .await
}

async fn get_stash_detail_for_session_with_env_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashDetailRequest,
    env_state: &EnvFixState,
    after_final_path_await_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<StashDetailResponse, AppError> {
    validate_stash_detail_request(&request)?;
    validate_handle_repo_id(handle, &request.repo_id)?;
    verify_active_repo_session(handle, session_token, "get_stash_detail")?;

    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    verify_active_repo_session(handle, session_token, "get_stash_detail")?;
    let (state_version, index_version) = handle.current_versions();
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let empty_tree_oid = select_empty_tree_oid(&live_paths.git_dir, &live_paths.common_dir);

    let expected_oid_lower = request.expected_stash_oid.to_ascii_lowercase();
    let raw_records = list_raw_stash_records_readonly(&runner, &binding, empty_tree_oid).await?;
    let matches: Vec<RawStashRecord> = raw_records
        .into_iter()
        .filter(|item| item.stash_oid == expected_oid_lower)
        .collect();

    let record = match matches.len() {
        0 => {
            return Err(AppError::stale_state(
                format!(
                    "未在当前 Stash 列表中找到预期条目（OID {expected_oid_lower}），Stash 列表可能已发生变化，请刷新后重试"
                ),
                None,
                Some(state_version),
                Some(index_version),
            ));
        }
        1 => matches.into_iter().next().expect("exactly one match"),
        dup_count => {
            let refs: Vec<String> = matches.iter().map(|m| m.ref_name.clone()).collect();
            return Err(AppError::repo_conflict(
                format!(
                    "Stash 列表中存在 {dup_count} 条相同提交 OID（{expected_oid_lower}）的重复记录（{}），为避免读取歧义已拒绝查询详情",
                    refs.join(", ")
                ),
                None,
                Some(state_version),
                Some(index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ambiguous_duplicate_stash_oid",
                "expectedStashOid": expected_oid_lower,
                "duplicateCount": dup_count,
                "matchingRefs": refs,
            })));
        }
    };

    let mut parent_ids = Vec::with_capacity(3);
    if record.base_commit_oid != empty_tree_oid {
        parent_ids.push(record.base_commit_oid.clone());
    }
    if let Some(ref p2) = record.index_parent_oid {
        parent_ids.push(p2.clone());
    }
    if let Some(ref p3) = record.untracked_parent_oid {
        parent_ids.push(p3.clone());
    }
    let tree_oids =
        batch_resolve_commit_tree_oids_readonly(&runner, &binding, &parent_ids).await?;

    let collected = collect_stash_entries_readonly(
        &runner,
        &binding,
        &record,
        Some(&tree_oids),
        empty_tree_oid,
    )
    .await?;

    let tracked_numstat = if !collected.tracked.is_empty() {
        fetch_commit_tree_numstat(
            &runner,
            &binding,
            &record.base_commit_oid,
            &record.stash_oid,
        )
        .await?
    } else {
        HashMap::new()
    };
    let index_only_numstat = if let Some(ref second_parent) = record.index_parent_oid {
        if !collected.index_only.is_empty() {
            fetch_commit_tree_numstat(
                &runner,
                &binding,
                &record.base_commit_oid,
                second_parent,
            )
            .await?
        } else {
            HashMap::new()
        }
    } else {
        HashMap::new()
    };
    let untracked_numstat = if let Some(ref third_parent) = record.untracked_parent_oid {
        if !collected.untracked.is_empty() {
            fetch_commit_tree_numstat(&runner, &binding, empty_tree_oid, third_parent).await?
        } else {
            HashMap::new()
        }
    } else {
        HashMap::new()
    };

    let total_files = collected.tracked.len()
        + collected.index_only.len()
        + collected.untracked.len();
    let mut files = Vec::with_capacity(total_files);
    let mut raw_by_index: Vec<TrackedRawDiffEntry> = Vec::with_capacity(total_files);

    for raw_entry in collected.tracked {
        let (repo_path, display_path) = format_repo_and_display_path(&raw_entry.new_path_bytes);
        let old_path = if matches!(raw_entry.status_code, b'R' | b'C') {
            Some(raw_entry.old_encoded_path.clone())
        } else {
            None
        };
        let status = map_raw_diff_status_code(raw_entry.status_code);
        let (additions, deletions) = tracked_numstat
            .get(&repo_path)
            .copied()
            .unwrap_or((None, None));
        files.push(StashFileEntry {
            repo_path,
            display_path,
            old_path,
            status,
            source: StashFileSource::Worktree,
            is_untracked: false,
            is_index_only: false,
            additions,
            deletions,
        });
        raw_by_index.push(raw_entry);
    }

    for raw_entry in collected.index_only {
        let (repo_path, display_path) = format_repo_and_display_path(&raw_entry.new_path_bytes);
        let old_path = if matches!(raw_entry.status_code, b'R' | b'C') {
            Some(raw_entry.old_encoded_path.clone())
        } else {
            None
        };
        let status = map_raw_diff_status_code(raw_entry.status_code);
        let (additions, deletions) = index_only_numstat
            .get(&repo_path)
            .copied()
            .unwrap_or((None, None));
        files.push(StashFileEntry {
            repo_path,
            display_path,
            old_path,
            status,
            source: StashFileSource::IndexOnly,
            is_untracked: false,
            is_index_only: true,
            additions,
            deletions,
        });
        raw_by_index.push(raw_entry);
    }

    for raw_entry in collected.untracked {
        let (repo_path, display_path) = format_repo_and_display_path(&raw_entry.new_path_bytes);
        let (additions, deletions) = untracked_numstat
            .get(&repo_path)
            .copied()
            .unwrap_or((None, None));
        files.push(StashFileEntry {
            repo_path,
            display_path,
            old_path: None,
            status: FileChangeStatus::Untracked,
            source: StashFileSource::Untracked,
            is_untracked: true,
            is_index_only: false,
            additions,
            deletions,
        });
        raw_by_index.push(raw_entry);
    }

    let has_untracked = files.iter().any(|f| f.is_untracked);
    let file_count = u32::try_from(files.len()).unwrap_or(u32::MAX);
    let entry = StashEntry {
        stash_oid: record.stash_oid.clone(),
        index: record.index,
        ref_name: record.ref_name.clone(),
        branch_name: record.branch_name.clone(),
        message: record.message.clone(),
        timestamp_ms: record.timestamp_ms,
        base_commit_oid: record.base_commit_oid.clone(),
        has_untracked,
        has_index_changes: collected.has_index_changes,
        file_count,
    };

    let preview_idx: Option<usize> = if let Some(ref requested_preview_path) = request.preview_path
    {
        let req_bytes = decode_repo_path_bytes(requested_preview_path)?;
        let (canonical_req_path, _) = format_repo_and_display_path(&req_bytes);
        let found = match request.preview_source {
            Some(expected_source) => files
                .iter()
                .position(|f| f.repo_path == canonical_req_path && f.source == expected_source),
            None => files.iter().position(|f| f.repo_path == canonical_req_path),
        };
        match found {
            Some(idx) => Some(idx),
            None => {
                let source_suffix = request
                    .preview_source
                    .map(|src| format!("（来源 {src:?}）"))
                    .unwrap_or_default();
                return Err(AppError::invalid_input(format!(
                    "指定预览文件 '{requested_preview_path}'{source_suffix}不在目标 Stash（OID {}）的变更清单中",
                    record.stash_oid
                )));
            }
        }
    } else if !files.is_empty() {
        Some(0)
    } else {
        None
    };

    let preview = if let Some(idx) = preview_idx {
        Some(
            read_stash_file_diff_preview_readonly(
                &runner,
                &binding,
                &record.base_commit_oid,
                &record.stash_oid,
                record.index_parent_oid.as_deref(),
                record.untracked_parent_oid.as_deref(),
                &files[idx],
                raw_by_index.get(idx),
                empty_tree_oid,
            )
            .await?,
        )
    } else {
        None
    };

    // W3A-R2-P1-08：先完成全部异步路径复核，再在最后一次 await 之后零 await 复核不可变原会话令牌代次
    verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;
    if let Some(hook) = after_final_path_await_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("执行 get_stash_detail 测试钩子失败: {err}"))
        })?;
    }
    verify_active_repo_session(handle, session_token, "get_stash_detail")?;

    Ok(StashDetailResponse {
        repo_id: handle.repo_id().to_string(),
        state_version,
        entry,
        files,
        preview,
    })
}
