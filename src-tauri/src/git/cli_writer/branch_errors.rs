//! 分支写命令错误分类与响应装配辅助。

use super::branch_ref_check::is_dirty_worktree_overwrite_diagnostic;
use super::commit_oid::{assemble_sanitized_hook_failure_detail, sanitize_hook_diagnostic};
use super::write_errors::{
    detect_external_lock_considering_conflicts, is_conflict_diagnostic,
};
use crate::env_fix::CommandOutput;
use crate::git::reader;
use crate::git::state::RepoStateProbe;
use crate::ipc::{
    sanitize_json_value, AppError, BranchOperationResponse, ListRefsRequest, RepoOperationKind,
    RepoSnapshot,
};
use crate::repo_manager::RepoHandle;
use std::path::Path;

/// 将增量键值安全合并到 `AppError.details`（保留既有字段并统一脱敏）
fn merge_error_details(
    existing: Option<serde_json::Value>,
    extra: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    let mut map = match existing {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(other) => {
            let mut wrapper = serde_json::Map::new();
            wrapper.insert("previousDetails".to_string(), other);
            wrapper
        }
        None => serde_json::Map::new(),
    };
    for (k, v) in extra {
        map.insert(k, v);
    }
    sanitize_json_value(serde_json::Value::Object(map))
}

/// 统一分类分支写操作（create/rename/delete/checkout/merge/rebase）的失败结果（支持显式传入 `common_dir` 以兼容 linked worktree 配置锁）
pub(super) fn classify_branch_write_error_with_common_dir(
    output: &CommandOutput,
    git_dir: &Path,
    common_dir: Option<&Path>,
    operation_id: &str,
    context: &str,
    post_conflict_probe: Option<&RepoStateProbe>,
) -> AppError {
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{context}: operation cancelled"),
            None,
            None,
        );
    }
    if output.timed_out {
        return output.to_git_error(context, Some(operation_id.to_string()));
    }

    let raw_stderr = output.stderr_lossy();
    let raw_stdout = output.stdout_lossy();

    let has_unmerged_conflicts = post_conflict_probe.is_some_and(|p| p.conflict_count > 0);
    if let Some(lock_path) = detect_external_lock_considering_conflicts(
        &raw_stderr,
        git_dir,
        common_dir,
        has_unmerged_conflicts,
    ) {
        let detail = sanitize_hook_diagnostic(raw_stderr.trim());
        let msg = if detail.is_empty() {
            format!("{context}: blocked by external Git lock")
        } else {
            format!("{context}: {detail}")
        };
        let mut err = AppError::external_lock(msg, lock_path);
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    let clean_detail = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);

    if let Some(post_probe) = post_conflict_probe.filter(|p| {
        p.conflict_count > 0
            || matches!(
                p.operation_kind,
                RepoOperationKind::Merging | RepoOperationKind::Rebasing
            )
    }) {
        let reason = match post_probe.operation_kind {
            RepoOperationKind::Rebasing => "rebase_conflict",
            RepoOperationKind::Merging => "merge_conflict",
            _ => "conflict",
        };
        let msg = match &clean_detail {
            Some(detail) => format!("{context} 进入冲突状态：{detail}"),
            None => format!("{context} 进入冲突状态，请解决冲突或中止操作"),
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None)
            .with_sanitized_details(serde_json::json!({
                "reason": reason,
                "operationKind": post_probe.operation_kind,
                "conflictCount": post_probe.conflict_count,
                "conflictedPaths": post_probe.conflicted_paths,
                "diagnostic": clean_detail,
            }));
    }

    let lower_stderr = raw_stderr.to_ascii_lowercase();
    let lower_stdout = raw_stdout.to_ascii_lowercase();

    if is_conflict_diagnostic(&lower_stderr) || is_conflict_diagnostic(&lower_stdout) {
        let msg = match &clean_detail {
            Some(detail) => format!("{context} 发生冲突：{detail}"),
            None => format!("{context} 发生冲突"),
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None)
            .with_sanitized_details(serde_json::json!({
                "reason": "conflict",
                "diagnostic": clean_detail,
            }));
    }

    if is_dirty_worktree_overwrite_diagnostic(&lower_stderr)
        || is_dirty_worktree_overwrite_diagnostic(&lower_stdout)
    {
        let msg = match &clean_detail {
            Some(detail) => {
                format!("{context} 因工作区或暂存区存在会被覆盖的本地改动而拒绝执行：{detail}")
            }
            None => {
                format!("{context} 因工作区或暂存区存在会被覆盖的本地改动而拒绝执行，原改动已保留")
            }
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None)
            .with_sanitized_details(serde_json::json!({
                "reason": "local_changes_would_be_overwritten",
                "diagnostic": clean_detail,
            }));
    }

    output.to_git_error(context, Some(operation_id.to_string()))
}

/// 统一分类分支写操作失败结果（未显式传 `common_dir` 时自动按 `git_dir/commondir` 解析）
pub(super) fn classify_branch_write_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    context: &str,
    post_conflict_probe: Option<&RepoStateProbe>,
) -> AppError {
    classify_branch_write_error_with_common_dir(
        output,
        git_dir,
        None,
        operation_id,
        context,
        post_conflict_probe,
    )
}

/// 在单仓写锁仍持有的区间内，将写后发布的 `RepoSnapshot` 与只读 `reader::list_refs_with_env` 组装为同版本 `BranchOperationResponse`；
/// 若写后重扫或 refs 刷新失败，严格保留 `writeSucceeded: true` 与 `needsRecovery: true` 并置位恢复阻塞，防止重复提交
pub(super) async fn assemble_branch_response_in_write_lock(
    handle: &RepoHandle,
    operation_id: String,
    initial_snapshot: RepoSnapshot,
    snapshot_rescan_error: Option<AppError>,
) -> Result<(BranchOperationResponse, RepoSnapshot), AppError> {
    if let Some(mut rescan_err) = snapshot_rescan_error {
        if rescan_err.operation_id.is_none() {
            rescan_err.operation_id = Some(operation_id);
        }
        let mut extra = serde_json::Map::new();
        extra.insert("writeSucceeded".to_string(), serde_json::Value::Bool(true));
        extra.insert("needsRecovery".to_string(), serde_json::Value::Bool(true));
        extra.insert("refreshFailed".to_string(), serde_json::Value::Bool(true));
        extra.insert(
            "reason".to_string(),
            serde_json::Value::String("post_write_rescan_failed".to_string()),
        );
        extra.insert(
            "snapshotStateVersion".to_string(),
            serde_json::json!(initial_snapshot.state_version),
        );
        rescan_err.details = Some(merge_error_details(rescan_err.details.take(), extra));
        return Err(rescan_err.with_latest_versions(
            Some(initial_snapshot.state_version),
            Some(initial_snapshot.index_version),
        ));
    }

    let mut aligned_snapshot = initial_snapshot;
    let mut last_err: Option<AppError> = None;

    for _attempt in 0..2 {
        match reader::list_refs_with_env(
            handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            handle.env_state(),
        )
        .await
        {
            Ok(refs) => {
                if refs.state_version == aligned_snapshot.state_version {
                    let resp = BranchOperationResponse {
                        operation_id,
                        snapshot: aligned_snapshot.clone(),
                        refs,
                    };
                    return Ok((resp, aligned_snapshot));
                }
                let latest = handle.latest_snapshot();
                if latest.state_version == refs.state_version {
                    let resp = BranchOperationResponse {
                        operation_id,
                        snapshot: latest.clone(),
                        refs,
                    };
                    return Ok((resp, latest));
                }
                aligned_snapshot = latest;
                last_err = Some(AppError::stale_state(
                    format!(
                        "分支写入已生效，但写后引用树版本（{}）与仓库快照版本（{}）未能在写锁内对齐",
                        refs.state_version, aligned_snapshot.state_version
                    ),
                    Some(operation_id.clone()),
                    Some(aligned_snapshot.state_version),
                    Some(aligned_snapshot.index_version),
                ));
            }
            Err(mut err) => {
                if err.operation_id.is_none() {
                    err.operation_id = Some(operation_id.clone());
                }
                last_err = Some(err.with_latest_versions(
                    Some(aligned_snapshot.state_version),
                    Some(aligned_snapshot.index_version),
                ));
                break;
            }
        }
    }

    let mut refresh_err = last_err.unwrap_or_else(|| {
        AppError::internal_error("分支写入已生效，但写锁内组装 BranchOperationResponse 失败")
    });
    if refresh_err.operation_id.is_none() {
        refresh_err.operation_id = Some(operation_id.clone());
    }
    let (fb_state, fb_index) = handle.mark_post_write_refresh_failure(&operation_id, &refresh_err);
    let mut extra = serde_json::Map::new();
    extra.insert("writeSucceeded".to_string(), serde_json::Value::Bool(true));
    extra.insert("needsRecovery".to_string(), serde_json::Value::Bool(true));
    extra.insert("refreshFailed".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "reason".to_string(),
        serde_json::Value::String("post_write_refs_failed".to_string()),
    );
    extra.insert(
        "snapshotStateVersion".to_string(),
        serde_json::json!(aligned_snapshot.state_version),
    );
    refresh_err.details = Some(merge_error_details(refresh_err.details.take(), extra));
    Err(refresh_err.with_latest_versions(Some(fb_state), Some(fb_index)))
}
