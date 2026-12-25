//! 身份配置键写入原语：共享互斥、spawn 许可、set/unset 与连续性校验。

use super::identity_config_guard::VerifiedLocalConfigTarget;
use super::identity_core::{IdentityGitTarget, IdentityWriteTestHooks};
use super::identity_execute::execute_direct_local_identity_config_key;
use super::identity_guard_support::IdentityFieldWriteFact;
use super::identity_safety::{
    compute_identity_config_version_async, verify_local_config_file_safe_async,
};
use super::write_support::check_cancelled;
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    AppError, AppErrorCode, RepoIdentityField, RepoIdentityFieldWriteResult,
    RepoIdentityGitConfigKey, RepoIdentityPatchOp, RepoIdentitySnapshot,
};
use crate::repo_manager::{RepoSessionToken, WriteContext};
use std::future::Future;
use std::sync::Arc;

/// 判定该错误是否属于可安全继续尝试后续字段的“非安全边界、非漂移、非会话失效”预检拒写（例如外部普通 `config.lock` 或只读属性）
pub(super) fn is_non_aborting_identity_pre_spawn_refusal(err: &AppError) -> bool {
    if err.code == AppErrorCode::ExternalLock {
        return true;
    }
    err.details
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(serde_json::Value::as_str)
        == Some("readonly_local_config")
}

/// 为“已启动但结果不确定”的字段错误附加结构化状态标记（确保 `writeSucceeded=false` 且 `writeOutcomeUncertain=true`）
pub(super) fn mark_error_as_uncertain_identity_write(mut err: AppError) -> AppError {
    let existing = err.details.take();
    let mut map = match existing {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(other) => {
            let mut m = serde_json::Map::new();
            m.insert("originalDetails".to_string(), other);
            m
        }
        None => serde_json::Map::new(),
    };
    map.insert("writeSucceeded".to_string(), serde_json::Value::Bool(false));
    map.insert(
        "anyConfigMutated".to_string(),
        serde_json::Value::Bool(false),
    );
    map.insert(
        "maybeConfigMutated".to_string(),
        serde_json::Value::Bool(true),
    );
    map.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(true),
    );
    map.insert("needsRecovery".to_string(), serde_json::Value::Bool(true));
    err.details = Some(serde_json::Value::Object(map));
    err.sanitize()
}

/// 单字段 `git config --local` 写入执行的完整状态结果（独立记录四态事实、是否中止后续字段与写后目标/版本）
pub(super) struct IdentityFieldExecOutcome {
    pub(super) write_fact: IdentityFieldWriteFact,
    pub(super) abort_remaining_fields: bool,
    pub(super) session_stale_before_spawn: bool,
    pub(super) verified_target: Option<(VerifiedLocalConfigTarget, String)>,
    pub(super) result: Result<(), AppError>,
}

/// 在 `pre_spawn_check` 同步临界区内申请会话启动许可（I-R2-P1-02）：
/// 在完成最后锚定文件核验之后获取 `SessionLaunchPermit`，并跨过 `spawn_supervised_async` 持有直至子进程拉起完成。
pub(super) fn acquire_identity_spawn_permit<'a>(
    session_token: &'a RepoSessionToken,
    ctx: &WriteContext,
) -> Result<crate::repo_manager::SessionLaunchPermit<'a>, AppError> {
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "repo_set_identity cancelled",
    )?;
    session_token.try_acquire_launch_permit().ok_or_else(|| {
        AppError::stale_state(
            format!(
                "仓库 '{}' 的会话已关闭或被重开取代，拒绝继续写入身份配置",
                ctx.repo_id
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "session_closed_at_identity_spawn_boundary",
            "repoId": ctx.repo_id,
            "sessionGeneration": session_token.session_generation(),
        }))
        .sanitize()
    })
}

/// 严格通过独立 argv 调用系统 `git config --local --replace-all -- <key> <value>` 写入白名单单仓配置键
#[allow(clippy::too_many_arguments)]
pub(super) async fn set_local_identity_config_key(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    session_token: &Arc<RepoSessionToken>,
    target: &IdentityGitTarget<'_>,
    key: RepoIdentityGitConfigKey,
    value: &str,
    expected_target: &VerifiedLocalConfigTarget,
    expected_version: &str,
    hooks: &mut IdentityWriteTestHooks,
) -> IdentityFieldExecOutcome {
    execute_direct_local_identity_config_key(
        runner,
        ctx,
        session_token,
        target,
        key,
        Some(value),
        expected_target,
        expected_version,
        hooks,
    )
    .await
}

/// 严格通过独立 argv 调用系统 `git config --local --unset-all -- <key>` 清除白名单单仓配置键
#[allow(clippy::too_many_arguments)]
pub(super) async fn unset_local_identity_config_key(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    session_token: &Arc<RepoSessionToken>,
    target: &IdentityGitTarget<'_>,
    key: RepoIdentityGitConfigKey,
    expected_target: &VerifiedLocalConfigTarget,
    expected_version: &str,
    hooks: &mut IdentityWriteTestHooks,
) -> IdentityFieldExecOutcome {
    execute_direct_local_identity_config_key(
        runner,
        ctx,
        session_token,
        target,
        key,
        None,
        expected_target,
        expected_version,
        hooks,
    )
    .await
}

/// 当写后回读或写后仓库重扫失败时，按字段独立汇总已修改、未修改、未知与后验失败事实（RES-R1-P1-01）：
/// - `writeOutcomeUncertain` 仅由是否存在任意 `StartedOutcomeUncertain` 字段独立决定（绝不因其它字段已修改而归零）；
/// - `anyConfigMutated` 仅由真实发生修改的字段集合决定（严禁通过 `r.succeeded` 反推，确保 `VerifiedNoOp` 不会误报已修改）；
/// - 只要存在不确定字段，`writeSucceeded` 强制为 `false`。
#[allow(clippy::too_many_arguments)]
pub(super) fn attach_identity_write_results_to_error(
    mut err: AppError,
    stage: &str,
    operation_id: &str,
    repo_id: &str,
    results: &[RepoIdentityFieldWriteResult],
    field_facts: &[IdentityFieldWriteFact; 3],
    snapshot: Option<&RepoIdentitySnapshot>,
) -> AppError {
    if err.operation_id.is_none() {
        err.operation_id = Some(operation_id.to_string());
    }
    const FIELD_KEYS: [&str; 3] = ["user.name", "user.email", "commit.gpgSign"];
    let mut mutated_fields: Vec<&str> = Vec::new();
    let mut no_op_fields: Vec<&str> = Vec::new();
    let mut uncertain_fields: Vec<&str> = Vec::new();
    let mut post_verify_failed_fields: Vec<&str> = Vec::new();
    for (idx, fact) in field_facts.iter().copied().enumerate() {
        let key_name = FIELD_KEYS[idx];
        if fact.is_definitely_mutated() {
            mutated_fields.push(key_name);
        }
        if fact == IdentityFieldWriteFact::VerifiedNoOp {
            no_op_fields.push(key_name);
        }
        if fact.is_uncertain() {
            uncertain_fields.push(key_name);
        }
        if fact.is_post_verify_failed() {
            post_verify_failed_fields.push(key_name);
        }
    }

    let any_definitely_mutated = !mutated_fields.is_empty();
    let write_outcome_uncertain = !uncertain_fields.is_empty();
    let any_maybe_mutated = any_definitely_mutated || write_outcome_uncertain;
    let write_succeeded = any_definitely_mutated && !write_outcome_uncertain;

    let succeeded_fields: Vec<&str> = results
        .iter()
        .filter(|r| r.requested_op != RepoIdentityPatchOp::Keep && r.succeeded)
        .map(|r| r.git_config_key.as_str())
        .collect();
    let failed_fields: Vec<&str> = results
        .iter()
        .filter(|r| !r.succeeded)
        .map(|r| r.git_config_key.as_str())
        .collect();
    let original_details = err.details.take();
    let recovery_hint = if write_outcome_uncertain && any_definitely_mutated {
        "部分单仓身份配置已修改，同时存在结果不确定的字段，请先执行仓库恢复重扫并重新加载身份快照核对最终配置值。"
    } else if write_outcome_uncertain {
        "单仓身份配置写入已启动但结果不确定，无法确认是否已修改本地 .git/config，请先执行仓库恢复重扫并重新加载身份快照核对最终配置值。"
    } else if any_definitely_mutated {
        "部分或全部单仓身份配置已写入本地 .git/config，请先执行仓库恢复重扫并重新加载身份快照核对最终配置值后再决定是否重试。"
    } else {
        "本地配置未被修改，请执行仓库恢复重扫并重新加载仓库身份快照以恢复最新状态。"
    };
    let mut details = serde_json::json!({
        "reason": "identity_post_write_failure",
        "writeSucceeded": write_succeeded,
        "stage": stage,
        "repoId": repo_id,
        "operationId": operation_id,
        "anyConfigMutated": any_definitely_mutated,
        "maybeConfigMutated": any_maybe_mutated,
        "writeOutcomeUncertain": write_outcome_uncertain,
        "mutatedFields": mutated_fields,
        "noOpFields": no_op_fields,
        "uncertainFields": uncertain_fields,
        "postVerifyFailedFields": post_verify_failed_fields,
        "allSucceeded": results.iter().all(|r| r.succeeded),
        "succeededFields": succeeded_fields,
        "failedFields": failed_fields,
        "fieldResults": results,
        "snapshot": snapshot,
        "recoveryHint": recovery_hint,
        "originalDetails": original_details,
    });
    if stage == "post_write_repo_rescan"
        || write_outcome_uncertain
        || !post_verify_failed_fields.is_empty()
    {
        if let Some(obj) = details.as_object_mut() {
            obj.insert("needsRecovery".to_string(), serde_json::Value::Bool(true));
        }
    }
    err.with_sanitized_details(details).sanitize()
}

/// 核验单个非 `Keep` 字段在最终回读快照中的本地值是否严格匹配请求语义（Set / Clear / Inherit），
/// 若写后遭外部改写导致实际配置与预期不一致，将对应字段结果标记为失败并附加结构化 `StaleState` 诊断
pub(super) fn verify_field_result_matches_readback(
    result: &mut RepoIdentityFieldWriteResult,
    expected_desc: &str,
    actual_desc: &str,
    matches_expected: bool,
    operation_id: &str,
    ctx: &WriteContext,
) {
    if result.requested_op == RepoIdentityPatchOp::Keep || !result.succeeded || matches_expected {
        return;
    }
    let key_str = result.git_config_key.as_str();
    result.succeeded = false;
    result.error = Some(
        AppError::stale_state(
            format!(
                "配置键 '{key_str}' 写后回读结果与预期不一致（预期 {expected_desc}，实际 {actual_desc}），本地配置可能已被外部并发修改"
            ),
            Some(operation_id.to_string()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "post_write_value_mismatch",
            "gitConfigKey": key_str,
            "requestedOp": result.requested_op,
            "expectedLocalValue": expected_desc,
            "actualLocalValue": actual_desc,
        }))
        .sanitize(),
    );
}

/// 校验不可变仓库会话令牌仍处于活动态（供共享身份写锁等待与每个字段写入前调用，防失效旧会话继续写入）
pub(super) fn ensure_identity_session_still_active(
    session_token: &crate::repo_manager::RepoSessionToken,
    ctx: &WriteContext,
    reason: &str,
) -> Result<(), AppError> {
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "repo_set_identity cancelled",
    )?;
    if session_token.is_closed() {
        return Err(AppError::stale_state(
            format!(
                "仓库 '{}' 的会话已关闭或被重开取代，拒绝继续写入身份配置",
                ctx.repo_id
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": reason,
            "repoId": ctx.repo_id,
            "sessionGeneration": session_token.session_generation(),
        }))
        .sanitize());
    }
    Ok(())
}

/// D-R2-P1-03：在等待跨工作树共享身份写锁期间同步响应不可变 `session_token` 失效与取消令牌（纯 `poll_fn`，零禁用宏）
pub(super) async fn acquire_shared_identity_mutex_for_session<'a>(
    mutex: &'a tokio::sync::Mutex<()>,
    session_token: &crate::repo_manager::RepoSessionToken,
    ctx: &WriteContext,
    waiting_notify: Option<Arc<tokio::sync::Notify>>,
) -> Result<tokio::sync::MutexGuard<'a, ()>, AppError> {
    ensure_identity_session_still_active(
        session_token,
        ctx,
        "session_closed_before_shared_identity_lock",
    )?;
    if let Ok(guard) = mutex.try_lock() {
        if let Err(err) = ensure_identity_session_still_active(
            session_token,
            ctx,
            "session_closed_on_shared_identity_lock",
        ) {
            drop(guard);
            return Err(err);
        }
        return Ok(guard);
    }

    let mut lock_fut = std::pin::pin!(mutex.lock());
    let mut session_closed_fut = std::pin::pin!(session_token.closed());
    let mut cancel_fut = std::pin::pin!(async {
        if let Some(tok) = ctx.cancel.as_ref() {
            tok.cancelled().await;
        } else {
            std::future::pending::<()>().await;
        }
    });
    let mut notified_waiting = false;

    std::future::poll_fn(|cx| {
        if let Err(err) = ensure_identity_session_still_active(
            session_token,
            ctx,
            "session_closed_while_waiting_shared_identity_lock",
        ) {
            return std::task::Poll::Ready(Err(err));
        }
        if let std::task::Poll::Ready(guard) = lock_fut.as_mut().poll(cx) {
            if let Err(err) = ensure_identity_session_still_active(
                session_token,
                ctx,
                "session_closed_on_shared_identity_lock",
            ) {
                drop(guard);
                return std::task::Poll::Ready(Err(err));
            }
            return std::task::Poll::Ready(Ok(guard));
        }
        if session_closed_fut.as_mut().poll(cx).is_ready() {
            if let Err(err) = ensure_identity_session_still_active(
                session_token,
                ctx,
                "session_closed_while_waiting_shared_identity_lock",
            ) {
                return std::task::Poll::Ready(Err(err));
            }
        }
        if ctx.cancel.is_some() && cancel_fut.as_mut().poll(cx).is_ready() {
            if let Err(err) = ensure_identity_session_still_active(
                session_token,
                ctx,
                "cancelled_while_waiting_shared_identity_lock",
            ) {
                return std::task::Poll::Ready(Err(err));
            }
        }
        if !notified_waiting {
            notified_waiting = true;
            if let Some(ref notify) = waiting_notify {
                notify.notify_one();
            }
        }
        std::task::Poll::Pending
    })
    .await
}

/// 在每个非 `Keep` 字段写入前核验会话存活、配置安全与连续版本未漂移，防止同请求跨字段写入期间覆盖外部并发修改
pub(super) async fn verify_mid_write_config_continuity(
    ctx: &WriteContext,
    session_token: &crate::repo_manager::RepoSessionToken,
    key: RepoIdentityGitConfigKey,
    expected_version: &str,
    expected_target: VerifiedLocalConfigTarget,
) -> Result<(), AppError> {
    ensure_identity_session_still_active(
        session_token,
        ctx,
        "session_closed_before_identity_field_write",
    )?;
    let live_target = verify_local_config_file_safe_async(
        &ctx.git_dir,
        &ctx.common_dir,
        Some(&ctx.operation_id),
        Some(key),
        true,
    )
    .await?;
    let live_version = compute_identity_config_version_async(&ctx.git_dir, &ctx.common_dir).await?;
    ensure_identity_session_still_active(
        session_token,
        ctx,
        "session_closed_after_identity_field_continuity_check",
    )?;
    if live_target != expected_target || live_version != expected_version {
        return Err(AppError::stale_state(
            format!(
                "写入配置键 '{}' 前检测到本地配置发生外部变更，已中止后续字段写入以避免覆盖外部修改",
                key.as_str()
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "mid_write_external_config_drift",
            "gitConfigKey": key.as_str(),
            "expectedConfigVersion": expected_version,
            "actualConfigVersion": live_version,
        }))
        .sanitize());
    }
    Ok(())
}

/// 将单字段写入结果封装为脱敏后的 `RepoIdentityFieldWriteResult`
pub(super) fn make_identity_write_result(
    field: RepoIdentityField,
    requested_op: RepoIdentityPatchOp,
    outcome: Result<(), AppError>,
) -> RepoIdentityFieldWriteResult {
    match outcome {
        Ok(()) => RepoIdentityFieldWriteResult {
            field,
            git_config_key: field.git_config_key_enum(),
            requested_op,
            succeeded: true,
            error: None,
        },
        Err(err) => RepoIdentityFieldWriteResult {
            field,
            git_config_key: field.git_config_key_enum(),
            requested_op,
            succeeded: false,
            error: Some(err.sanitize()),
        },
    }
}
