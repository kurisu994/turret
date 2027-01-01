//! 引用树列表与稳定读取。

use super::tags::resolve_frozen_tag_final_target;
use super::{
    compute_rev_list_ahead_behind, is_valid_oid_bytes, make_stale_state_error,
    parse_porcelain_v1_z_entries, parse_upstream_track_c_locale, probe_head_state_readonly,
    read_configured_remotes_readonly, read_effective_remote_fetch_refspecs_readonly,
    read_fetch_head_timestamp_ms, resolve_remote_tracking_metadata_for_ref,
    run_readonly_git_c_locale, run_readonly_git_with_filter_recovery, trim_ascii_bytes,
    validate_handle_repo_id, verify_active_repo_session, verify_live_handle_paths_and_binding,
    RawDiffBasis, UpstreamTrackParse, MAX_SCAN_CONSISTENCY_RETRIES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::ipc::ListRefsRequest;
use crate::ipc::RefAheadBehind;
use crate::ipc::RefEntry;
use crate::ipc::RefKind;
use crate::ipc::RefTreeSnapshot;
use crate::repo_manager::{RepoHandle, RepoSessionToken};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

/// 单条 `git for-each-ref` 原始解析记录（含对象类型与一层剥离类型以支持多层嵌套标签统一解引用，W4A-R1-P1-14）
pub(super) struct RawForEachRefRecord {
    full_name: String,
    object_oid: String,
    peeled_oid: String,
    symref: String,
    upstream: String,
    upstream_track: String,
    object_type: String,
    peeled_type: String,
}

/// 解析 `git for-each-ref` 的 `%00` 分隔字段记录列表
pub(super) fn parse_for_each_ref_records(
    stdout: &[u8],
) -> Result<Vec<RawForEachRefRecord>, AppError> {
    let mut records = Vec::new();
    for raw_line in stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == 0);
        let (
            Some(f_refname),
            Some(f_oid),
            Some(f_peeled),
            Some(f_symref),
            Some(_f_head),
            Some(f_upstream),
            Some(f_track),
            Some(f_obj_type),
            Some(f_peeled_type),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return Err(AppError::git_error(
                "Malformed git for-each-ref record",
                None,
                None,
                None,
                None,
                None,
            ));
        };

        let full_name = String::from_utf8_lossy(f_refname).into_owned();
        let object_oid = String::from_utf8_lossy(trim_ascii_bytes(f_oid)).to_ascii_lowercase();
        let peeled_oid = String::from_utf8_lossy(trim_ascii_bytes(f_peeled)).to_ascii_lowercase();
        let symref = String::from_utf8_lossy(f_symref).into_owned();
        let upstream = String::from_utf8_lossy(f_upstream).into_owned();
        let upstream_track = String::from_utf8_lossy(f_track).into_owned();
        let object_type =
            String::from_utf8_lossy(trim_ascii_bytes(f_obj_type)).to_ascii_lowercase();
        let peeled_type =
            String::from_utf8_lossy(trim_ascii_bytes(f_peeled_type)).to_ascii_lowercase();

        records.push(RawForEachRefRecord {
            full_name,
            object_oid,
            peeled_oid,
            symref,
            upstream,
            upstream_track,
            object_type,
            peeled_type,
        });
    }
    Ok(records)
}

/// 列出指定仓库的完整引用树快照（本地分支及相对上游 ahead/behind/diverged、远端分支、标签、HEAD、`FETCH_HEAD` 时间与工作区脏态）
pub async fn list_refs(
    handle: &RepoHandle,
    request: ListRefsRequest,
) -> Result<RefTreeSnapshot, AppError> {
    list_refs_with_env(handle, request, EnvFixState::shared()).await
}

/// 测试钩子类型：允许在 11A.2 读操作读取完成与后置一致性复核之间按重试轮次注入确定性外部漂移
pub(super) type MidReadAttemptHook = Arc<dyn Fn(usize) + Send + Sync>;

/// 使用指定 `EnvFixState` 纯只读列出指定仓库的完整引用树快照（P1-12：读取前后复核版本与实时 HEAD/脏态一致，杜绝旧版本配新 HEAD）
pub async fn list_refs_with_env(
    handle: &RepoHandle,
    request: ListRefsRequest,
    env_state: &EnvFixState,
) -> Result<RefTreeSnapshot, AppError> {
    let session_token = handle.session_token();
    list_refs_for_session_with_env_internal(handle, &session_token, request, env_state, None).await
}

/// 在调用方传入的不可变 `RepoSessionToken` 约束下纯只读列出完整引用树快照（W3A-R2-P1-08）：
/// 全程不重新从 `handle` 获取会话令牌，并在最后一次异步复核完成后零 await 核验同一代次。
pub async fn list_refs_for_session_with_env(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ListRefsRequest,
    env_state: &EnvFixState,
) -> Result<RefTreeSnapshot, AppError> {
    list_refs_for_session_with_env_internal(handle, session_token, request, env_state, None).await
}

#[cfg(test)]
pub(super) async fn list_refs_with_env_internal(
    handle: &RepoHandle,
    request: ListRefsRequest,
    env_state: &EnvFixState,
    mid_read_hook: Option<MidReadAttemptHook>,
) -> Result<RefTreeSnapshot, AppError> {
    let session_token = handle.session_token();
    list_refs_for_session_with_env_internal(
        handle,
        &session_token,
        request,
        env_state,
        mid_read_hook,
    )
    .await
}

pub(crate) async fn list_refs_for_session_with_env_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ListRefsRequest,
    env_state: &EnvFixState,
    mid_read_hook: Option<MidReadAttemptHook>,
) -> Result<RefTreeSnapshot, AppError> {
    validate_handle_repo_id(handle, &request.repo_id)?;
    verify_active_repo_session(handle, session_token, "list_refs")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, session_token, "list_refs")?;

        // 0. 读取前同步权威快照，避免将旧 state_version 与外部已推进的新 HEAD/脏态混装
        let snapshot = handle.refresh_snapshot(None).await?;
        let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
        verify_active_repo_session(handle, session_token, "list_refs")?;

        // 1. 探测实时 HEAD 与句柄版本号并核对与当前权威快照一致（兼容 Normal / Unborn / Detached）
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
                    "Repository HEAD or version drifted before listing refs for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let (head_kind, head_branch, head_oid) = before_head.clone();
        let head_ref = head_branch.as_deref().map(|b| format!("refs/heads/{b}"));

        // 2. 纯只读检测实时工作区/暂存区脏态（含 Filter 故障精准降级兜底，严禁修改 Index）
        let status_args = [
            OsString::from("status"),
            OsString::from("--porcelain=v1"),
            OsString::from("-z"),
            OsString::from("-uall"),
        ];
        let status_recovered = run_readonly_git_with_filter_recovery(
            &runner,
            &live_paths,
            &binding,
            &status_args,
            &[],
            None,
            RawDiffBasis::Unstaged,
            None,
            READONLY_GIT_TIMEOUT,
            "git status",
        )
        .await?;
        let dirty = !parse_porcelain_v1_z_entries(&status_recovered.output.stdout)?
            .files
            .is_empty();
        if dirty != !snapshot.files.is_empty() {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Worktree dirty state drifted while listing refs for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        // 3. 读取 `FETCH_HEAD` 修改时间作为 `last_fetch_timestamp_ms`
        let git_dir_for_fetch = binding.git_dir.clone();
        let common_dir_for_fetch = binding.common_dir.clone();
        let last_fetch_timestamp_ms = tokio::task::spawn_blocking(move || {
            read_fetch_head_timestamp_ms(&git_dir_for_fetch, &common_dir_for_fetch)
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining FETCH_HEAD mtime read: {err}"))
        })?;

        // 4. 读取已配置远端名、有效 fetch refspec 并执行 `git for-each-ref`（C locale）枚举全部本地分支、远端分支与标签
        let configured_remotes = read_configured_remotes_readonly(&runner, &binding).await?;
        let fetch_refspecs_by_remote =
            read_effective_remote_fetch_refspecs_readonly(&runner, &binding).await?;
        let ref_args = [
            OsString::from("for-each-ref"),
            OsString::from("--sort=refname"),
            OsString::from(
                "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(symref)%00%(HEAD)%00%(upstream)%00%(upstream:track)%00%(objecttype)%00%(*objecttype)",
            ),
            OsString::from("refs/heads"),
            OsString::from("refs/remotes"),
            OsString::from("refs/tags"),
        ];
        let ref_output = run_readonly_git_c_locale(
            &runner,
            &binding,
            &[],
            &ref_args,
            None,
            READONLY_GIT_TIMEOUT,
        )
        .await?;
        if ref_output.cancelled {
            return Err(AppError::cancelled(
                None,
                "Ref listing cancelled",
                None,
                None,
            ));
        }
        if !ref_output.success {
            return Err(ref_output.to_git_error(
                &format!(
                    "git for-each-ref failed in {}",
                    binding.worktree_root.display()
                ),
                None,
            ));
        }

        let raw_records = parse_for_each_ref_records(&ref_output.stdout)?;
        let existing_refs: BTreeSet<String> = raw_records
            .iter()
            .filter(|rec| rec.symref.is_empty())
            .map(|rec| rec.full_name.clone())
            .collect();

        let mut local_branches = Vec::new();
        let mut remote_branches = Vec::new();
        let mut tags = Vec::new();
        let mut head_branch_ref_matched = head_kind != HeadKind::Normal;

        for rec in raw_records {
            if let Some(short) = rec.full_name.strip_prefix("refs/heads/") {
                let target_oid = rec.object_oid.clone();
                // C-R2-P0-01：过滤 `refs/heads/*` 下的本地符号引用别名，禁止其冒充普通本地分支进入普通删除与切换操作
                if !rec.symref.is_empty() {
                    continue;
                }
                let short_name = short.to_string();
                let is_head = head_kind == HeadKind::Normal
                    && head_ref.as_deref() == Some(rec.full_name.as_str());
                if is_head {
                    head_branch_ref_matched = head_oid.as_deref() == Some(target_oid.as_str());
                }
                let upstream_full_name = (!rec.upstream.is_empty()).then(|| rec.upstream.clone());
                let ahead_behind = match upstream_full_name.as_deref() {
                    Some(upstream) => match parse_upstream_track_c_locale(&rec.upstream_track) {
                        UpstreamTrackParse::Gone => None,
                        UpstreamTrackParse::Counts { ahead, behind } => Some(RefAheadBehind {
                            ahead,
                            behind,
                            diverged: ahead > 0 && behind > 0,
                        }),
                        UpstreamTrackParse::Empty => {
                            if existing_refs.contains(upstream) {
                                Some(RefAheadBehind {
                                    ahead: 0,
                                    behind: 0,
                                    diverged: false,
                                })
                            } else {
                                compute_rev_list_ahead_behind(
                                    &runner,
                                    &binding,
                                    &target_oid,
                                    upstream,
                                )
                                .await?
                            }
                        }
                        UpstreamTrackParse::Unrecognized => {
                            compute_rev_list_ahead_behind(&runner, &binding, &target_oid, upstream)
                                .await?
                        }
                    },
                    None => None,
                };

                local_branches.push(RefEntry {
                    full_name: rec.full_name,
                    short_name,
                    kind: RefKind::LocalBranch,
                    target_oid,
                    is_head,
                    upstream_full_name,
                    ahead_behind,
                    remote_name: None,
                    trackable_branch_name: None,
                });
            } else if let Some(short) = rec.full_name.strip_prefix("refs/remotes/") {
                // 跳过远端符号引用（例如 `refs/remotes/origin/HEAD`）
                if !rec.symref.is_empty() {
                    continue;
                }
                let target_oid = rec.object_oid.clone();
                let short_name = short.to_string();
                let (remote_name, trackable_branch_name) = resolve_remote_tracking_metadata_for_ref(
                    &rec.full_name,
                    &short_name,
                    &configured_remotes,
                    &fetch_refspecs_by_remote,
                );
                remote_branches.push(RefEntry {
                    full_name: rec.full_name,
                    short_name,
                    kind: RefKind::RemoteBranch,
                    target_oid,
                    is_head: false,
                    upstream_full_name: None,
                    ahead_behind: None,
                    remote_name,
                    trackable_branch_name,
                });
            } else if let Some(short) = rec.full_name.strip_prefix("refs/tags/") {
                // W4A-R1-P1-14：与 `repo_list_tags` 严格共用冻结附注标签的完整解引用逻辑，
                // 彻底消除多层嵌套附注标签（A -> B -> C）在两个读取接口间的差异，且深度解析失败绝不回退中间标签对象
                let target_oid = if rec.object_type == "tag" {
                    let (final_oid, _final_type) = resolve_frozen_tag_final_target(
                        &runner,
                        &binding,
                        short,
                        &rec.object_oid,
                        &rec.peeled_oid,
                        &rec.peeled_type,
                    )
                    .await?;
                    final_oid
                } else {
                    if !is_valid_oid_bytes(rec.object_oid.as_bytes()) {
                        continue;
                    }
                    rec.object_oid.clone()
                };
                let short_name = short.to_string();
                tags.push(RefEntry {
                    full_name: rec.full_name,
                    short_name,
                    kind: RefKind::Tag,
                    target_oid,
                    is_head: false,
                    upstream_full_name: None,
                    ahead_behind: None,
                    remote_name: None,
                    trackable_branch_name: None,
                });
            }
        }

        if let Some(hook) = mid_read_hook.as_ref() {
            let hook_clone = Arc::clone(hook);
            tokio::task::spawn_blocking(move || hook_clone(attempt))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining list_refs mid-read test hook: {err}"
                    ))
                })?;
        }

        // 5. 返回前复核实时路径身份、HEAD 指向、分支目标 OID、版本号，并在最后一次 await 之后零 await 复核不可变原会话令牌代次（W3A-R2-P1-08）
        verify_active_repo_session(handle, session_token, "list_refs")?;
        let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let after_head =
            probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
        let after_versions = handle.current_versions();
        verify_active_repo_session(handle, session_token, "list_refs")?;

        if !head_branch_ref_matched
            || after_binding != binding
            || after_head != before_head
            || after_versions != (snapshot.state_version, snapshot.index_version)
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD or refs changed concurrently while listing refs for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        return Ok(RefTreeSnapshot {
            repo_id: handle.repo_id().to_string(),
            state_version: snapshot.state_version,
            head_ref,
            head_oid,
            dirty,
            last_fetch_timestamp_ms,
            local_branches,
            remote_branches,
            tags,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "Repository state remained unstable while listing refs for '{}'",
            handle.repo_id()
        ),
    ))
}
