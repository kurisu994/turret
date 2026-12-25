//! 提交历史分页日志读取。

use super::{
    is_commit_ancestor_readonly, is_valid_oid_bytes, lookup_history_cursor_anchor,
    make_stale_state_error, parse_decorate_badges, parse_nul_delimited_log_records,
    probe_head_state_readonly, read_remote_symref_names_readonly, record_history_cursor_anchor,
    resolve_commit_oid_readonly, run_readonly_git, short_oid, split_commit_message_raw,
    trim_ascii_bytes, validate_handle_repo_id, verify_active_repo_session,
    verify_live_handle_paths_and_binding, verify_live_repo_paths_match_handle_async,
    GitRepoBinding, HistoryCursorAnchorKey, MAX_SCAN_CONSISTENCY_RETRIES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::validate_history_request;
use crate::ipc::AppError;
use crate::ipc::CommitHistoryCursor;
use crate::ipc::CommitHistoryPage;
use crate::ipc::CommitHistoryRequest;
use crate::ipc::CommitSummaryEntry;
use crate::ipc::HeadKind;
use crate::repo_manager::RepoHandle;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::time::Duration;

/// 解析 `git log --decorate=full --format=tformat:...%x00` 输出的提交摘要列表（P1-16 + P2-06）
pub(super) fn parse_history_log_nul(
    stdout: &[u8],
    head_oid: Option<&str>,
    remote_symrefs: &BTreeSet<String>,
) -> Result<Vec<CommitSummaryEntry>, AppError> {
    let records = parse_nul_delimited_log_records(stdout, 8, "git log history")?;
    let mut entries = Vec::with_capacity(records.len());

    for fields in records {
        let oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
        if !is_valid_oid_bytes(oid.as_bytes()) {
            return Err(AppError::git_error(
                format!("Malformed commit OID in git log output: '{oid}'"),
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
        let committer_ts_str = String::from_utf8_lossy(fields[5]);
        let raw_decorate = String::from_utf8_lossy(fields[6]);
        let raw_message = String::from_utf8_lossy(fields[7]);

        let author_timestamp_sec = author_ts_str.trim().parse::<i64>().map_err(|_| {
            AppError::git_error(
                format!("Invalid author timestamp in git log output: '{author_ts_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let committer_timestamp_sec = committer_ts_str.trim().parse::<i64>().map_err(|_| {
            AppError::git_error(
                format!("Invalid committer timestamp in git log output: '{committer_ts_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let ref_badges = parse_decorate_badges(&raw_decorate, remote_symrefs);
        let (subject, _body) = split_commit_message_raw(&raw_message);
        let is_head = head_oid.is_some_and(|h| h.eq_ignore_ascii_case(&oid));
        let is_merge = parent_oids.len() >= 2;
        let is_root = parent_oids.is_empty();

        let short_oid_str = short_oid(&oid).to_string();
        entries.push(CommitSummaryEntry {
            oid,
            short_oid: short_oid_str,
            subject,
            author_name,
            author_email,
            author_timestamp_sec,
            committer_timestamp_sec,
            parent_oids,
            ref_badges,
            is_head,
            is_merge,
            is_root,
        });
    }
    Ok(entries)
}

/// 纯只读按 `(skip, max_count)` 拉取指定提交起点的有序历史窗口（使用 `%B` 与无歧义 NUL 分隔）
pub(super) async fn fetch_history_log_slice(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tip_oid: &str,
    skip: u64,
    max_count: u32,
    head_oid: Option<&str>,
    remote_symrefs: &BTreeSet<String>,
) -> Result<Vec<CommitSummaryEntry>, AppError> {
    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("--decorate=full"),
        OsString::from(format!("--skip={skip}")),
        OsString::from("-n"),
        OsString::from(max_count.to_string()),
        OsString::from("--format=tformat:%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%D%x00%B%x00"),
        OsString::from(tip_oid),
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
            "Commit history log read cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(&format!("git log failed for revision '{tip_oid}'"), None));
    }
    parse_history_log_nul(&output.stdout, head_oid, remote_symrefs)
}

/// 当游标偏移需要重定位时，在固定提交图 `git rev-list` 序中定位 `target_oid` 的精确下标
pub(super) async fn find_commit_index_in_rev_list(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tip_oid: &str,
    target_oid: &str,
) -> Result<Option<u64>, AppError> {
    let args = [
        OsString::from("rev-list"),
        OsString::from(tip_oid),
        OsString::from("--"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit history cursor lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git rev-list failed for revision '{tip_oid}'"),
            None,
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for (idx, line) in text.lines().enumerate() {
        if line.trim().eq_ignore_ascii_case(target_oid) {
            return Ok(Some(idx as u64));
        }
    }
    Ok(None)
}

/// 分页列出指定仓库或指定引用的提交历史（支持稳定游标绑定提交图无重复无遗漏翻页、同时间戳提交、根提交、合并提交与 Unborn HEAD 安全空页）
pub async fn list_history(
    handle: &RepoHandle,
    request: CommitHistoryRequest,
) -> Result<CommitHistoryPage, AppError> {
    list_history_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读分页列出提交历史（P1-11 游标绑定首次提交图 + P1-12 版本与 HEAD 一致性）
pub async fn list_history_with_env(
    handle: &RepoHandle,
    request: CommitHistoryRequest,
    env_state: &EnvFixState,
) -> Result<CommitHistoryPage, AppError> {
    validate_history_request(&request)?;
    validate_handle_repo_id(handle, &request.repo_id)?;
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "list_history")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let session_gen = session_token.session_generation();

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, &session_token, "list_history")?;

        let snapshot = handle.refresh_snapshot(None).await?;
        let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;

        let before_head = probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
        let before_versions = handle.current_versions();
        if before_versions != (snapshot.state_version, snapshot.index_version)
            || before_head.0 != snapshot.head_kind
            || before_head.1 != snapshot.head_branch
            || before_head.2 != snapshot.head_oid
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD or version drifted before listing history for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let (head_kind, head_branch, head_oid) = before_head.clone();

        // Unborn 空仓库浏览 HEAD 或当前未出生分支时返回空页而不崩溃
        let target_is_unborn = match request.ref_name.as_deref() {
            None => head_kind == HeadKind::Unborn || head_oid.is_none(),
            Some(ref_name) if head_kind == HeadKind::Unborn => {
                ref_name == "HEAD"
                    || head_branch.as_deref() == Some(ref_name)
                    || head_branch
                        .as_deref()
                        .is_some_and(|branch| ref_name == format!("refs/heads/{branch}"))
            }
            Some(_) => false,
        };

        if target_is_unborn {
            if request.cursor.is_some() {
                return Err(make_stale_state_error(
                    handle,
                    "History cursor is no longer valid on an unborn HEAD",
                ));
            }
            verify_active_repo_session(handle, &session_token, "list_history")?;
            verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;
            return Ok(CommitHistoryPage {
                repo_id: handle.repo_id().to_string(),
                ref_name: request.ref_name,
                request_id: request.request_id,
                state_version: snapshot.state_version,
                entries: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }

        let current_tip_oid = match request.ref_name.as_deref() {
            Some(ref_name) => {
                resolve_commit_oid_readonly(&runner, &binding, ref_name, "refName").await?
            }
            None => head_oid.clone().ok_or_else(|| {
                AppError::invalid_input("HEAD does not point to any commit in this repository")
            })?,
        };

        let remote_symrefs = read_remote_symref_names_readonly(&runner, &binding).await?;
        let limit = request.limit as usize;

        // P1-11：通过服务端锚点将游标严格绑定到首次查询的提交图顶点 `pinned_tip_oid`；
        // 翻页期间若切分支、非快进改写或无法证明游标与当前提交图的连续性，必须返回 `StaleState`
        let (pinned_tip_oid, anchor_head_kind, anchor_head_branch, remaining, start_offset) =
            if let Some(cursor) = request.cursor.as_ref() {
                let lookup_key = HistoryCursorAnchorKey {
                    repo_id: handle.repo_id().to_string(),
                    session_generation: session_gen,
                    ref_name: request.ref_name.clone(),
                    cursor: cursor.clone(),
                };
                let Some(anchor) = lookup_history_cursor_anchor(&lookup_key) else {
                    return Err(make_stale_state_error(
                        handle,
                        format!(
                            "History cursor '{}' is expired or not bound to an active commit graph traversal; restart pagination",
                            cursor.last_oid
                        ),
                    ));
                };

                // 当按 HEAD（`refName` 为 `None` 或 `HEAD`/`@`）分页时，若期间发生切分支或切换分离头，直接判定提交图漂移
                let targets_head = request.ref_name.is_none()
                    || matches!(request.ref_name.as_deref(), Some("HEAD" | "@"));
                if targets_head
                    && (head_kind != anchor.initial_head_kind
                        || head_branch != anchor.initial_head_branch)
                {
                    return Err(make_stale_state_error(
                        handle,
                        format!(
                            "HEAD branch drifted during history pagination (initial={:?}/{:?}, current={:?}/{:?}); restart pagination",
                            anchor.initial_head_kind,
                            anchor.initial_head_branch,
                            head_kind,
                            head_branch,
                        ),
                    ));
                }

                // 核验首次固定的提交图顶点 `pinned_tip_oid` 仍与当前引用保持快进祖先连续性；
                // 若发生回退、切到仅含游标提交的侧枝、rebase 或替换合并父提交，则无法证明连续，直接返回 `StaleState`
                if current_tip_oid != anchor.pinned_tip_oid {
                    let is_continuous = is_commit_ancestor_readonly(
                        &runner,
                        &binding,
                        &anchor.pinned_tip_oid,
                        &current_tip_oid,
                        "History pagination continuity check cancelled",
                    )
                    .await
                    .unwrap_or(false);
                    if !is_continuous {
                        return Err(make_stale_state_error(
                            handle,
                            format!(
                                "Target ref tip drifted non-continuously during history pagination: pinned tip '{}' is not an ancestor of current tip '{}'",
                                anchor.pinned_tip_oid, current_tip_oid
                            ),
                        ));
                    }
                }

                let cursor_oid = if cursor.last_oid.len() < 40 {
                    resolve_commit_oid_readonly(
                        &runner,
                        &binding,
                        &cursor.last_oid,
                        "cursor.lastOid",
                    )
                    .await?
                } else {
                    cursor.last_oid.trim().to_ascii_lowercase()
                };

                // 始终沿首次查询固定的不可变提交图 `anchor.pinned_tip_oid` 续读，杜绝合并侧枝静默丢失或同时间戳乱序
                let fast_match = if cursor.offset > 0 {
                    let anchor_skip = cursor.offset - 1;
                    let batch = fetch_history_log_slice(
                        &runner,
                        &binding,
                        &anchor.pinned_tip_oid,
                        anchor_skip,
                        request.limit.saturating_add(2),
                        head_oid.as_deref(),
                        &remote_symrefs,
                    )
                    .await?;
                    if batch
                        .first()
                        .is_some_and(|entry| entry.oid.eq_ignore_ascii_case(&cursor_oid))
                    {
                        let rest: Vec<CommitSummaryEntry> = batch.into_iter().skip(1).collect();
                        Some((rest, cursor.offset))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let (rest, next_start_offset) = match fast_match {
                    Some(hit) => hit,
                    None => {
                        let Some(found_idx) = find_commit_index_in_rev_list(
                            &runner,
                            &binding,
                            &anchor.pinned_tip_oid,
                            &cursor_oid,
                        )
                        .await?
                        else {
                            return Err(make_stale_state_error(
                                handle,
                                format!(
                                    "History cursor commit '{cursor_oid}' is no longer reachable from pinned commit graph '{}'",
                                    anchor.pinned_tip_oid
                                ),
                            ));
                        };
                        let next_skip = found_idx.saturating_add(1);
                        let rest = fetch_history_log_slice(
                            &runner,
                            &binding,
                            &anchor.pinned_tip_oid,
                            next_skip,
                            request.limit.saturating_add(1),
                            head_oid.as_deref(),
                            &remote_symrefs,
                        )
                        .await?;
                        (rest, next_skip)
                    }
                };

                (
                    anchor.pinned_tip_oid,
                    anchor.initial_head_kind,
                    anchor.initial_head_branch,
                    rest,
                    next_start_offset,
                )
            } else {
                let rest = fetch_history_log_slice(
                    &runner,
                    &binding,
                    &current_tip_oid,
                    0,
                    request.limit.saturating_add(1),
                    head_oid.as_deref(),
                    &remote_symrefs,
                )
                .await?;
                (
                    current_tip_oid.clone(),
                    head_kind,
                    head_branch.clone(),
                    rest,
                    0u64,
                )
            };

        let has_more = remaining.len() > limit;
        let mut entries = remaining;
        entries.truncate(limit);

        let next_cursor = if has_more {
            entries.last().map(|last| CommitHistoryCursor {
                last_oid: last.oid.clone(),
                last_committer_timestamp_sec: last.committer_timestamp_sec,
                offset: start_offset.saturating_add(entries.len() as u64),
            })
        } else {
            None
        };

        // 读后复核会话存活、路径身份、HEAD 与版本号一致（若按显式 refName 查询，一并复核该引用未漂移）
        verify_active_repo_session(handle, &session_token, "list_history")?;
        let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let after_head =
            probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
        let after_versions = handle.current_versions();
        let after_tip_matches = match request.ref_name.as_deref() {
            Some(ref_name) => {
                resolve_commit_oid_readonly(&runner, &after_binding, ref_name, "refName")
                    .await
                    .ok()
                    .as_deref()
                    == Some(current_tip_oid.as_str())
            }
            None => after_head.2.as_deref() == Some(current_tip_oid.as_str()),
        };

        if after_binding != binding
            || after_head != before_head
            || !after_tip_matches
            || after_versions != (snapshot.state_version, snapshot.index_version)
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository state changed concurrently while reading commit history for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        // 所有一致性校验通过后，将下一页游标继续绑定到同一 `pinned_tip_oid` 与初始 HEAD 语义
        if let Some(ref next_cur) = next_cursor {
            record_history_cursor_anchor(
                HistoryCursorAnchorKey {
                    repo_id: handle.repo_id().to_string(),
                    session_generation: session_gen,
                    ref_name: request.ref_name.clone(),
                    cursor: next_cur.clone(),
                },
                pinned_tip_oid,
                anchor_head_kind,
                anchor_head_branch,
            );
        }

        return Ok(CommitHistoryPage {
            repo_id: handle.repo_id().to_string(),
            ref_name: request.ref_name,
            request_id: request.request_id,
            state_version: snapshot.state_version,
            entries,
            next_cursor,
            has_more,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "Repository state remained unstable while listing history for '{}'",
            handle.repo_id()
        ),
    ))
}
