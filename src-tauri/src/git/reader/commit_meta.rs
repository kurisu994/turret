//! 提交详情元数据、父摘要与树变更读取。

use super::{
    encode_repo_path_bytes, format_repo_and_display_path, is_valid_oid_bytes,
    parse_decorate_badges, parse_git_diff_raw_z, parse_nul_delimited_log_records,
    read_remote_symref_names_readonly, resolve_commit_oid_readonly, run_readonly_git,
    select_commit_parent_base, short_oid, split_commit_message_raw, trim_ascii_bytes,
    validate_git_rev_arg, validate_handle_repo_id, validate_non_empty_token,
    verify_active_repo_session, verify_live_handle_paths_and_binding,
    verify_live_repo_paths_match_handle_async, GitRepoBinding, TrackedRawDiffEntry,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::CommitDetailRequest;
use crate::ipc::CommitDetailResponse;
use crate::ipc::CommitFileEntry;
use crate::ipc::CommitParentSummary;
use crate::ipc::FileChangeStatus;
use crate::repo_manager::RepoHandle;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::ffi::OsString;

/// 单个提交的完整头信息与提交说明解析结果
pub(super) struct ParsedCommitDetailMeta {
    pub(super) oid: String,
    pub(super) parent_oids: Vec<String>,
    author_name: String,
    author_email: String,
    author_timestamp_sec: i64,
    committer_name: String,
    committer_email: String,
    committer_timestamp_sec: i64,
    ref_badges: Vec<String>,
    pub(super) subject: String,
    pub(super) body: String,
}

/// 纯只读读取单个提交的完整元数据（含作者、提交者、全部父节点 OID、引用徽标与基于完整原始 `%B` 拆分的 `subject` + `body`）
pub(super) async fn read_commit_detail_meta_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    commit_oid: &str,
    remote_symrefs: &BTreeSet<String>,
) -> Result<ParsedCommitDetailMeta, AppError> {
    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--decorate=full"),
        OsString::from(
            "--format=tformat:%H%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%D%x00%B%x00",
        ),
        OsString::from(commit_oid),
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
            "Commit metadata lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git log metadata lookup failed for commit '{commit_oid}'"),
            None,
        ));
    }

    let mut records =
        parse_nul_delimited_log_records(&output.stdout, 10, "git log commit metadata")?;
    let Some(fields) = records.pop() else {
        return Err(AppError::git_error(
            format!("Empty commit metadata output for commit '{commit_oid}'"),
            None,
            None,
            None,
            None,
            None,
        ));
    };

    let oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
    if !is_valid_oid_bytes(oid.as_bytes()) {
        return Err(AppError::git_error(
            format!("Malformed commit OID '{oid}' in metadata output"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let raw_parents = String::from_utf8_lossy(fields[1]);
    let parent_oids: Vec<String> = raw_parents
        .split_ascii_whitespace()
        .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
        .map(str::to_ascii_lowercase)
        .collect();
    let author_name = String::from_utf8_lossy(fields[2]).into_owned();
    let author_email = String::from_utf8_lossy(fields[3]).into_owned();
    let author_ts_str = String::from_utf8_lossy(fields[4]);
    let committer_name = String::from_utf8_lossy(fields[5]).into_owned();
    let committer_email = String::from_utf8_lossy(fields[6]).into_owned();
    let committer_ts_str = String::from_utf8_lossy(fields[7]);
    let raw_decorate = String::from_utf8_lossy(fields[8]);
    let raw_message = String::from_utf8_lossy(fields[9]);

    let author_timestamp_sec = author_ts_str.trim().parse::<i64>().map_err(|_| {
        AppError::git_error(
            format!("Invalid author timestamp '{author_ts_str}' for commit '{oid}'"),
            None,
            None,
            None,
            None,
            None,
        )
    })?;
    let committer_timestamp_sec = committer_ts_str.trim().parse::<i64>().map_err(|_| {
        AppError::git_error(
            format!("Invalid committer timestamp '{committer_ts_str}' for commit '{oid}'"),
            None,
            None,
            None,
            None,
            None,
        )
    })?;

    let (subject, body) = split_commit_message_raw(&raw_message);

    Ok(ParsedCommitDetailMeta {
        oid,
        parent_oids,
        author_name,
        author_email,
        author_timestamp_sec,
        committer_name,
        committer_email,
        committer_timestamp_sec,
        ref_badges: parse_decorate_badges(&raw_decorate, remote_symrefs),
        subject,
        body,
    })
}

/// 纯只读批量读取所有父提交的 `(oid, short_oid, subject)` 摘要（严格保持原 `parent_oids` 顺序，基于 `%B` 与 NUL 分隔）
pub(super) async fn read_commit_parent_summaries_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    parent_oids: &[String],
) -> Result<Vec<CommitParentSummary>, AppError> {
    if parent_oids.is_empty() {
        return Ok(Vec::new());
    }
    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let mut args = vec![
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("--no-walk"),
        OsString::from("--format=tformat:%H%x00%B%x00"),
    ];
    for p_oid in parent_oids {
        args.push(OsString::from(p_oid));
    }
    args.push(OsString::from("--"));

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
            "Commit parent summaries lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error("git log --no-walk failed for parent summaries", None));
    }

    let records = parse_nul_delimited_log_records(&output.stdout, 2, "git log parent summaries")?;
    let mut subject_by_oid: HashMap<String, String> = HashMap::with_capacity(records.len());
    for fields in records {
        let oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
        let raw_message = String::from_utf8_lossy(fields[1]);
        let (subject, _body) = split_commit_message_raw(&raw_message);
        subject_by_oid.insert(oid, subject);
    }

    Ok(parent_oids
        .iter()
        .map(|p_oid| CommitParentSummary {
            oid: p_oid.clone(),
            short_oid: short_oid(p_oid).to_string(),
            subject: subject_by_oid.get(p_oid).cloned().unwrap_or_default(),
        })
        .collect())
}

/// 纯只读执行 `git diff-tree -r -M -z --no-commit-id --raw --no-abbrev <base_oid> <commit_oid>`
pub(super) async fn fetch_commit_tree_raw_entries(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_oid: &str,
    commit_oid: &str,
) -> Result<Vec<TrackedRawDiffEntry>, AppError> {
    fetch_commit_tree_raw_entries_with_renames(runner, binding, base_oid, commit_oid, true).await
}

/// 纯只读执行 `git diff-tree -r --no-renames -z --no-commit-id --raw --no-abbrev <base_oid> <commit_oid>`（按原始路径与模式/OID 精确对比两棵树）
pub(super) async fn fetch_commit_tree_raw_entries_no_renames(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_oid: &str,
    commit_oid: &str,
) -> Result<Vec<TrackedRawDiffEntry>, AppError> {
    fetch_commit_tree_raw_entries_with_renames(runner, binding, base_oid, commit_oid, false).await
}

async fn fetch_commit_tree_raw_entries_with_renames(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_oid: &str,
    commit_oid: &str,
    detect_renames: bool,
) -> Result<Vec<TrackedRawDiffEntry>, AppError> {
    let args = [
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
        OsString::from(commit_oid),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit tree diff raw lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git diff-tree --raw failed for '{base_oid}'..'{commit_oid}'"),
            None,
        ));
    }
    Ok(parse_git_diff_raw_z(&output.stdout))
}

/// 纯只读执行 `git diff-tree -r -M -z --no-commit-id --numstat <base_oid> <commit_oid>` 采集每文件增删行统计
pub(super) async fn fetch_commit_tree_numstat(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_oid: &str,
    commit_oid: &str,
) -> Result<HashMap<String, (Option<u32>, Option<u32>)>, AppError> {
    let args = [
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("-M"),
        OsString::from("-z"),
        OsString::from("--no-commit-id"),
        OsString::from("--numstat"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(base_oid),
        OsString::from(commit_oid),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit tree diff numstat lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git diff-tree --numstat failed for '{base_oid}'..'{commit_oid}'"),
            None,
        ));
    }

    let mut stats: HashMap<String, (Option<u32>, Option<u32>)> = HashMap::new();
    let parts: Vec<&[u8]> = output.stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < parts.len() {
        let rec = parts[idx];
        idx += 1;
        if rec.is_empty() {
            continue;
        }
        let mut tabs = rec.splitn(3, |&b| b == b'\t');
        let (Some(adds_raw), Some(dels_raw), Some(path_part)) =
            (tabs.next(), tabs.next(), tabs.next())
        else {
            continue;
        };
        let encoded_path = if path_part.is_empty() {
            if idx + 1 >= parts.len() {
                break;
            }
            let new_p = parts[idx + 1];
            idx += 2;
            encode_repo_path_bytes(new_p)
        } else {
            encode_repo_path_bytes(path_part)
        };

        let parsed_pair = if adds_raw == b"-" || dels_raw == b"-" {
            (None, None)
        } else {
            let adds = std::str::from_utf8(adds_raw)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|v| u32::try_from(v).unwrap_or(u32::MAX));
            let dels = std::str::from_utf8(dels_raw)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|v| u32::try_from(v).unwrap_or(u32::MAX));
            (adds, dels)
        };

        stats
            .entry(encoded_path)
            .and_modify(|existing| match (*existing, parsed_pair) {
                ((Some(a1), Some(d1)), (Some(a2), Some(d2))) => {
                    *existing = (Some(a1.saturating_add(a2)), Some(d1.saturating_add(d2)));
                }
                _ => {
                    *existing = (None, None);
                }
            })
            .or_insert(parsed_pair);
    }

    Ok(stats)
}

/// 将 `git diff-tree --raw` 状态码映射为 `FileChangeStatus`
pub(super) fn map_raw_diff_status_code(code: u8) -> FileChangeStatus {
    match code {
        b'A' => FileChangeStatus::Added,
        b'M' => FileChangeStatus::Modified,
        b'D' => FileChangeStatus::Deleted,
        b'R' => FileChangeStatus::Renamed,
        b'C' => FileChangeStatus::Copied,
        b'T' => FileChangeStatus::TypeChanged,
        b'U' => FileChangeStatus::Conflicted,
        _ => FileChangeStatus::Modified,
    }
}

/// 获取指定提交的完整元数据、全部 Parent 摘要与按所选 Parent（根提交对比空树）计算的变更文件列表及行统计
pub async fn get_commit_detail(
    handle: &RepoHandle,
    request: CommitDetailRequest,
) -> Result<CommitDetailResponse, AppError> {
    get_commit_detail_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读获取提交详情与变更文件清单
pub async fn get_commit_detail_with_env(
    handle: &RepoHandle,
    request: CommitDetailRequest,
    env_state: &EnvFixState,
) -> Result<CommitDetailResponse, AppError> {
    validate_handle_repo_id(handle, &request.repo_id)?;
    validate_non_empty_token("requestId", &request.request_id)?;
    validate_git_rev_arg("commitOid", &request.commit_oid)?;
    if let Some(parent_oid) = request.parent_oid.as_deref() {
        validate_git_rev_arg("parentOid", parent_oid)?;
    }

    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "get_commit_detail")?;

    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    let resolved_commit_oid =
        resolve_commit_oid_readonly(&runner, &binding, &request.commit_oid, "commitOid").await?;
    let remote_symrefs = read_remote_symref_names_readonly(&runner, &binding).await?;
    let meta =
        read_commit_detail_meta_readonly(&runner, &binding, &resolved_commit_oid, &remote_symrefs)
            .await?;
    let (selected_parent_oid, base_oid) = select_commit_parent_base(
        &runner,
        &binding,
        &live_paths,
        &meta.oid,
        &meta.parent_oids,
        request.parent_oid.as_deref(),
    )
    .await?;

    let parents =
        read_commit_parent_summaries_readonly(&runner, &binding, &meta.parent_oids).await?;
    let raw_entries =
        fetch_commit_tree_raw_entries(&runner, &binding, &base_oid, &meta.oid).await?;
    let numstat_map = fetch_commit_tree_numstat(&runner, &binding, &base_oid, &meta.oid).await?;

    let mut files = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let (repo_path, display_path) = format_repo_and_display_path(&entry.new_path_bytes);
        let old_path = if matches!(entry.status_code, b'R' | b'C') {
            Some(entry.old_encoded_path)
        } else {
            None
        };
        let status = map_raw_diff_status_code(entry.status_code);
        let (additions, deletions) = numstat_map.get(&repo_path).copied().unwrap_or((None, None));
        files.push(CommitFileEntry {
            repo_path,
            display_path,
            old_path,
            status,
            additions,
            deletions,
        });
    }

    verify_active_repo_session(handle, &session_token, "get_commit_detail")?;
    verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;

    Ok(CommitDetailResponse {
        repo_id: handle.repo_id().to_string(),
        request_id: request.request_id,
        commit_oid: meta.oid,
        selected_parent_oid,
        parent_oids: meta.parent_oids,
        parents,
        subject: meta.subject,
        body: meta.body,
        author_name: meta.author_name,
        author_email: meta.author_email,
        author_timestamp_sec: meta.author_timestamp_sec,
        committer_name: meta.committer_name,
        committer_email: meta.committer_email,
        committer_timestamp_sec: meta.committer_timestamp_sec,
        ref_badges: meta.ref_badges,
        files,
    })
}
