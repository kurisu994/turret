use super::*;

pub(super) fn validate_expected_versions(
    request: &WriteOpRequest,
    cur_state: u64,
    cur_index: u64,
) -> Result<(), AppError> {
    if let Some(expected) = request.expected_state_version {
        if expected != cur_state {
            return Err(AppError::stale_state(
                format!(
                    "Stale state_version for '{}': expected {expected}, current {cur_state}",
                    request.operation_id
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }
    }
    if let Some(expected) = request.expected_index_version {
        if expected != cur_index {
            return Err(AppError::stale_state(
                format!(
                    "Stale index_version for '{}': expected {expected}, current {cur_index}",
                    request.operation_id
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }
    }
    Ok(())
}

pub(super) fn build_recovery_required_error(
    recovery: &RecoveryState,
    operation_id: &str,
    cur_state: u64,
    cur_index: u64,
) -> AppError {
    let mut err = AppError::stale_state(
        format!(
            "Repository cache requires recovery before executing write '{operation_id}'; call recover_snapshot first"
        ),
        Some(operation_id.to_string()),
        Some(cur_state),
        Some(cur_index),
    );
    err.details = Some(serde_json::json!({
        "needsRecovery": true,
        "lastFailedOperationId": recovery.last_failed_op_id,
        "primaryError": recovery.primary_error,
        "rescanError": recovery.rescan_error,
    }));
    err
}

pub(super) fn build_rescan_failure_error(
    operation_id: String,
    write_err: Option<AppError>,
    rescan_err: AppError,
    fb_state: u64,
    fb_index: u64,
) -> AppError {
    match write_err {
        None => {
            let rescan_code = format!("{:?}", rescan_err.code);
            let rescan_msg = rescan_err.message.clone();
            let details = serde_json::json!({
                "needsRecovery": true,
                "writeSucceeded": true,
                "operationId": operation_id,
                "rescanError": rescan_msg,
                "rescanErrorCode": rescan_code,
                "rescanDetails": rescan_err.details,
            });
            AppError {
                code: rescan_err.code,
                message: sanitize_diagnostic(&format!(
                    "Write operation '{operation_id}' succeeded, but post-write rescan failed and recovery is required: {rescan_msg}"
                )),
                retryable: rescan_err.retryable,
                details: Some(details),
                operation_id: Some(operation_id),
                latest_state_version: Some(fb_state),
                latest_index_version: Some(fb_index),
            }
        }
        Some(primary) => {
            let effective_op_id = primary.operation_id.clone().unwrap_or(operation_id);
            let primary_code_str = format!("{:?}", primary.code);
            let rescan_code_str = format!("{:?}", rescan_err.code);
            let code = if rescan_err.code == AppErrorCode::StaleState {
                AppErrorCode::StaleState
            } else {
                primary.code
            };
            let primary_forbids_retry = primary
                .details
                .as_ref()
                .and_then(|d| d.get("autoRetryAllowed"))
                .and_then(serde_json::Value::as_bool)
                == Some(false);
            let retryable = if primary_forbids_retry {
                false
            } else {
                primary.retryable || rescan_err.retryable
            };
            // C-R1-P1-04：若主错误（如 post-checkout Hook 失败）已证实写入成功，双重错误不得将其覆写为 false
            let write_succeeded = primary
                .details
                .as_ref()
                .and_then(|d| d.get("writeSucceeded"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let mut details = serde_json::json!({
                "needsRecovery": true,
                "rescanSucceeded": false,
                "writeSucceeded": write_succeeded,
                "operationId": effective_op_id,
                "primaryError": primary.message,
                "primaryErrorCode": primary_code_str,
                "primaryDetails": primary.details,
                "rescanError": rescan_err.message,
                "rescanErrorCode": rescan_code_str,
                "rescanDetails": rescan_err.details,
            });
            // 保留单仓身份写后回读/重扫失败与已启动子进程异常退出（W3A-R3-P1-08）时的关键风险字段到顶层 details，避免被双重错误遮蔽
            if let (Some(dst), Some(src)) = (
                details.as_object_mut(),
                primary
                    .details
                    .as_ref()
                    .and_then(serde_json::Value::as_object),
            ) {
                if src.get("reason").and_then(serde_json::Value::as_str)
                    == Some("identity_post_write_failure")
                {
                    for key in [
                        "reason",
                        "stage",
                        "repoId",
                        "anyConfigMutated",
                        "maybeConfigMutated",
                        "writeOutcomeUncertain",
                        "allSucceeded",
                        "succeededFields",
                        "failedFields",
                        "fieldResults",
                        "snapshot",
                        "recoveryHint",
                    ] {
                        if let Some(val) = src.get(key) {
                            dst.insert(key.to_string(), val.clone());
                        }
                    }
                } else {
                    for key in [
                        "reason",
                        "completedAction",
                        "writeStarted",
                        "processSpawned",
                        "writeOutcomeUncertain",
                        "writeOutcomeStatus",
                        "autoRetryAllowed",
                        "timedOut",
                        "streamDrainTimedOut",
                        "terminatedBySignal",
                        "processFailureKind",
                        "exitUnconfirmed",
                        "stashPreserved",
                        "preservationUncertain",
                        "postProbeError",
                    ] {
                        if !dst.contains_key(key) {
                            if let Some(val) = src.get(key) {
                                dst.insert(key.to_string(), val.clone());
                            }
                        }
                    }
                }
            }
            AppError {
                code,
                message: sanitize_diagnostic(&format!(
                    "Write operation '{effective_op_id}' failed ({}) and post-write rescan also failed ({}); recovery is required",
                    primary.message, rescan_err.message
                )),
                retryable,
                details: Some(details),
                operation_id: Some(effective_op_id),
                latest_state_version: Some(fb_state),
                latest_index_version: Some(fb_index),
            }
        }
    }
}

pub(super) fn verify_initial_scan_identity(
    expected: &CanonicalRepoPaths,
    expected_repo_id: &str,
    scan: &RepoScanResult,
) -> Result<(), AppError> {
    let actual_repo_id = derive_repo_id(&scan.canonical_git_dir);
    let (fixed_wt, fixed_git, fixed_common, fixed_linked) =
        scan.fixed_index_snapshot.frozen_canonical_identity();
    let matches = scan.canonical_worktree_root == expected.worktree_root
        && scan.canonical_git_dir == expected.git_dir
        && scan.canonical_common_dir == expected.common_dir
        && scan.is_linked_worktree == expected.is_linked_worktree
        && fixed_wt == expected.worktree_root.as_path()
        && fixed_git == expected.git_dir.as_path()
        && fixed_common == expected.common_dir.as_path()
        && fixed_linked == expected.is_linked_worktree
        && actual_repo_id == expected_repo_id
        && scan.snapshot.repo_id == expected_repo_id
        && scan.fixed_index_snapshot.repo_id == expected_repo_id;

    if matches {
        return Ok(());
    }

    Err(AppError::stale_state(
        format!(
            "Repository identity drifted during initial open for '{}': expected git_dir='{}', got '{}'",
            expected_repo_id,
            expected.git_dir.display(),
            scan.canonical_git_dir.display(),
        ),
        None,
        None,
        None,
    ))
}

pub(super) async fn verify_live_canonical_identity_async(
    expected: CanonicalRepoPaths,
    expected_repo_id: String,
    operation_id: Option<String>,
    versions: Option<(u64, u64)>,
) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        verify_live_worktree_identity_sync(&expected, &expected_repo_id, operation_id, versions)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining live repository identity verification task: {err}"
        ))
    })?
}

pub(super) fn verify_live_worktree_identity_sync(
    expected: &CanonicalRepoPaths,
    expected_repo_id: &str,
    operation_id: Option<String>,
    versions: Option<(u64, u64)>,
) -> Result<(), AppError> {
    let latest_state = versions.map(|v| v.0);
    let latest_index = versions.map(|v| v.1);

    // 不对已规范化的工作区根盲目跟随符号链接：若根路径被替换为符号链接/重解析点立即按身份漂移拒绝
    let wt_meta = fs::symlink_metadata(&expected.worktree_root).map_err(|err| {
        AppError::stale_state(
            format!(
                "Repository worktree root became unavailable at '{}': {err}",
                expected.worktree_root.display()
            ),
            operation_id.clone(),
            latest_state,
            latest_index,
        )
    })?;
    if wt_meta.file_type().is_symlink()
        || platform::is_symlink_or_reparse_point(&expected.worktree_root).unwrap_or(false)
        || !wt_meta.is_dir()
    {
        return Err(AppError::stale_state(
            format!(
                "Repository worktree root was replaced by a symlink or non-directory at '{}'",
                expected.worktree_root.display()
            ),
            operation_id,
            latest_state,
            latest_index,
        ));
    }

    let actual = resolve_canonical_repo_paths(&expected.worktree_root).map_err(|err| {
        AppError::stale_state(
            format!(
                "Repository identity drifted or became unavailable at '{}': {}",
                expected.worktree_root.display(),
                err.message
            ),
            operation_id.clone(),
            latest_state,
            latest_index,
        )
    })?;

    let paths_match = actual.worktree_root == expected.worktree_root
        && actual.git_dir == expected.git_dir
        && actual.common_dir == expected.common_dir
        && actual.is_linked_worktree == expected.is_linked_worktree
        && derive_repo_id(&actual.git_dir) == expected_repo_id;
    let physical_match = actual.worktree_identity == expected.worktree_identity
        && actual.git_dir_identity == expected.git_dir_identity
        && actual.common_dir_identity == expected.common_dir_identity;

    if paths_match && physical_match {
        return Ok(());
    }

    Err(AppError::stale_state(
        format!(
            "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={}, physical_match={})",
            expected_repo_id,
            expected.worktree_root.display(),
            expected.git_dir.display(),
            expected.common_dir.display(),
            expected.is_linked_worktree,
            actual.worktree_root.display(),
            actual.git_dir.display(),
            actual.common_dir.display(),
            actual.is_linked_worktree,
            physical_match,
        ),
        operation_id,
        latest_state,
        latest_index,
    ))
}
