//! Remotes 本地配置写操作（12D.1，对应 c08）：
//! - `remote_add`：新增远端（支持可选显式初始 Push URL），严禁重名覆盖；多步失败/取消走独立收尾精准回滚且不误删既有 tracking refs/upstream；
//! - `remote_set_url`：强绑定 `expectedConfigFingerprint`，按来源与稳定 `entryId` 唯一定位仓库本地配置项，双步失败/取消精确回滚，写后核对完整列表；
//! - `remote_rename`：强绑定 `expectedConfigFingerprint`，写前拦截嵌套远端与跨命名空间映射；
//! - `remote_delete`：强绑定 `expectedConfigFingerprint`，写前拦截嵌套远端与跨命名空间映射，按写前后真实引用差值返回清理明细；
//! - 所有本地写子进程均经统一 pre-spawn 守卫（会话启动许可 + 物理身份 + 外部锁 + 取消）执行，写后刷新失败保留已确认写入结论。

use super::remotes_guard::{
    error_has_exit_unconfirmed, has_any_non_local_url_slot, local_url_values_contain_non_utf8,
    read_local_only_config_values_in_write_lock,
    read_local_only_remote_section_entries_in_write_lock, read_remote_tracking_refs_in_write_lock,
    require_lossless_utf8_config_value, resolve_editable_remote_url_target,
    restore_local_config_values_if_matching, run_local_remote_compensation_git,
    run_local_remote_write_git_guarded, run_local_remote_write_git_guarded_detailed,
    url_slot_edit_requires_full_rebuild,
    verify_first_explicit_push_url_not_cleared_by_external_reset,
    verify_local_config_rollback_lossless_before_multi_step_write,
    verify_post_write_effective_url_sequences, verify_remote_config_fingerprint,
    verify_remote_config_local_only_for_rename_or_delete,
    verify_remote_namespace_isolated_for_rename_or_delete,
    verify_remote_url_state_fully_restored_after_rollback,
};
use super::sync_remote::list_configured_remotes_for_sync;
use super::wave3a_support::{
    enrich_post_write_rescan_failure_with_status, ensure_active_wave3a_session,
    ensure_wave3a_session_before_delivery, merge_sanitized_error_details,
    verify_handle_live_identity_async, WriteCompletionStatus,
};
use super::write_support::{
    build_readonly_aux_git_command, check_cancelled, ensure_no_external_index_lock,
    verify_request_repo_id,
};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{
    read_detailed_remotes_snapshot_readonly_for_binding, read_remotes_snapshot_readonly_for_binding,
    sanitize_remote_url_for_display, GitRepoBinding,
};
use crate::ipc::{
    sanitize_diagnostic, validate_remote_add_request, validate_remote_delete_request,
    validate_remote_rename_request, validate_remote_set_url_request, AppError, RemoteAddRequest,
    RemoteDeleteRequest, RemoteEntry, RemoteMutationResponse, RemoteRenameRequest,
    RemoteSetUrlRequest,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::Arc;

/// 测试专用确定性钩子（用于在多步写操作中间窗口、第 2 步落盘后取消/收尾异常、重复值重建 unset 与 add 间隙及补偿启动前触发受控故障，复现 W4A-R1-P1-06 / P1-07 / P1-16 / W4A-R4-P1-02）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct RemoteWriteTestHooks {
    pub after_first_step_before_second: Option<Box<dyn FnOnce() + Send>>,
    pub after_second_step_inject_error: Option<AppError>,
    pub before_compensation_spawn: Option<Box<dyn FnOnce() + Send>>,
    pub before_post_write_metadata_read: Option<Box<dyn FnOnce() + Send>>,
    pub inject_post_write_metadata_read_error: Option<String>,
    pub before_primary_write_spawn: Option<Box<dyn FnOnce() + Send>>,
    /// 重复 URL 整体重建在 `--unset-all` 完成之后、首次 `--add` 启动之前触发（用于确定性复现 W4A-R4-P1-02 嵌套补偿窗口）
    pub after_rebuild_unset_before_add: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(not(test))]
#[derive(Default)]
struct RemoteWriteTestHooks {}

/// 借助原生 `git check-ref-format refs/remotes/<name>/HEAD` 二次核验远端名在 Git 层的合法性
async fn verify_remote_name_with_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let synthetic_ref = format!("refs/remotes/{remote_name}/HEAD");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("check-ref-format"),
        OsString::from(synthetic_ref),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "校验远端名称格式已取消",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::invalid_input(format!(
            "远端名称 '{remote_name}' 不符合 Git 引用命名规范"
        )));
    }
    Ok(())
}

/// 校验预期 URL 是否与当前有效（或原始）URL 列表中的某一条匹配（支持原始值或脱敏展示值比对）
fn expected_url_matches_any(raw_urls: &[String], expected: &str) -> bool {
    raw_urls.iter().any(|raw| {
        if raw == expected {
            return true;
        }
        let (sanitized, _) = sanitize_remote_url_for_display(raw);
        sanitized == expected
    })
}

/// 单字段多值 URL 槽位替换失败时的过程结果（W4A-R4-P1-02 / W4A-R5-P1-04）：
/// 内层只负责恢复本字段自身并返回干净的原始错误、本字段补偿结果与子进程退出未确认标记，绝不越权执行跨字段终验或污染原始错误回执，
/// 最终完整性结论、跨字段停写决策与实际远端状态由最外层统一生成。
struct ReplaceSlotError {
    primary_err: AppError,
    /// `Some(res)` 表示已进入多步 `--unset-all` + `--add` 重建阶段且内层已尝试恢复本字段；`None` 表示尚未触发多步重建或因退出未确认禁止启动补偿
    self_rollback_result: Option<Result<(), AppError>>,
    /// 子进程树退出未确认（`exitUnconfirmed=true`）：一旦命中，最外层必须立即停止对同一 `.git/config` 的一切后续补偿写入（W4A-R5-P1-04）
    exit_unconfirmed: bool,
}

/// 对当前仓库主 `.git/config` 中的单条多值配置项执行精确原位替换（绝不误伤外部 include/global、空值重置槽位、非 UTF-8 原始字节及其他本地项，W4A-R1-P1-04 / P1-06 / W4A-R4-P1-02）
#[allow(clippy::too_many_arguments)]
async fn replace_local_config_url_slot(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    key: &str,
    before_local_values: &[Vec<u8>],
    target_physical_idx: usize,
    expected_old_raw: &[u8],
    new_url: &str,
    extra_envs: &[(OsString, OsString)],
    completed_action: &str,
    #[cfg(test)] after_rebuild_unset_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<(String, Vec<Vec<u8>>), Box<ReplaceSlotError>> {
    let old_raw = before_local_values.get(target_physical_idx).ok_or_else(|| {
        Box::new(ReplaceSlotError {
            primary_err: AppError::stale_state(
                format!("本地配置 '{key}' 物理槽位索引越界，远端配置快照可能已漂移，请刷新后重试"),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ),
            self_rollback_result: None,
            exit_unconfirmed: false,
        })
    })?;
    if old_raw.as_slice() != expected_old_raw {
        return Err(Box::new(ReplaceSlotError {
            primary_err: AppError::stale_state(
                format!("本地配置 '{key}' 槽位 #{target_physical_idx} 的当前原始值与预期目标条目不一致，配置可能已漂移，已拒绝写入"),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ),
            self_rollback_result: None,
            exit_unconfirmed: false,
        }));
    }

    let mut expected_after = before_local_values.to_vec();
    expected_after[target_physical_idx] = new_url.as_bytes().to_vec();

    if before_local_values.len() == 1 {
        let args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--replace-all"),
            OsString::from("--"),
            OsString::from(key),
            OsString::from(new_url),
        ];
        let (diag, _) = run_local_remote_write_git_guarded_detailed(
            handle,
            session_token,
            runner,
            ctx,
            &args,
            extra_envs,
            "git config --local --replace-all",
            completed_action,
            false,
        )
        .await
        .map_err(|failure| {
            Box::new(ReplaceSlotError {
                primary_err: failure.error,
                self_rollback_result: None,
                exit_unconfirmed: failure.exit_unconfirmed,
            })
        })?;
        return Ok((diag, expected_after));
    }

    let duplicate_count = before_local_values
        .iter()
        .filter(|v| v.as_slice() == old_raw.as_slice())
        .count();
    if duplicate_count == 1 {
        let old_str = require_lossless_utf8_config_value(old_raw, key, &ctx.operation_id).map_err(
            |primary_err| {
                Box::new(ReplaceSlotError {
                    primary_err,
                    self_rollback_result: None,
                    exit_unconfirmed: false,
                })
            },
        )?;
        // 原始值在主 `.git/config` 物理槽位中唯一：使用 Git 2.40 原生 `--fixed-value` 纯字面量原位替换，
        // 完整保留其余槽位（含非 UTF-8 原始字节项与空值重置行）
        let args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--fixed-value"),
            OsString::from("--"),
            OsString::from(key),
            OsString::from(new_url),
            OsString::from(old_str),
        ];
        let (diag, _) = run_local_remote_write_git_guarded_detailed(
            handle,
            session_token,
            runner,
            ctx,
            &args,
            extra_envs,
            "git config --local --fixed-value",
            completed_action,
            false,
        )
        .await
        .map_err(|failure| {
            Box::new(ReplaceSlotError {
                primary_err: failure.error,
                self_rollback_result: None,
                exit_unconfirmed: failure.exit_unconfirmed,
            })
        })?;
        return Ok((diag, expected_after));
    }

    // 存在多条完全相同原始值：先确保全部重建值均可无损表示为 UTF-8（绝不经 from_utf8_lossy 静默篡改非 UTF-8 原始字节），再清空本地键并按原序重建
    let expected_after_strs: Vec<&str> = expected_after
        .iter()
        .map(|val| require_lossless_utf8_config_value(val, key, &ctx.operation_id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|primary_err| {
            Box::new(ReplaceSlotError {
                primary_err,
                self_rollback_result: None,
                exit_unconfirmed: false,
            })
        })?;

    let unset_args = [
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--unset-all"),
        OsString::from("--"),
        OsString::from(key),
    ];
    let (mut diag, _) = match run_local_remote_write_git_guarded_detailed(
        handle,
        session_token,
        runner,
        ctx,
        &unset_args,
        extra_envs,
        "git config --local --unset-all",
        completed_action,
        true,
    )
    .await
    {
        Ok(res) => res,
        Err(failure) => {
            // W4A-R5-P1-04：将 `--unset-all` 纳入已启动写入的异常收尾逻辑：
            // 若未启动子进程则零修改直接返回；若已启动且进程树退出未确认则拒绝盲写并将 `exit_unconfirmed = true` 贯穿至最外层立即停止一切后续配置补偿；
            // 若已启动且进程树已确认退出（含排流超时/排流期取消/信号终止），独立读取真实配置对原始态与已清空态安全恢复！
            let (self_rollback_result, exit_unconfirmed) = if !failure.spawned {
                (None, false)
            } else if failure.exit_unconfirmed {
                (None, true)
            } else {
                let empty_slice: &[Vec<u8>] = &[];
                let allowed: [&[Vec<u8>]; 1] = [empty_slice];
                let rb = restore_local_config_values_if_matching(
                    handle,
                    session_token,
                    runner,
                    ctx,
                    key,
                    &allowed,
                    before_local_values,
                    extra_envs,
                )
                .await;
                let comp_exit_unconfirmed = rb.as_ref().is_err_and(error_has_exit_unconfirmed);
                (Some(rb), comp_exit_unconfirmed)
            };
            return Err(Box::new(ReplaceSlotError {
                primary_err: failure.error,
                self_rollback_result,
                exit_unconfirmed,
            }));
        }
    };

    #[cfg(test)]
    if let Some(h) = after_rebuild_unset_hook {
        if let Err(join_err) = tokio::task::spawn_blocking(h).await {
            let err = AppError::internal_error(format!(
                "执行 replace_local_config_url_slot 重建间隙测试钩子失败: {join_err}"
            ));
            let empty_slice: &[Vec<u8>] = &[];
            let allowed: [&[Vec<u8>]; 1] = [empty_slice];
            let self_rb = restore_local_config_values_if_matching(
                handle,
                session_token,
                runner,
                ctx,
                key,
                &allowed,
                before_local_values,
                extra_envs,
            )
            .await;
            let comp_exit_unconfirmed = self_rb.as_ref().is_err_and(error_has_exit_unconfirmed);
            return Err(Box::new(ReplaceSlotError {
                primary_err: err,
                self_rollback_result: Some(self_rb),
                exit_unconfirmed: comp_exit_unconfirmed,
            }));
        }
    }

    let mut written_so_far: Vec<Vec<u8>> = Vec::with_capacity(expected_after.len());
    for (val_bytes, val_str) in expected_after.iter().zip(expected_after_strs) {
        let add_args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--add"),
            OsString::from("--"),
            OsString::from(key),
            OsString::from(val_str),
        ];
        match run_local_remote_write_git_guarded_detailed(
            handle,
            session_token,
            runner,
            ctx,
            &add_args,
            extra_envs,
            "git config --local --add",
            completed_action,
            false,
        )
        .await
        {
            Ok((d, _)) => {
                written_so_far.push(val_bytes.clone());
                if !d.is_empty() {
                    if !diag.is_empty() {
                        diag.push('\n');
                    }
                    diag.push_str(&d);
                }
            }
            Err(failure) => {
                // W4A-R4-P1-02 / W4A-R5-P1-04：若子进程树退出未确认则禁止并发补偿并将 `exit_unconfirmed = true` 贯穿至最外层；
                // 确认退出后内层只负责将当前键从已知前缀恢复至 `before_local_values`，由最外层统一协调其余字段并生成唯一回执！
                let (self_rollback_result, exit_unconfirmed) = if failure.exit_unconfirmed {
                    (None, true)
                } else {
                    let mut written_if_landed = written_so_far.clone();
                    written_if_landed.push(val_bytes.clone());
                    let allowed: [&[Vec<u8>]; 2] = [&written_so_far, &written_if_landed];
                    let self_rb = restore_local_config_values_if_matching(
                        handle,
                        session_token,
                        runner,
                        ctx,
                        key,
                        &allowed,
                        before_local_values,
                        extra_envs,
                    )
                    .await;
                    let comp_exit_unconfirmed =
                        self_rb.as_ref().is_err_and(error_has_exit_unconfirmed);
                    (Some(self_rb), comp_exit_unconfirmed)
                };
                return Err(Box::new(ReplaceSlotError {
                    primary_err: failure.error,
                    self_rollback_result,
                    exit_unconfirmed,
                }));
            }
        }
    }

    Ok((diag, expected_after))
}

/// 当多步本地配置写操作中途失败/取消并执行独立补偿后，由最外层统一生成唯一最终完整性回执（W4A-R1-P1-06 / W4A-R4-P1-02）：
/// - 最终恢复成功（`Ok(())`）时写入 `rollbackSucceeded=true`、`partialWrite=false`，并彻底清除任何已失效的 `rollbackError` 与 `actualRemoteState`；
/// - 仅当最终恢复失败（`Err`）时记录 `rollbackError`、最新实测 `actualRemoteState` 与失败提示文案。
async fn enrich_multi_step_rollback_error(
    mut primary_err: AppError,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    rollback_res: Result<(), AppError>,
    rollback_label: &str,
) -> AppError {
    let mut extra = serde_json::Map::new();
    extra.insert("rollbackAttempted".to_string(), serde_json::Value::Bool(true));
    extra.insert("autoRetryAllowed".to_string(), serde_json::Value::Bool(false));

    match rollback_res {
        Ok(()) => {
            // 防御性清理可能残留的失败证据键，确保成功回执绝不与任何中间失败字段并存
            if let Some(serde_json::Value::Object(ref mut obj)) = primary_err.details {
                obj.remove("rollbackError");
                obj.remove("actualRemoteState");
            }
            extra.insert("rollbackSucceeded".to_string(), serde_json::Value::Bool(true));
            extra.insert("partialWrite".to_string(), serde_json::Value::Bool(false));
        }
        Err(rb_err) => {
            let clean_rb = sanitize_diagnostic(&rb_err.message);
            extra.insert(
                "rollbackSucceeded".to_string(),
                serde_json::Value::Bool(false),
            );
            extra.insert("partialWrite".to_string(), serde_json::Value::Bool(true));
            extra.insert(
                "rollbackError".to_string(),
                serde_json::Value::String(clean_rb.clone()),
            );
            let binding = GitRepoBinding::from_write_context(ctx);
            if let Ok(actual_remotes) =
                read_remotes_snapshot_readonly_for_binding(runner, &binding).await
            {
                if let Ok(val) = serde_json::to_value(actual_remotes) {
                    extra.insert("actualRemoteState".to_string(), val);
                }
            }
            primary_err.retryable = false;
            primary_err.message = sanitize_diagnostic(&format!(
                "{}；多步操作补偿（{rollback_label}）未能安全恢复，仓库可能存在部分配置变更（{clean_rb}），请刷新后人工核对",
                primary_err.message
            ));
        }
    }

    primary_err.details = Some(merge_sanitized_error_details(
        primary_err.details.take(),
        extra,
    ));
    primary_err
}

/// 当本地配置写进程或补偿子进程命中“进程树退出未确认（`exitUnconfirmed = true`）”时，
/// 立即停止对同一 `.git/config` 的一切后续补偿写入，并组装保留“写入结果不确定、禁止自动重试、需刷新后人工核对”的终态回执（W4A-R5-P1-04）
fn enrich_exit_unconfirmed_stopped_compensation_error(
    mut primary_err: AppError,
    prior_rollback_attempted: bool,
    prior_rollback_err: Option<&AppError>,
    stopped_compensation_label: &str,
) -> AppError {
    primary_err.retryable = false;
    let mut extra = serde_json::Map::new();
    extra.insert("exitUnconfirmed".to_string(), serde_json::Value::Bool(true));
    extra.insert("processSpawned".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert(
        "rollbackAttempted".to_string(),
        serde_json::Value::Bool(prior_rollback_attempted),
    );
    extra.insert(
        "rollbackSucceeded".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert("partialWrite".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "rollbackSkippedReason".to_string(),
        serde_json::Value::String("exit_unconfirmed".to_string()),
    );
    if let Some(rb_err) = prior_rollback_err {
        extra.insert(
            "rollbackError".to_string(),
            serde_json::Value::String(sanitize_diagnostic(&rb_err.message)),
        );
    }
    primary_err.details = Some(merge_sanitized_error_details(
        primary_err.details.take(),
        extra,
    ));
    primary_err.message = sanitize_diagnostic(&format!(
        "{}；子进程树退出未确认，已立即停止对同一配置文件的后续补偿写入（{stopped_compensation_label}），写入结果不确定且可能存在部分配置变更，请刷新后人工核对",
        primary_err.message
    ));
    primary_err
}

/// 统一在写锁 post_publish 阶段组装远端本地变更响应（区分主 Git 成功、快照重扫与专项元数据刷新失败，W4A-R1-P1-07）
#[allow(clippy::too_many_arguments)]
fn finalize_remote_mutation_response(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    operation_id: String,
    completed_action: &str,
    op_label: &str,
    affected_remote_name: String,
    previous_remote_name: Option<String>,
    removed_tracking_branches: Vec<String>,
    affected_upstream_branches: Vec<String>,
    remotes: Vec<RemoteEntry>,
    diagnostic_output: Option<String>,
    metadata_refresh_err: Option<String>,
    snapshot: crate::ipc::RepoSnapshot,
    rescan_err: Option<AppError>,
) -> Result<(RemoteMutationResponse, crate::ipc::RepoSnapshot), AppError> {
    let known = serde_json::json!({
        "affectedRemoteName": affected_remote_name,
        "previousRemoteName": previous_remote_name,
        "removedTrackingBranches": removed_tracking_branches,
        "affectedUpstreamBranches": affected_upstream_branches,
        "metadataRefreshFailed": metadata_refresh_err.is_some(),
    });
    ensure_wave3a_session_before_delivery(
        handle,
        session_token,
        &operation_id,
        completed_action,
        op_label,
        WriteCompletionStatus::Succeeded,
        known.clone(),
        rescan_err.as_ref(),
        metadata_refresh_err.as_deref(),
    )?;
    if let Some(err) = rescan_err {
        return Err(enrich_post_write_rescan_failure_with_status(
            err,
            &operation_id,
            &snapshot,
            completed_action,
            WriteCompletionStatus::Succeeded,
            known,
            metadata_refresh_err.as_deref(),
        ));
    }
    let refresh_failed = metadata_refresh_err.is_some();
    let resp = RemoteMutationResponse {
        operation_id,
        snapshot: snapshot.clone(),
        remotes,
        affected_remote_name,
        previous_remote_name,
        removed_tracking_branches,
        affected_upstream_branches,
        diagnostic_output,
        refresh_failed,
        refresh_error: metadata_refresh_err,
    };
    Ok((resp, snapshot))
}

/// 写后安全复读最新远端列表：失败时不抛错覆盖已确认写入结论，而是返回 `(Vec::new(), Some(sanitized_err))`（W4A-R1-P1-07）
async fn read_post_write_remotes_nonfatal(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    op_label: &str,
) -> (Vec<RemoteEntry>, Option<String>) {
    match read_remotes_snapshot_readonly_for_binding(runner, binding).await {
        Ok(remotes) => (remotes, None),
        Err(err) => {
            let clean = sanitize_diagnostic(&err.message);
            let msg = if clean.trim().is_empty() {
                format!("{op_label}已执行成功，但写后刷新远端元数据失败")
            } else {
                format!("{op_label}已执行成功，但写后刷新远端元数据失败：{clean}")
            };
            (Vec::new(), Some(msg))
        }
    }
}

/// 新增远端（便捷入口，默认捕获当前活跃会话令牌）
pub async fn remote_add(
    handle: &RepoHandle,
    request: RemoteAddRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    let session_token = handle.session_token();
    remote_add_for_session(handle, &session_token, request, cancel).await
}

/// 测试专用入口：支持在 `remote_add` 关键窗口注入钩子
#[cfg(test)]
pub(crate) async fn remote_add_for_session_with_hooks(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteAddRequest,
    cancel: Option<&CancellationToken>,
    hooks: RemoteWriteTestHooks,
) -> Result<RemoteMutationResponse, AppError> {
    remote_add_internal(handle, session_token, request, cancel, hooks).await
}

/// 在不可变会话令牌与单仓写队列约束下新增远端（12D.1：严禁重名覆盖，支持可选初始 Push URL）
pub async fn remote_add_for_session(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteAddRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    remote_add_internal(
        handle,
        session_token,
        request,
        cancel,
        RemoteWriteTestHooks::default(),
    )
    .await
}

async fn remote_add_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteAddRequest,
    cancel: Option<&CancellationToken>,
    hooks: RemoteWriteTestHooks,
) -> Result<RemoteMutationResponse, AppError> {
    validate_remote_add_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "新增远端",
    )?;

    let op_id = request.operation_id.clone();
    let name = request.name.clone();
    let fetch_url = request.fetch_url.clone();
    let push_url = request.push_url.clone();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(op_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let session_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let hook_after_first = hooks.after_first_step_before_second;
    #[cfg(test)]
    let hook_after_second_err = hooks.after_second_step_inject_error;
    #[cfg(test)]
    let hook_before_comp = hooks.before_compensation_spawn;
    #[cfg(test)]
    let hook_before_post_read = hooks.before_post_write_metadata_read;
    #[cfg(test)]
    let injected_post_read_err = hooks.inject_post_write_metadata_read_error;
    #[cfg(test)]
    let hook_before_spawn = hooks.before_primary_write_spawn;
    #[cfg(not(test))]
    let _ = hooks;

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "新增远端已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "新增远端",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                verify_remote_name_with_git(&runner, &ctx, &name, &extra_envs).await?;

                let existing = list_configured_remotes_for_sync(&runner, &ctx, &extra_envs).await?;
                if existing.iter().any(|r| r == &name) {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{name}' 已存在，拒绝静默覆盖"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_already_exists",
                        "remoteName": name,
                    })));
                }

                // W4A-R1-P1-06：写前完整采集本地主 `.git/config` 中 `remote.<name>.*` 的全部既有键（含空值与自定义键如 tagOpt/prune），
                // 确保补偿时绝不会用 `--remove-section` 误删不属于本次操作的其他配置项
                let url_key = format!("remote.{name}.url");
                let fetch_key = format!("remote.{name}.fetch");
                let pushurl_key = format!("remote.{name}.pushurl");
                let before_section_entries = read_local_only_remote_section_entries_in_write_lock(
                    &runner,
                    &ctx,
                    &name,
                    &extra_envs,
                    false,
                )
                .await?;
                let before_url_vals = read_local_only_config_values_in_write_lock(
                    &runner,
                    &ctx,
                    &url_key,
                    &extra_envs,
                    false,
                )
                .await?;
                let before_fetch_vals = read_local_only_config_values_in_write_lock(
                    &runner,
                    &ctx,
                    &fetch_key,
                    &extra_envs,
                    false,
                )
                .await?;
                let before_pushurl_vals = read_local_only_config_values_in_write_lock(
                    &runner,
                    &ctx,
                    &pushurl_key,
                    &extra_envs,
                    false,
                )
                .await?;

                #[cfg(test)]
                if let Some(h) = hook_before_spawn {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!("执行 remote_add 测试钩子失败: {err}"))
                    })?;
                }

                let add_args = [
                    OsString::from("remote"),
                    OsString::from("add"),
                    OsString::from("--"),
                    OsString::from(&name),
                    OsString::from(&fetch_url),
                ];
                let (mut diag, _) = run_local_remote_write_git_guarded(
                    handle_ref,
                    session_token,
                    &runner,
                    &ctx,
                    &add_args,
                    &extra_envs,
                    "git remote add",
                    "remote_add",
                    false,
                )
                .await?;

                if let Some(ref p_url) = push_url {
                    #[cfg(test)]
                    if let Some(h) = hook_after_first {
                        tokio::task::spawn_blocking(h).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "执行 remote_add 两步间隙测试钩子失败: {err}"
                            ))
                        })?;
                    }

                    let set_push_args = [
                        OsString::from("config"),
                        OsString::from("--local"),
                        OsString::from("--add"),
                        OsString::from("--"),
                        OsString::from(&pushurl_key),
                        OsString::from(p_url),
                    ];
                    let step2_add_res = run_local_remote_write_git_guarded_detailed(
                        handle_ref,
                        session_token,
                        &runner,
                        &ctx,
                        &set_push_args,
                        &extra_envs,
                        "git config --local --add remote.pushurl",
                        "remote_add",
                        false,
                    )
                    .await;
                    #[cfg(test)]
                    let step2_add_res = match (step2_add_res, hook_after_second_err) {
                        (Ok(_), Some(injected_err)) => Err(Box::new(
                            super::remotes_guard::GuardedWriteFailure {
                                exit_unconfirmed: error_has_exit_unconfirmed(&injected_err),
                                error: injected_err,
                                spawned: true,
                            },
                        )),
                        (res, _) => res,
                    };
                    match step2_add_res {
                        Ok((push_diag, _)) => {
                            if !push_diag.is_empty() {
                                if !diag.is_empty() {
                                    diag.push('\n');
                                }
                                diag.push_str(&push_diag);
                            }
                        }
                        Err(failure) => {
                            if failure.exit_unconfirmed {
                                return Err(enrich_exit_unconfirmed_stopped_compensation_error(
                                    failure.error,
                                    false,
                                    None,
                                    "精准清理新增远端配置",
                                ));
                            }
                            let err = failure.error;
                            #[cfg(test)]
                            if let Some(h) = hook_before_comp {
                                tokio::task::spawn_blocking(h).await.map_err(|e| {
                                    AppError::internal_error(format!(
                                        "执行 remote_add 补偿前测试钩子失败: {e}"
                                    ))
                                })?;
                            }
                            // W4A-R1-P1-06 / P1-16：走受守卫独立收尾控制，覆盖第 2 步已落盘场景并核实节内非本次键绝不被误删
                            let rollback_res = rollback_remote_add_config_minimal(
                                handle_ref,
                                session_token,
                                &runner,
                                &ctx,
                                &name,
                                &fetch_url,
                                p_url,
                                &before_section_entries,
                                &before_url_vals,
                                &before_fetch_vals,
                                &before_pushurl_vals,
                                &extra_envs,
                            )
                            .await;
                            return Err(enrich_multi_step_rollback_error(
                                err,
                                &runner,
                                &ctx,
                                rollback_res,
                                "精准清理新增远端配置",
                            )
                            .await);
                        }
                    }
                }

                #[cfg(test)]
                if let Some(h) = hook_before_post_read {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 remote_add 写后复读前测试钩子失败: {err}"
                        ))
                    })?;
                }

                let binding = GitRepoBinding::from_write_context(&ctx);
                #[cfg(test)]
                let (remotes, meta_err) = if let Some(err_msg) = injected_post_read_err {
                    (Vec::new(), Some(err_msg))
                } else {
                    read_post_write_remotes_nonfatal(&runner, &binding, "新增远端").await
                };
                #[cfg(not(test))]
                let (remotes, meta_err) =
                    read_post_write_remotes_nonfatal(&runner, &binding, "新增远端").await;
                let diag_opt = (!diag.is_empty()).then_some(diag);
                Ok((name, remotes, diag_opt, meta_err))
            },
            move |(affected_name, remotes, diag_opt, meta_err), snapshot, rescan_err| async move {
                finalize_remote_mutation_response(
                    handle,
                    &session_for_post,
                    op_id,
                    "remote_add",
                    "新增远端",
                    affected_name,
                    None,
                    Vec::new(),
                    Vec::new(),
                    remotes,
                    diag_opt,
                    meta_err,
                    snapshot,
                    rescan_err,
                )
            },
        )
        .await?;

    Ok(outcome.value)
}

/// 精准最小回滚 `remote_add` 写入的本地配置（绝不调用 `git remote remove`，保护已有 tracking refs、分支关联与节内非本次配置键，W4A-R1-P1-06 / P1-16）
#[allow(clippy::too_many_arguments)]
async fn rollback_remote_add_config_minimal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    written_fetch_url: &str,
    attempted_push_url: &str,
    before_section_entries: &[(String, Option<Vec<u8>>)],
    before_url_vals: &[Vec<u8>],
    before_fetch_vals: &[Vec<u8>],
    before_pushurl_vals: &[Vec<u8>],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let url_key = format!("remote.{remote_name}.url");
    let fetch_key = format!("remote.{remote_name}.fetch");
    let pushurl_key = format!("remote.{remote_name}.pushurl");

    let mut expected_url_after = before_url_vals.to_vec();
    expected_url_after.push(written_fetch_url.as_bytes().to_vec());
    let default_fetch = format!("+refs/heads/*:refs/remotes/{remote_name}/*");
    let mut expected_fetch_after = before_fetch_vals.to_vec();
    expected_fetch_after.push(default_fetch.into_bytes());
    let mut expected_pushurl_if_landed = before_pushurl_vals.to_vec();
    expected_pushurl_if_landed.push(attempted_push_url.as_bytes().to_vec());

    let live_section_entries = read_local_only_remote_section_entries_in_write_lock(
        runner,
        ctx,
        remote_name,
        extra_envs,
        true,
    )
    .await?;
    let live_urls =
        read_local_only_config_values_in_write_lock(runner, ctx, &url_key, extra_envs, true)
            .await?;
    let live_fetches =
        read_local_only_config_values_in_write_lock(runner, ctx, &fetch_key, extra_envs, true)
            .await?;
    let live_pushurls =
        read_local_only_config_values_in_write_lock(runner, ctx, &pushurl_key, extra_envs, true)
            .await?;

    let pushurl_matches_expected =
        live_pushurls == before_pushurl_vals || live_pushurls == expected_pushurl_if_landed;
    if live_urls != expected_url_after
        || live_fetches != expected_fetch_after
        || !pushurl_matches_expected
    {
        return Err(AppError::stale_state(
            format!("回滚前检测到远端 '{remote_name}' 本地配置已变化，拒绝覆盖非本次写入项"),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    }

    // 核实节内不属于 `url`/`fetch`/`pushurl` 的其他键完全未变，且检查是否允许安全整节移除
    let filter_other_keys =
        |entries: &[(String, Option<Vec<u8>>)]| -> Vec<(String, Option<Vec<u8>>)> {
            entries
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "url" | "fetch" | "pushurl"))
                .cloned()
                .collect()
        };
    let before_other_keys = filter_other_keys(before_section_entries);
    let live_other_keys = filter_other_keys(&live_section_entries);
    if before_other_keys != live_other_keys {
        return Err(AppError::stale_state(
            format!("回滚前检测到远端 '{remote_name}' 配置节内其他配置键发生变化，拒绝整节覆盖"),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    }

    // 仅当写前主 `.git/config` 完全不存在 `[remote "<name>"]` 任何键，且当前节内也没有任何其他非本次键时，才允许 `--remove-section`
    if before_section_entries.is_empty() && live_other_keys.is_empty() {
        let remove_sec_args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--remove-section"),
            OsString::from("--"),
            OsString::from(format!("remote.{remote_name}")),
        ];
        run_local_remote_compensation_git(
            handle,
            session_token,
            runner,
            ctx,
            &remove_sec_args,
            extra_envs,
            "git config --local --remove-section (rollback)",
            false,
        )
        .await?;
    } else {
        // 节内存在写前已有键（如 tagOpt / prune 等）：绝不移除整节，仅逐键精确还原 url、fetch、pushurl
        restore_local_config_values_if_matching(
            handle,
            session_token,
            runner,
            ctx,
            &url_key,
            &[&expected_url_after],
            before_url_vals,
            extra_envs,
        )
        .await?;
        restore_local_config_values_if_matching(
            handle,
            session_token,
            runner,
            ctx,
            &fetch_key,
            &[&expected_fetch_after],
            before_fetch_vals,
            extra_envs,
        )
        .await?;
        restore_local_config_values_if_matching(
            handle,
            session_token,
            runner,
            ctx,
            &pushurl_key,
            &[&expected_pushurl_if_landed],
            before_pushurl_vals,
            extra_envs,
        )
        .await?;
    }

    // 全节复核：确保 `remote.<name>.*` 所有键（含空值与节内其他预置键）与写前逐项一致
    let after_section_entries = read_local_only_remote_section_entries_in_write_lock(
        runner,
        ctx,
        remote_name,
        extra_envs,
        true,
    )
    .await?;
    if after_section_entries != before_section_entries {
        return Err(AppError::git_error(
            format!("新增远端 '{remote_name}' 补偿回滚后复核与写前配置节不完全一致"),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}

/// 编辑远端 URL 或恢复 Push URL 继承（便捷入口）
pub async fn remote_set_url(
    handle: &RepoHandle,
    request: RemoteSetUrlRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    let session_token = handle.session_token();
    remote_set_url_for_session(handle, &session_token, request, cancel).await
}

/// 测试专用入口：支持在 `remote_set_url` 关键窗口注入钩子
#[cfg(test)]
pub(crate) async fn remote_set_url_for_session_with_hooks(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteSetUrlRequest,
    cancel: Option<&CancellationToken>,
    hooks: RemoteWriteTestHooks,
) -> Result<RemoteMutationResponse, AppError> {
    remote_set_url_internal(handle, session_token, request, cancel, hooks).await
}

/// 在不可变会话令牌与单仓写队列约束下编辑远端 Fetch/Push URL 或恢复 Push 继承（12D.1）
pub async fn remote_set_url_for_session(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteSetUrlRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    remote_set_url_internal(
        handle,
        session_token,
        request,
        cancel,
        RemoteWriteTestHooks::default(),
    )
    .await
}

async fn remote_set_url_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteSetUrlRequest,
    cancel: Option<&CancellationToken>,
    hooks: RemoteWriteTestHooks,
) -> Result<RemoteMutationResponse, AppError> {
    validate_remote_set_url_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "编辑远端地址",
    )?;

    let op_id = request.operation_id.clone();
    let name = request.name.clone();
    let new_fetch_url = request.fetch_url.clone();
    let new_push_url = request.push_url.clone();
    let reset_push_inherited = request.reset_push_url_to_inherited;
    let expected_config_fingerprint = request.expected_config_fingerprint.clone();
    let target_fetch_entry_id = request.target_fetch_url_entry_id.clone();
    let target_push_entry_id = request.target_push_url_entry_id.clone();
    let expected_fetch_url = request.expected_fetch_url.clone();
    let expected_push_url = request.expected_push_url.clone();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(op_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let session_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let hook_after_first = hooks.after_first_step_before_second;
    #[cfg(test)]
    let hook_after_second_err = hooks.after_second_step_inject_error;
    #[cfg(test)]
    let hook_before_comp = hooks.before_compensation_spawn;
    #[cfg(test)]
    let hook_before_post_read = hooks.before_post_write_metadata_read;
    #[cfg(test)]
    let injected_post_read_err = hooks.inject_post_write_metadata_read_error;
    #[cfg(test)]
    let hook_before_spawn = hooks.before_primary_write_spawn;
    #[cfg(test)]
    let mut hook_after_rebuild_unset = hooks.after_rebuild_unset_before_add;
    #[cfg(not(test))]
    let _ = hooks;

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "编辑远端地址已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "编辑远端地址",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let binding = GitRepoBinding::from_write_context(&ctx);
                let detailed =
                    read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await?;
                let Some(target_remote) = detailed.remotes.iter().find(|r| r.entry.name == name)
                else {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{name}' 不存在，无法编辑地址"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_not_found",
                        "remoteName": name,
                    })));
                };

                // W4A-R1-P1-01：写锁内强校验完整配置与影响范围指纹
                verify_remote_config_fingerprint(
                    &ctx,
                    &name,
                    &target_remote.entry.config_fingerprint,
                    &expected_config_fingerprint,
                )?;

                // 兼容核对可选 expectedFetchUrl / expectedPushUrl（含 pushInsteadOf 展开后的真实有效 Push URL）
                if let Some(ref exp_fetch) = expected_fetch_url {
                    let raw_candidates: Vec<String> = target_remote
                        .raw_effective_fetch_urls
                        .iter()
                        .chain(target_remote.fetch_url_entries.iter().map(|e| &e.raw_value))
                        .cloned()
                        .collect();
                    if !expected_url_matches_any(&raw_candidates, exp_fetch) {
                        return Err(AppError::stale_state(
                            format!(
                                "远端 '{name}' 的当前 Fetch URL 与预期配置快照不一致，已拒绝写入，请刷新后重试"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "remote_fetch_url_drifted",
                            "remoteName": name,
                        })));
                    }
                }
                if let Some(ref exp_push) = expected_push_url {
                    let raw_candidates: Vec<String> = target_remote
                        .raw_effective_push_urls
                        .iter()
                        .chain(target_remote.push_url_entries.iter().map(|e| &e.raw_value))
                        .cloned()
                        .collect();
                    if !expected_url_matches_any(&raw_candidates, exp_push) {
                        return Err(AppError::stale_state(
                            format!(
                                "远端 '{name}' 的当前 Push URL 与预期配置快照不一致，已拒绝写入，请刷新后重试"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "remote_push_url_drifted",
                            "remoteName": name,
                        })));
                    }
                }

                // W4A-R1-P1-04 / P1-06：所有定位校验在任何写入之前全部完成（保留精确物理槽位索引与无损原始字节，零部分写入）
                let fetch_target = if new_fetch_url.is_some() {
                    let Some((phys_idx, entry)) = resolve_editable_remote_url_target(
                        &ctx,
                        target_remote,
                        false,
                        target_fetch_entry_id.as_deref(),
                        expected_fetch_url.as_deref(),
                    )?
                    else {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{name}' 未找到可编辑的本地 Fetch URL 配置项"
                        )));
                    };
                    Some((phys_idx, entry.raw_bytes.clone()))
                } else {
                    None
                };

                let push_target = if new_push_url.is_some() {
                    resolve_editable_remote_url_target(
                        &ctx,
                        target_remote,
                        true,
                        target_push_entry_id.as_deref(),
                        expected_push_url.as_deref(),
                    )?
                    .map(|(phys_idx, entry)| (phys_idx, entry.raw_bytes.clone()))
                } else {
                    None
                };

                if reset_push_inherited
                    && (target_remote.has_non_local_pushurl
                        || target_remote.push_url_entries.iter().any(|e| !e.editable))
                {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{name}' 存在来自外部/include/全局配置的显式 pushurl，无法仅通过仓库本地配置恢复 Push URL 继承，已拒绝执行局部清除"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "external_push_url_cannot_be_reset",
                        "remoteName": name,
                    })));
                }

                // W4A-R1-P1-04 / P1-06：写前精确记录仅属于当前仓库主 `.git/config` 的无损原始字节物理值数组（完整保留空值重置槽位与非 UTF-8 原始字节）
                let url_key = format!("remote.{name}.url");
                let pushurl_key = format!("remote.{name}.pushurl");
                let before_local_fetch_urls = read_local_only_config_values_in_write_lock(
                    &runner,
                    &ctx,
                    &url_key,
                    &extra_envs,
                    false,
                )
                .await?;
                let before_local_push_urls = read_local_only_config_values_in_write_lock(
                    &runner,
                    &ctx,
                    &pushurl_key,
                    &extra_envs,
                    false,
                )
                .await?;

                // 写前预先校验目标物理槽位与预期原始字节严格一致（确保不在两步中途才发现物理漂移），
                // 并拦截：
                // 1) 需要整体重建且存在任意外部配置来源（无论外部槽位在本地槽位之前还是之后，防止尾段被删除后重建到更早同名段，W4A-R1-P1-04）；
                // 2) 需要整体重建且包含非 UTF-8 原始字节，或多值原位替换目标自身含非 UTF-8 原始字节（防止有损篡改未选中项原始字节，W4A-R1-P1-06）。
                if let Some((phys_idx, ref exp_old)) = fetch_target {
                    if before_local_fetch_urls.get(phys_idx).map(Vec::as_slice)
                        != Some(exp_old.as_slice())
                    {
                        return Err(AppError::stale_state(
                            format!("远端 '{name}' 本地 Fetch URL 物理槽位 #{phys_idx} 与快照原始字节不一致，请刷新后重试"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let needs_rebuild =
                        url_slot_edit_requires_full_rebuild(&before_local_fetch_urls, exp_old);
                    if needs_rebuild && has_any_non_local_url_slot(&target_remote.all_fetch_url_slots)
                    {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{name}' 的 Fetch URL 存在重复本地条目且同时存在外部 include/配置层来源，整体重建可能改变配置段位置、有效地址顺序或空值重置语义，已拒绝修改"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "interleaved_duplicate_remote_url_rebuild_not_supported",
                            "remoteName": name,
                            "urlKind": "fetch",
                        })));
                    }
                    if (needs_rebuild
                        && local_url_values_contain_non_utf8(&before_local_fetch_urls))
                        || (before_local_fetch_urls.len() > 1 && std::str::from_utf8(exp_old).is_err())
                    {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{name}' 的本地 Fetch URL 列表包含非 UTF-8 原始字节，无法通过 CLI 整体重建或匹配原值而不产生有损改写，已拒绝修改"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "non_utf8_remote_url_rebuild_not_supported",
                            "remoteName": name,
                            "urlKind": "fetch",
                        })));
                    }
                }
                if let Some((phys_idx, ref exp_old)) = push_target {
                    if before_local_push_urls.get(phys_idx).map(Vec::as_slice)
                        != Some(exp_old.as_slice())
                    {
                        return Err(AppError::stale_state(
                            format!("远端 '{name}' 本地 Push URL 物理槽位 #{phys_idx} 与快照原始字节不一致，请刷新后重试"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let needs_rebuild =
                        url_slot_edit_requires_full_rebuild(&before_local_push_urls, exp_old);
                    if needs_rebuild && has_any_non_local_url_slot(&target_remote.all_push_url_slots)
                    {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{name}' 的 Push URL 存在重复本地条目且同时存在外部 include/配置层来源，整体重建可能改变配置段位置、实际推送目的地顺序或空值重置语义，已拒绝修改"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "interleaved_duplicate_remote_url_rebuild_not_supported",
                            "remoteName": name,
                            "urlKind": "push",
                        })));
                    }
                    if (needs_rebuild && local_url_values_contain_non_utf8(&before_local_push_urls))
                        || (before_local_push_urls.len() > 1 && std::str::from_utf8(exp_old).is_err())
                    {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{name}' 的本地 Push URL 列表包含非 UTF-8 原始字节，无法通过 CLI 整体重建或匹配原值而不产生有损改写，已拒绝修改"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "non_utf8_remote_url_rebuild_not_supported",
                            "remoteName": name,
                            "urlKind": "push",
                        })));
                    }
                }

                // W4A-R5-P1-01：继承态首次向主配置追加显式 Push URL 前，必须预检后置外部空 `pushurl=` 重置槽位（如 Git 2.46+ `config.worktree`），
                // 无法证明新增显式 Push URL 最终生效时在修改 Fetch 前拒绝整个请求（零修改）
                if new_push_url.is_some() && push_target.is_none() {
                    verify_first_explicit_push_url_not_cleared_by_external_reset(
                        target_remote,
                        detailed.empty_url_resets_previous,
                    )?;
                }

                // 预计算两步预期落盘原始字节列表（供写前无损回滚预检与写后/补偿核对共用，W4A-R1-P1-06 / W4A-R5-P1-05）
                let planned_fetch_after: Option<Vec<Vec<u8>>> =
                    match (&new_fetch_url, &fetch_target) {
                        (Some(ref fetch_url), Some((phys_idx, _))) => {
                            let mut next = before_local_fetch_urls.clone();
                            next[*phys_idx] = fetch_url.as_bytes().to_vec();
                            Some(next)
                        }
                        _ => None,
                    };
                let planned_push_after: Option<Vec<Vec<u8>>> = if reset_push_inherited {
                    Some(Vec::new())
                } else if let Some(ref push_url) = new_push_url {
                    if let Some((phys_idx, _)) = &push_target {
                        let mut next = before_local_push_urls.clone();
                        next[*phys_idx] = push_url.as_bytes().to_vec();
                        Some(next)
                    } else {
                        let mut next = before_local_push_urls.clone();
                        next.push(push_url.as_bytes().to_vec());
                        Some(next)
                    }
                } else {
                    None
                };

                // W4A-R5-P1-05：对需要多步补偿的请求（同时编辑 Fetch 与 Push/恢复继承），在第一步写入前验证所有可能恢复的原始值均可无损写回
                if let (Some(ref planned_fetch), Some(ref planned_push)) =
                    (&planned_fetch_after, &planned_push_after)
                {
                    verify_local_config_rollback_lossless_before_multi_step_write(
                        &url_key,
                        &before_local_fetch_urls,
                        planned_fetch,
                        &ctx.operation_id,
                    )?;
                    verify_local_config_rollback_lossless_before_multi_step_write(
                        &pushurl_key,
                        &before_local_push_urls,
                        planned_push,
                        &ctx.operation_id,
                    )?;
                }

                let before_remote_snapshot = target_remote.clone();
                let before_url_rewrite_rules = detailed.url_rewrite_rules.clone();

                #[cfg(test)]
                if let Some(h) = hook_before_spawn {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!("执行 remote_set_url 测试钩子失败: {err}"))
                    })?;
                }

                let mut diag_parts: Vec<String> = Vec::new();
                let mut written_fetch_after: Option<Vec<Vec<u8>>> = None;

                // 1. 更新本地 Fetch URL（按精确物理槽位替换；若重复值重建中途失败，由最外层统一终验并生成唯一回执）
                if let (Some(ref fetch_url), Some((phys_idx, ref exp_old))) =
                    (&new_fetch_url, &fetch_target)
                {
                    #[cfg(test)]
                    let fetch_rebuild_hook = if !reset_push_inherited && new_push_url.is_none() {
                        hook_after_rebuild_unset.take()
                    } else {
                        None
                    };
                    match replace_local_config_url_slot(
                        handle_ref,
                        session_token,
                        &runner,
                        &ctx,
                        &url_key,
                        &before_local_fetch_urls,
                        *phys_idx,
                        exp_old,
                        fetch_url,
                        &extra_envs,
                        "remote_set_url",
                        #[cfg(test)]
                        fetch_rebuild_hook,
                    )
                    .await
                    {
                        Ok((d, expected_after)) => {
                            if !d.is_empty() {
                                diag_parts.push(d);
                            }
                            written_fetch_after = Some(expected_after);
                        }
                        Err(slot_err) => {
                            let ReplaceSlotError {
                                primary_err,
                                self_rollback_result,
                                exit_unconfirmed,
                            } = *slot_err;
                            if exit_unconfirmed {
                                let prior_attempted = self_rollback_result.is_some();
                                let prior_rb_err = self_rollback_result
                                    .as_ref()
                                    .and_then(|res| res.as_ref().err());
                                return Err(enrich_exit_unconfirmed_stopped_compensation_error(
                                    primary_err,
                                    prior_attempted,
                                    prior_rb_err,
                                    &format!("恢复本地多值配置 '{url_key}'"),
                                ));
                            }
                            if let Some(inner_rb_res) = self_rollback_result {
                                let final_rb_res: Result<(), AppError> = async {
                                    inner_rb_res?;
                                    verify_remote_url_state_fully_restored_after_rollback(
                                        &runner,
                                        &ctx,
                                        &name,
                                        &url_key,
                                        &pushurl_key,
                                        &before_local_fetch_urls,
                                        &before_local_push_urls,
                                        &before_remote_snapshot,
                                        &extra_envs,
                                    )
                                    .await
                                }
                                .await;
                                return Err(enrich_multi_step_rollback_error(
                                    primary_err,
                                    &runner,
                                    &ctx,
                                    final_rb_res,
                                    &format!("恢复本地多值配置 '{url_key}'"),
                                )
                                .await);
                            }
                            return Err(primary_err);
                        }
                    }
                }

                let has_step2 = reset_push_inherited || new_push_url.is_some();
                if written_fetch_after.is_some() && has_step2 {
                    #[cfg(test)]
                    if let Some(h) = hook_after_first {
                        tokio::task::spawn_blocking(h).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "执行 remote_set_url 两步间隙测试钩子失败: {err}"
                            ))
                        })?;
                    }
                }

                // 2. 更新显式 Push URL 或清除本地 pushurl 恢复继承（失败或取消时由最外层统一协调 Push 与 Fetch 补偿及唯一终验回执，W4A-R4-P1-02）
                let mut expected_push_after: Option<Vec<Vec<u8>>> = None;
                let step2_res: Result<(), Box<ReplaceSlotError>> = if reset_push_inherited {
                    let unset_args = [
                        OsString::from("config"),
                        OsString::from("--local"),
                        OsString::from("--unset-all"),
                        OsString::from("--"),
                        OsString::from(&pushurl_key),
                    ];
                    match run_local_remote_write_git_guarded_detailed(
                        handle_ref,
                        session_token,
                        &runner,
                        &ctx,
                        &unset_args,
                        &extra_envs,
                        "git config --local --unset-all remote.pushurl",
                        "remote_set_url",
                        true,
                    )
                    .await
                    {
                        Ok((d, _)) => {
                            if !d.is_empty() {
                                diag_parts.push(d);
                            }
                            expected_push_after = Some(Vec::new());
                            Ok(())
                        }
                        Err(failure) => Err(Box::new(ReplaceSlotError {
                            primary_err: failure.error,
                            self_rollback_result: None,
                            exit_unconfirmed: failure.exit_unconfirmed,
                        })),
                    }
                } else if let Some(ref push_url) = new_push_url {
                    if let Some((phys_idx, ref exp_old)) = &push_target {
                        match replace_local_config_url_slot(
                            handle_ref,
                            session_token,
                            &runner,
                            &ctx,
                            &pushurl_key,
                            &before_local_push_urls,
                            *phys_idx,
                            exp_old,
                            push_url,
                            &extra_envs,
                            "remote_set_url",
                            #[cfg(test)]
                            hook_after_rebuild_unset.take(),
                        )
                        .await
                        {
                            Ok((d, after_list)) => {
                                if !d.is_empty() {
                                    diag_parts.push(d);
                                }
                                expected_push_after = Some(after_list);
                                Ok(())
                            }
                            Err(err) => Err(err),
                        }
                    } else {
                        // 继承态首次添加显式 pushurl
                        let add_args = [
                            OsString::from("config"),
                            OsString::from("--local"),
                            OsString::from("--add"),
                            OsString::from("--"),
                            OsString::from(&pushurl_key),
                            OsString::from(push_url),
                        ];
                        match run_local_remote_write_git_guarded_detailed(
                            handle_ref,
                            session_token,
                            &runner,
                            &ctx,
                            &add_args,
                            &extra_envs,
                            "git config --local --add remote.pushurl",
                            "remote_set_url",
                            false,
                        )
                        .await
                        {
                            Ok((d, _)) => {
                                if !d.is_empty() {
                                    diag_parts.push(d);
                                }
                                let mut after_list = before_local_push_urls.clone();
                                after_list.push(push_url.as_bytes().to_vec());
                                expected_push_after = Some(after_list);
                                Ok(())
                            }
                            Err(failure) => Err(Box::new(ReplaceSlotError {
                                primary_err: failure.error,
                                self_rollback_result: None,
                                exit_unconfirmed: failure.exit_unconfirmed,
                            })),
                        }
                    }
                } else {
                    Ok(())
                };

                #[cfg(test)]
                let step2_res = match (step2_res, hook_after_second_err) {
                    (Ok(()), Some(injected_err)) if has_step2 => Err(Box::new(ReplaceSlotError {
                        exit_unconfirmed: error_has_exit_unconfirmed(&injected_err),
                        primary_err: injected_err,
                        self_rollback_result: None,
                    })),
                    (res, _) => res,
                };

                if let Err(step2_slot_err) = step2_res {
                    let ReplaceSlotError {
                        primary_err: step2_err,
                        self_rollback_result: step2_self_rb,
                        exit_unconfirmed: step2_exit_unconfirmed,
                    } = *step2_slot_err;
                    // W4A-R5-P1-04：一旦第 2 步或其内层补偿命中进程树退出未确认（`exit_unconfirmed = true`），
                    // 立即停止对同一 `.git/config` 的一切后续补偿写入（绝不启动 Fetch URL 逆向写入），
                    // 保留写入结果不确定、禁止自动重试与需刷新后人工核对的回执！
                    if step2_exit_unconfirmed {
                        let prior_attempted = step2_self_rb.is_some();
                        let prior_rb_err = step2_self_rb.as_ref().and_then(|res| res.as_ref().err());
                        return Err(enrich_exit_unconfirmed_stopped_compensation_error(
                            step2_err,
                            prior_attempted,
                            prior_rb_err,
                            "全字段恢复 Fetch 与 Push URL 配置",
                        ));
                    }
                    // W4A-R1-P1-06 / P1-16 / W4A-R4-P1-02：最外层统一协调 Push 与 Fetch 补偿并执行唯一一次跨字段终验；
                    // 若外层最终完整恢复，绝不残留任何内层 rollbackError、中间 actualRemoteState 或失败文案！
                    let need_rollback =
                        written_fetch_after.is_some() || step2_self_rb.is_some() || has_step2;
                    if need_rollback {
                        #[cfg(test)]
                        if let Some(h) = hook_before_comp {
                            tokio::task::spawn_blocking(h).await.map_err(|e| {
                                AppError::internal_error(format!(
                                    "执行 remote_set_url 补偿前测试钩子失败: {e}"
                                ))
                            })?;
                        }
                        // 1) 汇总或补齐第 2 步 Push URL 补偿；若外层 Push 补偿自身命中 `exitUnconfirmed`，立即中止后续 Fetch 逆写（W4A-R5-P1-04）
                        let push_rb_res: Result<(), AppError> = match step2_self_rb {
                            Some(res) => res,
                            None => {
                                if let Some(ref planned_push) = planned_push_after {
                                    restore_local_config_values_if_matching(
                                        handle_ref,
                                        session_token,
                                        &runner,
                                        &ctx,
                                        &pushurl_key,
                                        &[planned_push.as_slice()],
                                        &before_local_push_urls,
                                        &extra_envs,
                                    )
                                    .await
                                } else {
                                    Ok(())
                                }
                            }
                        };
                        if let Err(ref rb_err) = push_rb_res {
                            if error_has_exit_unconfirmed(rb_err) {
                                return Err(enrich_exit_unconfirmed_stopped_compensation_error(
                                    step2_err,
                                    true,
                                    Some(rb_err),
                                    "全字段恢复 Fetch 与 Push URL 配置",
                                ));
                            }
                        }
                        let rollback_res: Result<(), AppError> = async {
                            // 2) 若第 1 步已写入 Fetch URL，将其精确回滚至写前原值（含空值重置槽位与无损原始字节）
                            let fetch_rb_res: Result<(), AppError> =
                                if let Some(ref expected_written_fetch) = written_fetch_after {
                                    restore_local_config_values_if_matching(
                                        handle_ref,
                                        session_token,
                                        &runner,
                                        &ctx,
                                        &url_key,
                                        &[expected_written_fetch.as_slice()],
                                        &before_local_fetch_urls,
                                        &extra_envs,
                                    )
                                    .await
                                } else {
                                    Ok(())
                                };
                            push_rb_res?;
                            fetch_rb_res?;
                            // 3) W4A-R1-P1-06 / W4A-R4-P1-02：外层全字段恢复完成后统一做唯一一次完整终验
                            verify_remote_url_state_fully_restored_after_rollback(
                                &runner,
                                &ctx,
                                &name,
                                &url_key,
                                &pushurl_key,
                                &before_local_fetch_urls,
                                &before_local_push_urls,
                                &before_remote_snapshot,
                                &extra_envs,
                            )
                            .await?;
                            Ok(())
                        }
                        .await;
                        return Err(enrich_multi_step_rollback_error(
                            step2_err,
                            &runner,
                            &ctx,
                            rollback_res,
                            "全字段恢复 Fetch 与 Push URL 配置",
                        )
                        .await);
                    }
                    return Err(step2_err);
                }

                #[cfg(test)]
                if let Some(h) = hook_before_post_read {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 remote_set_url 写后复读前测试钩子失败: {err}"
                        ))
                    })?;
                }

                // 3. 写后同时核验物理配置（含空值槽位）与实际生效地址（W4A-R1-P1-04 / P1-07）
                let mut post_notes: Vec<String> = Vec::new();
                if let Some(ref expected_fetch_list) = written_fetch_after {
                    match read_local_only_config_values_in_write_lock(
                        &runner,
                        &ctx,
                        &url_key,
                        &extra_envs,
                        true,
                    )
                    .await
                    {
                        Ok(actual) if &actual != expected_fetch_list => {
                            post_notes.push(format!(
                                "写后核对远端 '{name}' 本地 Fetch URL 物理列表与预期不完全一致"
                            ));
                        }
                        Err(err) => {
                            post_notes.push(format!(
                                "写后核对远端 '{name}' 本地 Fetch URL 物理列表失败：{}",
                                sanitize_diagnostic(&err.message)
                            ));
                        }
                        Ok(_) => {}
                    }
                }
                if let Some(ref expected_push_list) = expected_push_after {
                    match read_local_only_config_values_in_write_lock(
                        &runner,
                        &ctx,
                        &pushurl_key,
                        &extra_envs,
                        true,
                    )
                    .await
                    {
                        Ok(actual) if &actual != expected_push_list => {
                            post_notes.push(format!(
                                "写后核对远端 '{name}' 本地 Push URL 物理列表与预期不完全一致"
                            ));
                        }
                        Err(err) => {
                            post_notes.push(format!(
                                "写后核对远端 '{name}' 本地 Push URL 物理列表失败：{}",
                                sanitize_diagnostic(&err.message)
                            ));
                        }
                        Ok(_) => {}
                    }
                }

                #[cfg(test)]
                let post_detailed_res = if let Some(err_msg) = injected_post_read_err {
                    Err(AppError::io_error(err_msg))
                } else {
                    read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await
                };
                #[cfg(not(test))]
                let post_detailed_res =
                    read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await;

                let (remotes, mut meta_err) = match post_detailed_res {
                    Ok(after_detailed) => {
                        if let Some(updated_detail) =
                            after_detailed.remotes.iter().find(|r| r.entry.name == name)
                        {
                            // W4A-R1-P1-04：写后严格比对完整有效地址序列（含数量、顺序、带来源槽位及全部未选中条目），
                            // 绝不仅凭新值出现在集合中就放过顺序或条目漂移
                            let fetch_edit_spec = match (&new_fetch_url, &fetch_target) {
                                (Some(ref u), Some((phys_idx, _))) => Some((*phys_idx, u.as_str())),
                                _ => None,
                            };
                            let push_edit_spec = new_push_url
                                .as_deref()
                                .map(|u| (push_target.as_ref().map(|(idx, _)| *idx), u));
                            post_notes.extend(verify_post_write_effective_url_sequences(
                                &name,
                                &before_remote_snapshot,
                                updated_detail,
                                &before_url_rewrite_rules,
                                &after_detailed.url_rewrite_rules,
                                fetch_edit_spec,
                                push_edit_spec,
                                reset_push_inherited,
                            ));
                        } else {
                            post_notes.push(format!(
                                "写后核对未能在最新远端列表中定位远端 '{name}'"
                            ));
                        }
                        let public_remotes: Vec<RemoteEntry> = after_detailed
                            .remotes
                            .into_iter()
                            .map(|r| r.entry)
                            .collect();
                        (public_remotes, None)
                    }
                    Err(err) => {
                        let clean = sanitize_diagnostic(&err.message);
                        let msg = if clean.trim().is_empty() {
                            "编辑远端地址已执行成功，但写后刷新远端元数据失败".to_string()
                        } else {
                            format!("编辑远端地址已执行成功，但写后刷新远端元数据失败：{clean}")
                        };
                        (Vec::new(), Some(msg))
                    }
                };
                if !post_notes.is_empty() {
                    let joined = post_notes.join("；");
                    meta_err = Some(match meta_err {
                        Some(existing) => format!("{existing}；{joined}"),
                        None => joined,
                    });
                }

                let diag_opt = (!diag_parts.is_empty()).then(|| diag_parts.join("\n"));
                Ok((name, remotes, diag_opt, meta_err))
            },
            move |(affected_name, remotes, diag_opt, meta_err), snapshot, rescan_err| async move {
                finalize_remote_mutation_response(
                    handle,
                    &session_for_post,
                    op_id,
                    "remote_set_url",
                    "编辑远端地址",
                    affected_name,
                    None,
                    Vec::new(),
                    Vec::new(),
                    remotes,
                    diag_opt,
                    meta_err,
                    snapshot,
                    rescan_err,
                )
            },
        )
        .await?;

    Ok(outcome.value)
}

/// 重命名远端（便捷入口）
pub async fn remote_rename(
    handle: &RepoHandle,
    request: RemoteRenameRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    let session_token = handle.session_token();
    remote_rename_for_session(handle, &session_token, request, cancel).await
}

/// 在不可变会话令牌与单仓写队列约束下重命名远端（12D.1：同步配置、`refs/remotes/*` 与本地 upstream）
pub async fn remote_rename_for_session(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteRenameRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    validate_remote_rename_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "重命名远端",
    )?;

    let op_id = request.operation_id.clone();
    let old_name = request.old_name.clone();
    let new_name = request.new_name.clone();
    let expected_config_fingerprint = request.expected_config_fingerprint.clone();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(op_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let session_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "重命名远端已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "重命名远端",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                verify_remote_name_with_git(&runner, &ctx, &new_name, &extra_envs).await?;

                let binding = GitRepoBinding::from_write_context(&ctx);
                let detailed =
                    read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await?;
                let Some(old_remote) = detailed.remotes.iter().find(|r| r.entry.name == old_name)
                else {
                    return Err(AppError::invalid_input(format!(
                        "待重命名的远端 '{old_name}' 不存在"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_not_found",
                        "remoteName": old_name,
                    })));
                };
                if detailed.remotes.iter().any(|r| r.entry.name == new_name) {
                    return Err(AppError::invalid_input(format!(
                        "目标远端名称 '{new_name}' 已存在，禁止覆盖重命名"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_already_exists",
                        "remoteName": new_name,
                    })));
                }

                // W4A-R1-P1-01：配置与影响范围指纹强校验
                verify_remote_config_fingerprint(
                    &ctx,
                    &old_name,
                    &old_remote.entry.config_fingerprint,
                    &expected_config_fingerprint,
                )?;

                // W4A-R2-P1-01：校验全部远端配置项与分支关联仅来自仓库主 `.git/config`，防止外部/include 残留旧远端或丢失端点
                verify_remote_config_local_only_for_rename_or_delete(
                    &ctx,
                    &detailed,
                    old_remote,
                    Some(&new_name),
                )?;

                // W4A-R1-P1-02 / W4A-R4-P0-01：嵌套远端命名空间与自定义跨远端映射强拦截（兼容 files 与 reftable）
                let (before_direct_refs, before_symrefs) =
                    read_remote_tracking_refs_in_write_lock(&runner, &ctx, &extra_envs).await?;
                verify_remote_namespace_isolated_for_rename_or_delete(
                    &runner,
                    &ctx,
                    &detailed,
                    &old_name,
                    Some(&new_name),
                    &before_direct_refs,
                    &before_symrefs,
                    &extra_envs,
                )
                .await?;

                let before_effective_fetch_bytes = old_remote.raw_effective_fetch_url_bytes.clone();
                let before_effective_push_bytes = old_remote.raw_effective_push_url_bytes.clone();
                let affected_upstream = old_remote.entry.upstream_local_branches.clone();
                let args = [
                    OsString::from("remote"),
                    OsString::from("rename"),
                    OsString::from("--"),
                    OsString::from(&old_name),
                    OsString::from(&new_name),
                ];
                let (diag, _) = run_local_remote_write_git_guarded(
                    handle_ref,
                    session_token,
                    &runner,
                    &ctx,
                    &args,
                    &extra_envs,
                    "git remote rename",
                    "remote_rename",
                    false,
                )
                .await?;

                // W4A-R2-P1-01 / W4A-R1-P1-06：写后核验旧名消失、新名存在且有效 Fetch/Push 端点原始字节序列完整保留
                let (after_remotes, meta_err) =
                    match read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding)
                        .await
                    {
                        Ok(after_detailed) => {
                            let old_still_exists = after_detailed
                                .remotes
                                .iter()
                                .any(|r| r.entry.name == old_name);
                            let new_remote_opt = after_detailed
                                .remotes
                                .iter()
                                .find(|r| r.entry.name == new_name);
                            let endpoints_preserved = new_remote_opt.is_some_and(|r| {
                                r.raw_effective_fetch_url_bytes == before_effective_fetch_bytes
                                    && r.raw_effective_push_url_bytes == before_effective_push_bytes
                            });
                            if old_still_exists || new_remote_opt.is_none() || !endpoints_preserved
                            {
                                return Err(AppError::git_error(
                                    format!(
                                        "重命名远端 '{old_name}' -> '{new_name}' 后置条件核验失败（旧远端是否残留={old_still_exists}，新远端是否存在={}，有效端点是否完整={endpoints_preserved}），请刷新核对仓库与外部配置文件",
                                        new_remote_opt.is_some()
                                    ),
                                    None,
                                    None,
                                    Some(ctx.operation_id.clone()),
                                    None,
                                    None,
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "remote_rename_postcondition_failed",
                                    "oldRemoteName": old_name,
                                    "newRemoteName": new_name,
                                    "oldRemoteStillPresent": old_still_exists,
                                    "newRemotePresent": new_remote_opt.is_some(),
                                    "endpointsPreserved": endpoints_preserved,
                                    "autoRetryAllowed": false,
                                })));
                            }
                            let list = after_detailed
                                .remotes
                                .into_iter()
                                .map(|r| r.entry)
                                .collect();
                            (list, None)
                        }
                        Err(err) => {
                            let clean = sanitize_diagnostic(&err.message);
                            let msg = if clean.trim().is_empty() {
                                "重命名远端已执行成功，但写后刷新远端元数据失败".to_string()
                            } else {
                                format!("重命名远端已执行成功，但写后刷新远端元数据失败：{clean}")
                            };
                            (Vec::new(), Some(msg))
                        }
                    };
                let diag_opt = (!diag.is_empty()).then_some(diag);
                Ok((
                    new_name,
                    old_name,
                    affected_upstream,
                    after_remotes,
                    diag_opt,
                    meta_err,
                ))
            },
            move |(new_remote, old_remote, affected_upstream, remotes, diag_opt, meta_err),
                  snapshot,
                  rescan_err| async move {
                finalize_remote_mutation_response(
                    handle,
                    &session_for_post,
                    op_id,
                    "remote_rename",
                    "重命名远端",
                    new_remote,
                    Some(old_remote),
                    Vec::new(),
                    affected_upstream,
                    remotes,
                    diag_opt,
                    meta_err,
                    snapshot,
                    rescan_err,
                )
            },
        )
        .await?;

    Ok(outcome.value)
}

/// 删除本地远端配置（便捷入口）
pub async fn remote_delete(
    handle: &RepoHandle,
    request: RemoteDeleteRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    let session_token = handle.session_token();
    remote_delete_for_session(handle, &session_token, request, cancel).await
}

/// 在不可变会话令牌与单仓写队列约束下删除本地远端配置（12D.1：仅删本地配置与追踪引用，绝不触碰远端实体及其他远端）
pub async fn remote_delete_for_session(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: RemoteDeleteRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RemoteMutationResponse, AppError> {
    validate_remote_delete_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "删除远端",
    )?;

    let op_id = request.operation_id.clone();
    let name = request.name.clone();
    let expected_config_fingerprint = request.expected_config_fingerprint.clone();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(op_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let session_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "删除远端已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "删除远端",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let binding = GitRepoBinding::from_write_context(&ctx);
                let detailed =
                    read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await?;
                let Some(target_remote) = detailed.remotes.iter().find(|r| r.entry.name == name)
                else {
                    return Err(
                        AppError::invalid_input(format!("待删除的远端 '{name}' 不存在"))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "remote_not_found",
                                "remoteName": name,
                            })),
                    );
                };

                // W4A-R1-P1-01：配置与影响范围指纹强校验
                verify_remote_config_fingerprint(
                    &ctx,
                    &name,
                    &target_remote.entry.config_fingerprint,
                    &expected_config_fingerprint,
                )?;

                // W4A-R2-P1-01：校验全部远端配置项与分支关联仅来自仓库主 `.git/config`，防止外部/include 残留旧远端
                verify_remote_config_local_only_for_rename_or_delete(
                    &ctx,
                    &detailed,
                    target_remote,
                    None,
                )?;

                // W4A-R1-P1-02 / W4A-R4-P0-01：嵌套远端命名空间与自定义跨远端映射强拦截 + 写前采集真实追踪引用集合（兼容 files 与 reftable）
                let (before_direct_refs, before_symrefs) =
                    read_remote_tracking_refs_in_write_lock(&runner, &ctx, &extra_envs).await?;
                verify_remote_namespace_isolated_for_rename_or_delete(
                    &runner,
                    &ctx,
                    &detailed,
                    &name,
                    None,
                    &before_direct_refs,
                    &before_symrefs,
                    &extra_envs,
                )
                .await?;

                let affected_upstream = target_remote.entry.upstream_local_branches.clone();
                let args = [
                    OsString::from("remote"),
                    OsString::from("remove"),
                    OsString::from("--"),
                    OsString::from(&name),
                ];
                let (diag, _) = run_local_remote_write_git_guarded(
                    handle_ref,
                    session_token,
                    &runner,
                    &ctx,
                    &args,
                    &extra_envs,
                    "git remote remove",
                    "remote_delete",
                    false,
                )
                .await?;

                // W4A-R1-P1-02 & P1-07：通过写前后真实引用差异计算被删除的 tracking branches，复读失败绝不误报或丢弃成功结论
                let mut meta_errs: Vec<String> = Vec::new();
                let removed_tracking: Vec<String> =
                    match read_remote_tracking_refs_in_write_lock(&runner, &ctx, &extra_envs).await
                    {
                        Ok((after_direct_refs, _)) => before_direct_refs
                            .difference(&after_direct_refs)
                            .cloned()
                            .collect::<BTreeSet<String>>()
                            .into_iter()
                            .collect(),
                        Err(err) => {
                            meta_errs.push(format!(
                                "写后复读远端追踪引用差异失败：{}",
                                sanitize_diagnostic(&err.message)
                            ));
                            Vec::new()
                        }
                    };

                // W4A-R2-P1-01：写后核验目标远端已彻底消失（防外部配置层残留导致错误报告删除成功）
                let (after_remotes, remotes_err) =
                    read_post_write_remotes_nonfatal(&runner, &binding, "删除远端").await;
                if remotes_err.is_none() && after_remotes.iter().any(|r| r.name == name) {
                    return Err(AppError::git_error(
                        format!(
                            "删除远端 '{name}' 后置条件核验失败：该远端在仓库有效配置中仍然存在（可能由外部/include 配置文件重新注入），请核对配置文件"
                        ),
                        None,
                        None,
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_delete_postcondition_failed",
                        "remoteName": name,
                        "remoteStillPresent": true,
                        "autoRetryAllowed": false,
                    })));
                }
                if let Some(e) = remotes_err {
                    meta_errs.push(e);
                }
                let meta_err = (!meta_errs.is_empty()).then(|| meta_errs.join("；"));
                let diag_opt = (!diag.is_empty()).then_some(diag);

                Ok((
                    name,
                    removed_tracking,
                    affected_upstream,
                    after_remotes,
                    diag_opt,
                    meta_err,
                ))
            },
            move |(
                deleted_name,
                removed_tracking,
                affected_upstream,
                remotes,
                diag_opt,
                meta_err,
            ),
                  snapshot,
                  rescan_err| async move {
                finalize_remote_mutation_response(
                    handle,
                    &session_for_post,
                    op_id,
                    "remote_delete",
                    "删除远端",
                    deleted_name,
                    None,
                    removed_tracking,
                    affected_upstream,
                    remotes,
                    diag_opt,
                    meta_err,
                    snapshot,
                    rescan_err,
                )
            },
        )
        .await?;

    Ok(outcome.value)
}
