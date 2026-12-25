//! Amend 基线元数据读取与一致性复核。

use super::{
    compute_index_fingerprint, is_commit_ancestor_readonly, make_stale_state_error,
    probe_can_amend_message_only_live, probe_head_state_readonly, probe_remote_upstream_for_branch,
    read_commit_detail_meta_readonly, validate_handle_repo_id, verify_active_repo_session,
    verify_live_handle_paths_and_binding, MidReadAttemptHook, RemoteUpstreamProbe,
    MAX_SCAN_CONSISTENCY_RETRIES,
};
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::AmendBaselineRequest;
use crate::ipc::AmendBaselineResponse;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::repo_manager::RepoHandle;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

/// 读取 Amend 提交基线元数据（HEAD OID、父节点、提交说明、根/合并标记、上游已推送判定与是否允许仅改说明；Unborn HEAD 返回明确错误）
pub async fn get_amend_baseline(
    handle: &RepoHandle,
    request: AmendBaselineRequest,
) -> Result<AmendBaselineResponse, AppError> {
    get_amend_baseline_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读获取 Amend 提交基线元数据（P1-12 + P1-16 + P1-17 + P2-05）
pub async fn get_amend_baseline_with_env(
    handle: &RepoHandle,
    request: AmendBaselineRequest,
    env_state: &EnvFixState,
) -> Result<AmendBaselineResponse, AppError> {
    get_amend_baseline_with_env_internal(handle, request, env_state, None).await
}

pub(super) async fn get_amend_baseline_with_env_internal(
    handle: &RepoHandle,
    request: AmendBaselineRequest,
    env_state: &EnvFixState,
    mid_read_hook: Option<MidReadAttemptHook>,
) -> Result<AmendBaselineResponse, AppError> {
    validate_handle_repo_id(handle, &request.repo_id)?;
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "get_amend_baseline")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, &session_token, "get_amend_baseline")?;

        // 0. 同步句柄权威快照，保证返回的 (state_version, index_version) 与实时 HEAD/Index 一致
        let (snapshot, fixed, rebase_apply_non_rebasing) = match handle.refresh_snapshot(None).await
        {
            Ok(snap) => (snap, handle.latest_fixed_index_snapshot(), false),
            Err(err) => {
                // `git am` 或不完整 `rebase-apply/` 时 `probe_operation_state_readonly` 会拒扫，
                // 在 Amend 基线查询中安全降级为基于现有快照返回 `can_amend_message_only = false`
                let git_dir_probe = handle.git_dir().to_path_buf();
                let is_non_rebasing_apply = tokio::task::spawn_blocking(move || {
                    let dir = git_dir_probe.join("rebase-apply");
                    dir.is_dir() && !dir.join("rebasing").is_file()
                })
                .await
                .unwrap_or(false);
                if is_non_rebasing_apply {
                    (
                        handle.latest_snapshot(),
                        handle.latest_fixed_index_snapshot(),
                        true,
                    )
                } else {
                    return Err(err);
                }
            }
        };

        let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
        let git_dir_before = binding.git_dir.clone();
        let before_index_fp =
            tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_before))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining amend baseline pre-read index fingerprint: {err}"
                    ))
                })??;
        let before_head = probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
        let before_versions = handle.current_versions();

        if before_versions != (snapshot.state_version, snapshot.index_version)
            || before_head.0 != snapshot.head_kind
            || before_head.1 != snapshot.head_branch
            || before_head.2 != snapshot.head_oid
            || (!rebase_apply_non_rebasing
                && !before_index_fp.content_equals(&fixed.index_fingerprint))
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD, index, or version drifted before reading amend baseline for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let (head_kind, head_branch, head_oid_opt) = before_head.clone();
        if head_kind == HeadKind::Unborn || head_oid_opt.is_none() {
            return Err(AppError::invalid_input(
                "Cannot get amend baseline on an unborn HEAD with no commits",
            ));
        }
        let head_oid = head_oid_opt.expect("checked non-none above");

        let empty_symrefs = BTreeSet::new();
        let meta =
            read_commit_detail_meta_readonly(&runner, &binding, &head_oid, &empty_symrefs).await?;

        // P1-17：复用与 `cli_writer.rs` 一致的 Amend 允许判定（覆盖 CHERRY_PICK_HEAD / REVERT_HEAD / MERGE_HEAD / BISECT_LOG / rebase-* 等）
        let can_amend =
            probe_can_amend_message_only_live(&runner, &binding, head_kind, Some(&head_oid))
                .await?;

        // P2-05：按已绑定的当前分支名探测真实远端上游（排除 remote=. 本地跟踪关系），并检测期间是否漂移
        let before_upstream = if head_kind == HeadKind::Normal {
            match head_branch.as_deref() {
                Some(branch_name) => {
                    probe_remote_upstream_for_branch(&runner, &binding, branch_name, &meta.oid)
                        .await?
                }
                None => RemoteUpstreamProbe::NoRemoteUpstream,
            }
        } else {
            RemoteUpstreamProbe::NoRemoteUpstream
        };

        let (upstream_ref, is_pushed_to_upstream) = match &before_upstream {
            RemoteUpstreamProbe::BranchDrifted => {
                if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    continue;
                }
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Branch ref drifted while reading amend baseline for '{}'",
                        handle.repo_id()
                    ),
                ));
            }
            RemoteUpstreamProbe::NoRemoteUpstream => (None, false),
            RemoteUpstreamProbe::RemoteUpstream {
                upstream_ref,
                upstream_oid,
            } => {
                let is_pushed = is_commit_ancestor_readonly(
                    &runner,
                    &binding,
                    &meta.oid,
                    upstream_oid,
                    "Amend baseline ancestor check cancelled",
                )
                .await?;
                (Some(upstream_ref.clone()), is_pushed)
            }
        };

        if let Some(hook) = mid_read_hook.as_ref() {
            let hook_clone = Arc::clone(hook);
            tokio::task::spawn_blocking(move || hook_clone(attempt))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining amend baseline mid-read test hook: {err}"
                    ))
                })?;
        }

        // P1-12：返回前复核会话、路径身份、HEAD、Index 指纹、Amend 允许态、上游状态与句柄版本均未漂移，
        // 严禁返回旧 HEAD 配新上游或旧版本配新 HEAD
        verify_active_repo_session(handle, &session_token, "get_amend_baseline")?;
        let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let git_dir_after = after_binding.git_dir.clone();
        let after_index_fp =
            tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_after))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining amend baseline post-read index fingerprint: {err}"
                    ))
                })??;
        let after_head =
            probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
        let after_versions = handle.current_versions();
        let after_can_amend = probe_can_amend_message_only_live(
            &runner,
            &after_binding,
            after_head.0,
            after_head.2.as_deref(),
        )
        .await?;
        let after_upstream = if after_head.0 == HeadKind::Normal {
            match (after_head.1.as_deref(), after_head.2.as_deref()) {
                (Some(branch_name), Some(oid_str)) => {
                    probe_remote_upstream_for_branch(&runner, &after_binding, branch_name, oid_str)
                        .await?
                }
                _ => RemoteUpstreamProbe::NoRemoteUpstream,
            }
        } else {
            RemoteUpstreamProbe::NoRemoteUpstream
        };

        if after_binding != binding
            || after_head != before_head
            || !after_index_fp.content_equals(&before_index_fp)
            || after_versions != (snapshot.state_version, snapshot.index_version)
            || after_can_amend != can_amend
            || after_upstream != before_upstream
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD, upstream, or state drifted concurrently while reading amend baseline for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let is_root_commit = meta.parent_oids.is_empty();
        let is_merge_commit = meta.parent_oids.len() >= 2;

        return Ok(AmendBaselineResponse {
            repo_id: handle.repo_id().to_string(),
            state_version: snapshot.state_version,
            index_version: snapshot.index_version,
            head_oid: meta.oid,
            parent_oids: meta.parent_oids,
            subject: meta.subject,
            body: meta.body,
            is_root_commit,
            is_merge_commit,
            is_pushed_to_upstream,
            upstream_ref,
            can_amend_message_only: can_amend,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "Repository state remained unstable while reading amend baseline for '{}'",
            handle.repo_id()
        ),
    ))
}
