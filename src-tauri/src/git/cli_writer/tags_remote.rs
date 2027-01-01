//! Tags 远端推送与删除写操作（12E.1 / Q12，对应 c09）：
//! - `tag_push`：绑定唯一实际推送端点（拒绝多 pushurl）、绑定完整 `expectedTags` 对象 OID 快照集合（绝不用通配符漂移）、
//!   按 `<oid>^{<type>}:refs/tags/<name>` 精确推送、拦截危险回写 fetch refspec（W4A-R1-P0-02）、
//!   流式逐行 porcelain 对账（缺失/截断/重复/异常标 `Unknown` 并远端核实，W4A-R1-P1-09）与在途取消/会话切换对账（W4A-R1-P1-10）；
//! - `tag_delete_remote`：绑定唯一实际推送端点与已确认远端标签对象 OID（W4A-R1-P0-03）、拦截跨侧删除本地标签的 fetch refspec（W4A-R1-P0-02）、
//!   写前 `ls-remote` 核对 + `--force-with-lease=refs/tags/<name>:<expected_remote_oid>` + `:refs/tags/<name>` 条件删除（绝不无条件重试、绝不误删同名分支）。

use super::clone_registry::lock_std_mutex;
use super::commit_oid::assemble_sanitized_hook_failure_detail;
use super::sync_command::build_sync_git_command;
use super::sync_error::{
    assemble_sync_diagnostic_output, classify_sync_error, trace2_pre_push_hook_failed,
};
#[cfg(test)]
use super::sync_exec::SyncExecTerminationFault;
use super::sync_exec::{run_sync_git_command_with_options, SyncExecOptions};
use super::sync_force_push_guard::{
    ensure_git_version_supports_config_count, ensure_remote_mirror_disabled_with_git_bool,
    verify_configured_remote_and_unique_push_url,
};
#[cfg(test)]
use super::sync_force_push_target::build_force_push_config_overrides;
use super::sync_force_push_target::{
    build_force_push_config_overrides_with_strategy, capture_effective_config_lock_snapshot,
    probe_git_version_in_write_lock, select_push_url_lock_strategy,
    verify_effective_locked_push_url_with_overrides,
    verify_locked_push_url_safe_against_alias_and_rewrite, ForcePushConfigOverrides,
};
use super::sync_force_push_tracking::verify_tracking_ref_no_os_symlink_sync;
use super::sync_progress::SyncFrameEmitter;
use super::sync_registry::{CancelBridgeGuard, SyncSessionRegistrationGuard, SyncTerminalOutcome};
use super::sync_response::finalize_sync_error;
use super::tags_porcelain::{
    evaluate_tag_delete_remote_porcelain, reconcile_tag_push_porcelain,
    TagDeleteRemotePorcelainVerdict, TagPorcelainStreamParser,
};
use super::tags_remote_guard::{
    append_reconcile_hint_to_reason, assemble_tag_sync_post_publish_in_write_lock,
    build_dry_run_tag_push_fixed_args, classify_remote_tag_reconcile_observation,
    estimate_git_command_base_utf16_len, format_remote_tag_reconcile_hint,
    partition_strings_by_command_line_budget, read_remote_tags_with_peeled_via_ls_remote_readonly,
    reconcile_in_flight_tag_sync_interruption, verify_batch_tag_push_targets_via_dry_run_porcelain,
    verify_remote_fetch_refspecs_safe_for_tag_sync, verify_remote_tag_object_oid_matches_expected,
    verify_remote_tag_push_targets_unambiguous_readonly,
    verify_tag_tracking_ref_exclusive_symref_chain_with_git, RemoteTagReconcileObservation,
    SAFE_GIT_COMMAND_LINE_BUDGET_UTF16,
};
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, ensure_active_wave3a_session, expected_repo_oid_len,
    merge_sanitized_error_details, read_direct_tag_oids_no_deref_map_readonly,
    verify_handle_live_identity_async, verify_handle_live_identity_sync, DirectRefOidState,
};
use super::write_support::{
    build_readonly_aux_git_command, check_cancelled, ensure_no_external_index_lock,
    merge_git_env_overrides, path_for_git_env, verify_request_repo_id,
};
use super::{AUX_GIT_TIMEOUT, SYNC_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::is_unwritable_non_utf8_tag_identity;
use crate::ipc::{
    sanitize_diagnostic, validate_tag_delete_remote_request, validate_tag_push_request, AppError,
    SyncAuthMode, SyncStreamFrame, TagDeleteRemoteRequest, TagDeleteRemoteResponse, TagPushMode,
    TagPushRefResult, TagPushRefStatus, TagPushRequest, TagPushResponse,
};
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

/// 异常 porcelain 回执触发远端只读核实的超时上限（3 秒）
const ANOMALY_REMOTE_VERIFY_TIMEOUT: Duration = Duration::from_secs(3);

/// 测试专用确定性窗口钩子（用于复现会话切换、取消、远端竞态修改、进程终止未确认、Git 2.40–2.45 兼容与分批推送窗口）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TagRemoteSyncTestHooks {
    pub after_remote_verify_before_push: Option<Box<dyn FnOnce() + Send>>,
    pub before_post_publish_refs: Option<Box<dyn FnOnce() + Send>>,
    pub termination_fault: Option<SyncExecTerminationFault>,
    pub simulated_git_version: Option<(u32, u32)>,
    pub command_line_budget_override: Option<usize>,
    pub after_first_batch_before_second: Option<Box<dyn FnOnce() + Send>>,
    pub inject_reconcile_probe_error: Option<String>,
}

#[cfg(not(test))]
#[derive(Default)]
struct TagRemoteSyncTestHooks {}

/// 当分批推送的前序批次已执行、后续批次在启动前或 Hook 阶段中止时，
/// 对前序已启动目标执行有界只读远端核验并将逐项结果与未启动目标完整合并进错误详情（W4A-R1-P1-10 / W4A-R2-P1-04）
#[allow(clippy::too_many_arguments)]
async fn attach_prior_batches_reconcile_to_error(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    mut err: AppError,
    locked_push_url: &str,
    started_targets: &BTreeMap<String, (String, String)>,
    prior_completed_results: &[TagPushRefResult],
    not_started_targets: &BTreeMap<String, (String, String)>,
    extra_envs: &[(OsString, OsString)],
    budget_override: Option<usize>,
    #[cfg(test)] inject_probe_error: Option<String>,
) -> AppError {
    let target_refs: Vec<String> = started_targets.keys().cloned().collect();
    #[cfg(test)]
    let probe_res = if let Some(msg) = inject_probe_error {
        Err(AppError::io_error(msg))
    } else {
        read_remote_tags_with_peeled_via_ls_remote_readonly(
            runner,
            ctx,
            locked_push_url,
            &target_refs,
            SyncAuthMode::NonInteractive,
            None,
            ANOMALY_REMOTE_VERIFY_TIMEOUT,
            extra_envs,
            budget_override,
        )
        .await
    };
    #[cfg(not(test))]
    let probe_res = read_remote_tags_with_peeled_via_ls_remote_readonly(
        runner,
        ctx,
        locked_push_url,
        &target_refs,
        SyncAuthMode::NonInteractive,
        None,
        ANOMALY_REMOTE_VERIFY_TIMEOUT,
        extra_envs,
        budget_override,
    )
    .await;

    let (remote_probe_succeeded, observed_map, probe_err_msg) = match probe_res {
        Ok(map) => (
            true,
            Some(
                map.into_iter()
                    .map(|(k, (direct, _))| (k, direct))
                    .collect::<BTreeMap<String, String>>(),
            ),
            None,
        ),
        Err(e) => (false, None, Some(sanitize_diagnostic(&e.message))),
    };

    let mut porcelain_by_ref: BTreeMap<String, TagPushRefResult> = BTreeMap::new();
    for item in prior_completed_results {
        porcelain_by_ref
            .entry(item.remote_ref.clone())
            .or_insert_with(|| item.clone());
    }

    let mut reconciled_targets =
        Vec::with_capacity(started_targets.len().saturating_add(not_started_targets.len()));
    for (remote_ref, (tag_name, expected_oid)) in started_targets {
        let porcelain_status = porcelain_by_ref
            .get(remote_ref)
            .map(|r| format!("{:?}", r.status));
        let observed_oid = observed_map
            .as_ref()
            .and_then(|m| m.get(remote_ref))
            .cloned();
        let outcome_status = if !remote_probe_succeeded {
            if porcelain_status.is_some() {
                "porcelain_received_remote_unprobed"
            } else {
                "unknown"
            }
        } else {
            match observed_oid.as_deref() {
                Some(obs) if obs.eq_ignore_ascii_case(expected_oid) => {
                    "observed_present_matching_expected_oid"
                }
                Some(_) => "observed_present_different_oid",
                None => "observed_absent_on_remote",
            }
        };
        reconciled_targets.push(serde_json::json!({
            "tagName": tag_name,
            "remoteRef": remote_ref,
            "expectedOid": expected_oid,
            "porcelainStatus": porcelain_status,
            "observedRemoteOid": observed_oid,
            "outcomeStatus": outcome_status,
        }));
    }
    for (remote_ref, (tag_name, expected_oid)) in not_started_targets {
        reconciled_targets.push(serde_json::json!({
            "tagName": tag_name,
            "remoteRef": remote_ref,
            "expectedOid": expected_oid,
            "porcelainStatus": serde_json::Value::Null,
            "observedRemoteOid": serde_json::Value::Null,
            "outcomeStatus": "not_started",
        }));
    }

    let probe_clause = if remote_probe_succeeded {
        "已完成前序批次已确认端点的只读远端对账"
    } else {
        "前序批次远端只读对账失败、最终状态需手动核实"
    };
    err.message = sanitize_diagnostic(&format!(
        "{}（前序批次已收到 {} 条逐项回执，剩余 {} 个标签未启动；{}，禁止自动重试）",
        err.message.trim(),
        prior_completed_results.len(),
        not_started_targets.len(),
        probe_clause,
    ));
    err.retryable = false;

    let mut extra = serde_json::Map::new();
    extra.insert(
        "clientProcessState".to_string(),
        serde_json::Value::String("prior_batches_completed_next_not_started".to_string()),
    );
    extra.insert("processSpawned".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "remoteWritePossible".to_string(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert(
        "remoteProbeSucceeded".to_string(),
        serde_json::Value::Bool(remote_probe_succeeded),
    );
    if let Some(p_err) = probe_err_msg {
        extra.insert(
            "remoteProbeError".to_string(),
            serde_json::Value::String(p_err),
        );
    }
    extra.insert(
        "partialRefResults".to_string(),
        serde_json::json!(prior_completed_results),
    );
    extra.insert(
        "reconciledRemoteTargets".to_string(),
        serde_json::Value::Array(reconciled_targets),
    );
    err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
    err
}

/// 构造严格安全的标签推送/远端条件删除 Git 参数（基于已验证的 `ForcePushConfigOverrides` 锁定唯一推送端点，禁用 mirror/followTags/recurseSubmodules）
pub(super) fn build_safe_tag_sync_git_args_with_overrides(
    remote: &str,
    refspecs: &[String],
    delete_lease: Option<(&str, &str)>,
    config_overrides: &ForcePushConfigOverrides,
) -> Result<Vec<OsString>, AppError> {
    if refspecs.is_empty() {
        return Err(AppError::invalid_input("标签同步 refspec 列表不能为空"));
    }
    for refspec in refspecs {
        if refspec.starts_with('+') || refspec.starts_with('-') {
            return Err(AppError::invalid_input(format!(
                "标签推送 refspec 不得以 '+' 或 '-' 开头：'{refspec}'"
            )));
        }
    }
    let mut args = Vec::with_capacity(config_overrides.cli_config_args.len() + 8 + refspecs.len());
    args.extend(config_overrides.cli_config_args.iter().cloned());
    args.push(OsString::from("push"));
    args.push(OsString::from("--no-follow-tags"));
    args.push(OsString::from("--no-recurse-submodules"));
    args.push(OsString::from("--porcelain"));
    args.push(OsString::from("--progress"));
    if let Some((canonical_ref, expected_oid)) = delete_lease {
        args.push(OsString::from(format!(
            "--force-with-lease={canonical_ref}:{expected_oid}"
        )));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(remote));
    for refspec in refspecs {
        args.push(OsString::from(refspec));
    }
    Ok(args)
}

/// 兼容既有单元测试的标签推送安全参数构造便捷辅助（内部委托 `build_safe_tag_sync_git_args_with_overrides`）
#[cfg(test)]
pub(crate) fn build_safe_tag_push_git_args(
    remote: &str,
    refspec: &str,
) -> Result<Vec<OsString>, AppError> {
    let overrides = build_force_push_config_overrides(remote, "https://example.invalid/r.git", false);
    build_safe_tag_sync_git_args_with_overrides(remote, &[refspec.to_string()], None, &overrides)
}

/// 写锁内基于原始字节读取的本地直接标签集合（严禁 `from_utf8_lossy` 混淆非 UTF-8 标签名与合法 `U+FFFD` 标签名，W4A-R5-P1-02）
struct LocalTagsRawSnapshot {
    /// `refs/tags/` 之后的标签短名原始字节 -> `(object_oid_lower, object_type_lower)`
    direct_tags_by_raw_short_name: BTreeMap<Vec<u8>, (String, String)>,
    /// 非 UTF-8 直接标签短名原始字节列表（当前 IPC 无法无损表达，写前用于精确拒绝）
    non_utf8_direct_tag_raw_names: Vec<Vec<u8>>,
}

/// 写锁内单次读取当前仓库全部本地直接 `refs/tags/*` 的原始字节映射（禁止将符号引用解引用视作直接标签，严禁有损转换引用名，W4A-R5-P1-02）
async fn read_local_tags_oid_and_type_map_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<LocalTagsRawSnapshot, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("for-each-ref"),
        OsString::from("--sort=refname"),
        OsString::from("--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)"),
        OsString::from("refs/tags"),
    ];
    let mut cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("LC_ALL", "C");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取本地标签快照集合已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            "读取本地标签快照集合失败",
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }

    let mut direct_tags_by_raw_short_name = BTreeMap::new();
    let mut non_utf8_direct_tag_raw_names = Vec::new();
    for raw_line in out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut cols = line.splitn(4, |&b| b == 0);
        let (Some(ref_b), Some(oid_b), Some(type_b), Some(sym_b)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let sym_raw = sym_b.strip_suffix(b"\r").unwrap_or(sym_b);
        if !sym_raw.is_empty() {
            continue;
        }
        let Some(short_raw) = ref_b.strip_prefix(b"refs/tags/") else {
            continue;
        };
        let oid = String::from_utf8_lossy(oid_b).trim().to_ascii_lowercase();
        let obj_type = String::from_utf8_lossy(type_b).trim().to_ascii_lowercase();
        if !short_raw.is_empty() && !oid.is_empty() && !obj_type.is_empty() {
            if std::str::from_utf8(short_raw).is_err() {
                non_utf8_direct_tag_raw_names.push(short_raw.to_vec());
            }
            direct_tags_by_raw_short_name.insert(short_raw.to_vec(), (oid, obj_type));
        }
    }
    Ok(LocalTagsRawSnapshot {
        direct_tags_by_raw_short_name,
        non_utf8_direct_tag_raw_names,
    })
}

/// 推送单个指定标签或全部本地标签到指定远端（便捷入口）
pub async fn tag_push<F>(
    handle: &RepoHandle,
    request: TagPushRequest,
    on_frame: F,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    tag_push_for_session_with_env(handle, &session_token, request, on_frame, &[], None).await
}

/// 支持注入受控测试环境变量与外部取消令牌的标签推送入口
pub async fn tag_push_with_env<F>(
    handle: &RepoHandle,
    request: TagPushRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    tag_push_for_session_with_env(
        handle,
        &session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
    )
    .await
}

/// 测试专用入口：支持在 `tag_push` 关键窗口注入钩子
#[cfg(test)]
pub(crate) async fn tag_push_for_session_with_hooks<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagPushRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: TagRemoteSyncTestHooks,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    tag_push_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        hooks,
    )
    .await
}

/// 在不可变会话令牌与单仓同步写队列约束下执行标签推送（12E.1 / c09 / Q12）
pub async fn tag_push_for_session_with_env<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagPushRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    tag_push_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        TagRemoteSyncTestHooks::default(),
    )
    .await
}

/// 查找标签推送请求中是否携带非 UTF-8 不可写列表占位身份（W4A-R5-P1-02）
fn find_unwritable_non_utf8_tag_in_push_request(req: &TagPushRequest) -> Option<&str> {
    if let TagPushMode::Single { tag_name } = &req.mode {
        if is_unwritable_non_utf8_tag_identity(tag_name) {
            return Some(tag_name.as_str());
        }
    }
    req.expected_tags
        .iter()
        .map(|item| item.tag_name.as_str())
        .find(|name| is_unwritable_non_utf8_tag_identity(name))
}

async fn tag_push_internal<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagPushRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: TagRemoteSyncTestHooks,
) -> Result<TagPushResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    if let Err(err) = validate_tag_push_request(&request) {
        if let Some(unwritable_tag) = find_unwritable_non_utf8_tag_in_push_request(&request) {
            if err.message.contains("tagName") {
                return Err(AppError::invalid_input(format!(
                    "标签 '{unwritable_tag}' 对应的实际本地引用名包含非 UTF-8 原始字节，属于列表只读不可写标识，当前协议无法无损表达，已拒绝推送"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "non_utf8_tag_name_not_supported",
                    "tagName": unwritable_tag,
                })));
            }
        }
        return Err(err);
    }
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "推送标签",
    )?;

    let operation_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let remote_name = request.remote_name.clone();
    let expected_push_url = request.expected_push_url.clone();
    let mode = request.mode.clone();
    let expected_tags_req = request.expected_tags.clone();
    let auth_mode = request.auth_mode;
    let expected_state_version = request.expected_state_version;
    let extra_envs_owned = merge_git_env_overrides(handle.git_env_overrides(), extra_envs);

    let (mut session_guard, reg_cancel, pre_cancelled) = SyncSessionRegistrationGuard::register(
        &operation_id,
        &repo_id,
        session_token.session_generation(),
        cancel,
    )?;
    let mut bridge_guard = CancelBridgeGuard::link(
        cancel,
        Some(session_token),
        &reg_cancel,
        session_guard.bridge_disarmed_flag(),
    );
    let emitter = Arc::new(SyncFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || reg_cancel.is_cancelled() {
        let (cur_state, cur_index) = handle.current_versions();
        let err = AppError::cancelled(
            Some(operation_id),
            "标签推送在执行前已取消",
            Some(cur_state),
            Some(cur_index),
        )
        .with_sanitized_details(serde_json::json!({
            "clientProcessState": "not_started",
            "processSpawned": false,
            "remoteWritePossible": false,
            "autoRetryAllowed": false,
            "partialRefResults": [],
        }));
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    let progress_msg = match &mode {
        TagPushMode::Single { tag_name } => {
            format!("正在推送标签 '{tag_name}' 到远端 '{remote_name}'")
        }
        TagPushMode::All => format!(
            "正在推送已确认的 {} 个本地标签到远端 '{remote_name}'",
            expected_tags_req.len()
        ),
    };
    emitter.emit_progress("Pushing", None, Some(progress_msg));

    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), None);
    let emitter_for_write = Arc::clone(&emitter);
    let emitter_for_post = Arc::clone(&emitter);
    let reg_cancel_for_write = reg_cancel.clone();
    let finalizer_for_write = session_guard.finalizer();
    let finalizer_for_post = session_guard.finalizer();
    let op_id_for_post = operation_id.clone();
    let remote_name_for_post = remote_name.clone();
    let session_token_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let hook_after_verify = hooks.after_remote_verify_before_push;
    #[cfg(test)]
    let hook_before_post_refs = hooks.before_post_publish_refs;
    #[cfg(test)]
    let mut termination_fault_hook = hooks.termination_fault;
    #[cfg(test)]
    let simulated_git_version_hook = hooks.simulated_git_version;
    #[cfg(test)]
    let command_line_budget_override_hook = hooks.command_line_budget_override;
    #[cfg(test)]
    let mut hook_after_first_batch = hooks.after_first_batch_before_second;
    #[cfg(test)]
    let mut inject_reconcile_probe_error_hook = hooks.inject_reconcile_probe_error;
    #[cfg(not(test))]
    let _ = hooks;

    let write_res = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            Some(&reg_cancel),
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "标签推送已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "推送标签",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let repo_oid_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
                for item in &expected_tags_req {
                    if item.object_oid.len() != repo_oid_len {
                        return Err(AppError::invalid_input(format!(
                            "标签 '{}' 的 expectedObjectOid 哈希长度与仓库对象格式不匹配（要求 {repo_oid_len} 位）",
                            item.tag_name
                        )));
                    }
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());

                // 1. 采集全源配置锁并严格核验唯一推送端点（拒绝多 pushurl、地址漂移与 URL 二次重写，W4A-R1-P0-03）
                let config_lock =
                    capture_effective_config_lock_snapshot(&runner, &ctx, &extra_envs_owned)
                        .await?;
                let verified_push_url = verify_configured_remote_and_unique_push_url(
                    &runner,
                    &ctx,
                    &remote_name,
                    &expected_push_url,
                    &extra_envs_owned,
                )
                .await?;
                verify_locked_push_url_safe_against_alias_and_rewrite(
                    &remote_name,
                    &verified_push_url,
                    &config_lock,
                )?;
                if remote_name.contains('=') {
                    ensure_git_version_supports_config_count(
                        &runner,
                        &ctx,
                        &remote_name,
                        &extra_envs_owned,
                    )
                    .await?;
                    ensure_remote_mirror_disabled_with_git_bool(
                        &runner,
                        &ctx,
                        &remote_name,
                        &extra_envs_owned,
                    )
                    .await?;
                }

                // 2. W4A-R1-P1-08 / W4A-R5-P1-02：按原始字节核对本地标签完整快照集合并构造不可变 `<oid>^{<type>}:refs/tags/<name>` 精确 refspec（绝不用通配符，绝不将非 UTF-8 标签名有损改名推送！）
                let local_tags_snapshot =
                    read_local_tags_oid_and_type_map_in_write_lock(&runner, &ctx, &extra_envs_owned)
                        .await?;
                let mut expected_targets: BTreeMap<String, (String, String, String)> =
                    BTreeMap::new();
                let mut expected_targets_for_reconcile: BTreeMap<String, (String, String)> =
                    BTreeMap::new();

                match &mode {
                    TagPushMode::Single { tag_name } => {
                        let expected_item = &expected_tags_req[0];
                        let expected_oid_l = expected_item.object_oid.to_ascii_lowercase();
                        let Some((actual_oid, actual_type)) = local_tags_snapshot
                            .direct_tags_by_raw_short_name
                            .get(tag_name.as_bytes())
                        else {
                            let collides_non_utf8 = local_tags_snapshot
                                .non_utf8_direct_tag_raw_names
                                .iter()
                                .any(|raw| String::from_utf8_lossy(raw).as_ref() == tag_name.as_str());
                            if collides_non_utf8 {
                                return Err(AppError::invalid_input(format!(
                                    "本地标签 '{tag_name}' 对应的实际引用名包含非 UTF-8 原始字节，当前协议无法无损表达该标签名，已拒绝推送以防误推送成其他标签"
                                ))
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "non_utf8_tag_name_not_supported",
                                    "tagName": tag_name,
                                })));
                            }
                            return Err(AppError::invalid_input(format!(
                                "本地标签 '{tag_name}' 不存在，无法推送"
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "tag_not_found",
                                "tagName": tag_name,
                            })));
                        };
                        if actual_oid != &expected_oid_l {
                            return Err(AppError::stale_state(
                                format!(
                                    "本地标签 '{tag_name}' 的对象 OID 在确认后已漂移（预期 {expected_oid_l}，实际 {actual_oid}），已拒绝推送"
                                ),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "tag_object_oid_drifted",
                                "tagName": tag_name,
                                "expectedObjectOid": expected_oid_l,
                                "actualObjectOid": actual_oid,
                            })));
                        }
                        let full_ref = format!("refs/tags/{tag_name}");
                        expected_targets.insert(
                            full_ref.clone(),
                            (tag_name.clone(), expected_oid_l.clone(), actual_type.clone()),
                        );
                        expected_targets_for_reconcile
                            .insert(full_ref, (tag_name.clone(), expected_oid_l));
                    }
                    TagPushMode::All => {
                        if local_tags_snapshot.direct_tags_by_raw_short_name.is_empty() {
                            return Err(AppError::invalid_input(
                                "当前仓库没有任何本地标签可供推送",
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "no_local_tags_to_push",
                            })));
                        }
                        if !local_tags_snapshot.non_utf8_direct_tag_raw_names.is_empty() {
                            return Err(AppError::invalid_input(format!(
                                "当前仓库存在 {} 个包含非 UTF-8 原始字节的本地标签名，当前协议无法无损表达，已拒绝全量标签推送以防有损改名或遗漏",
                                local_tags_snapshot.non_utf8_direct_tag_raw_names.len()
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "non_utf8_tag_name_not_supported",
                                "nonUtf8TagCount": local_tags_snapshot.non_utf8_direct_tag_raw_names.len(),
                            })));
                        }
                        // 全集精确原始字节比对：本地多出未确认的新标签、少了已确认标签或任一 OID 变化均返回 StaleState
                        let mut expected_by_raw_name: BTreeMap<Vec<u8>, String> = BTreeMap::new();
                        for item in &expected_tags_req {
                            expected_by_raw_name.insert(
                                item.tag_name.as_bytes().to_vec(),
                                item.object_oid.to_ascii_lowercase(),
                            );
                        }
                        let actual_by_raw_name: BTreeMap<Vec<u8>, String> = local_tags_snapshot
                            .direct_tags_by_raw_short_name
                            .iter()
                            .map(|(k, (oid, _))| (k.clone(), oid.clone()))
                            .collect();
                        if expected_by_raw_name != actual_by_raw_name {
                            return Err(AppError::stale_state(
                                "本地标签集合或指向对象在确认后已发生变化（可能新增、删除或重打了标签），已拒绝执行全量标签推送，请刷新后重新确认",
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "local_tags_snapshot_drifted",
                                "expectedTagCount": expected_by_raw_name.len(),
                                "actualTagCount": actual_by_raw_name.len(),
                            })));
                        }
                        for (raw_name, (oid, obj_type)) in
                            &local_tags_snapshot.direct_tags_by_raw_short_name
                        {
                            let tag_name = std::str::from_utf8(raw_name).map_err(|_| {
                                AppError::invalid_input(
                                    "本地标签名包含非 UTF-8 原始字节，当前协议无法无损表达，已拒绝推送",
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "non_utf8_tag_name_not_supported",
                                }))
                            })?;
                            let full_ref = format!("refs/tags/{tag_name}");
                            expected_targets.insert(
                                full_ref.clone(),
                                (tag_name.to_string(), oid.clone(), obj_type.clone()),
                            );
                            expected_targets_for_reconcile
                                .insert(full_ref, (tag_name.to_string(), oid.clone()));
                        }
                    }
                }

                // 3. W4A-R1-P0-02 / W4A-R2-P1-02：校验远端 fetch refspec 绝不会因本次推送自动回写本地标签、本地分支或其他远端的本地追踪引用
                let canonical_tag_refs: Vec<String> = expected_targets.keys().cloned().collect();
                let safe_tracking_targets = verify_remote_fetch_refspecs_safe_for_tag_sync(
                    &runner,
                    &ctx,
                    &remote_name,
                    &canonical_tag_refs,
                    &extra_envs_owned,
                )
                .await?;

                // 4. W4A-R2-P1-03：按实际 Git 版本选择兼容 Git 2.40–2.45 与 Git 2.46+ 的唯一推送端点锁定策略并同参实证
                #[cfg(test)]
                let git_version = match simulated_git_version_hook {
                    Some(v) => Some(v),
                    None => probe_git_version_in_write_lock(&runner, &ctx, &extra_envs_owned)
                        .await?,
                };
                #[cfg(not(test))]
                let git_version =
                    probe_git_version_in_write_lock(&runner, &ctx, &extra_envs_owned).await?;
                let has_explicit_pushurl = config_lock
                    .remotes_with_pushurl
                    .contains(&remote_name);
                let lock_strategy =
                    select_push_url_lock_strategy(git_version, has_explicit_pushurl);
                let config_overrides = build_force_push_config_overrides_with_strategy(
                    &remote_name,
                    &verified_push_url,
                    lock_strategy,
                );
                verify_effective_locked_push_url_with_overrides(
                    &runner,
                    &ctx,
                    &remote_name,
                    &verified_push_url,
                    &config_overrides,
                    &extra_envs_owned,
                )
                .await?;

                #[cfg(test)]
                let budget_override = command_line_budget_override_hook;
                #[cfg(not(test))]
                let budget_override: Option<usize> = None;

                // 4.5. W4A-R5-P0-01：在已锁定推送端点上按批次只读查询全部可能匹配的目标与候选引用，
                //      防止远端存在 `refs/heads/refs/tags/<name>` 等候选引用时 `<oid>^{commit}:refs/tags/<name>` 意外快进远端分支
                verify_remote_tag_push_targets_unambiguous_readonly(
                    &runner,
                    &ctx,
                    &remote_name,
                    &verified_push_url,
                    &canonical_tag_refs,
                    auth_mode,
                    ctx.cancel.as_ref(),
                    AUX_GIT_TIMEOUT,
                    &extra_envs_owned,
                    budget_override,
                )
                .await?;

                #[cfg(test)]
                if let Some(h) = hook_after_verify {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!("执行 tag_push 测试钩子失败: {err}"))
                    })?;
                }

                // 5. W4A-R2-P1-04：按平台命令行长度预算将已冻结 `<oid>^{<type>}:refs/tags/<name>` 切分为确定性批次，
                //    绝不突破 Windows 32,767 字符上限，也绝不退回不受确认集合约束的通配符推送
                type FrozenTagPushItem = (String, String, String, String, String);
                let ordered_items: Vec<FrozenTagPushItem> = expected_targets
                    .iter()
                    .map(|(full_ref, (name, oid, obj_type))| {
                        (
                            full_ref.clone(),
                            name.clone(),
                            oid.clone(),
                            obj_type.clone(),
                            format!("{oid}^{{{obj_type}}}:{full_ref}"),
                        )
                    })
                    .collect();
                let all_refspec_strings: Vec<String> = ordered_items
                    .iter()
                    .map(|(_, _, _, _, spec)| spec.clone())
                    .collect();

                let mut base_fixed_args =
                    Vec::with_capacity(config_overrides.cli_config_args.len() + 7);
                base_fixed_args.extend(config_overrides.cli_config_args.iter().cloned());
                base_fixed_args.push(OsString::from("push"));
                base_fixed_args.push(OsString::from("--no-follow-tags"));
                base_fixed_args.push(OsString::from("--no-recurse-submodules"));
                base_fixed_args.push(OsString::from("--porcelain"));
                base_fixed_args.push(OsString::from("--progress"));
                base_fixed_args.push(OsString::from("--"));
                base_fixed_args.push(OsString::from(&remote_name));

                let dry_run_fixed_args =
                    build_dry_run_tag_push_fixed_args(&remote_name, &config_overrides);
                let base_utf16_len = estimate_git_command_base_utf16_len(&base_fixed_args)
                    .max(estimate_git_command_base_utf16_len(&dry_run_fixed_args));
                #[cfg(test)]
                let effective_budget =
                    budget_override.unwrap_or(SAFE_GIT_COMMAND_LINE_BUDGET_UTF16);
                #[cfg(not(test))]
                let effective_budget = SAFE_GIT_COMMAND_LINE_BUDGET_UTF16;
                let refspec_batches = partition_strings_by_command_line_budget(
                    &all_refspec_strings,
                    base_utf16_len,
                    effective_budget,
                )?;

                let mut item_batches: Vec<Vec<FrozenTagPushItem>> =
                    Vec::with_capacity(refspec_batches.len());
                let mut offset = 0usize;
                for batch in &refspec_batches {
                    let next_offset = offset + batch.len();
                    item_batches.push(ordered_items[offset..next_offset].to_vec());
                    offset = next_offset;
                }

                let mut accumulated_ref_results: Vec<TagPushRefResult> =
                    Vec::with_capacity(ordered_items.len());
                let mut started_targets: BTreeMap<String, (String, String)> = BTreeMap::new();
                let mut all_succeeded = true;
                let mut has_rejected = false;
                let mut has_unknown = false;
                let mut needs_remote_verification = false;
                let mut anomaly_notes: Vec<String> = Vec::new();
                let mut diag_parts: Vec<String> = Vec::new();

                for (batch_idx, batch_items) in item_batches.iter().enumerate() {
                    #[cfg(test)]
                    if batch_idx == 1 {
                        if let Some(h) = hook_after_first_batch.take() {
                            tokio::task::spawn_blocking(h).await.map_err(|err| {
                                AppError::internal_error(format!(
                                    "执行 tag_push 批次间测试钩子失败: {err}"
                                ))
                            })?;
                        }
                    }

                    let mut batch_expected_targets: BTreeMap<String, (String, String, String)> =
                        BTreeMap::new();
                    let mut batch_expected_for_reconcile: BTreeMap<String, (String, String)> =
                        BTreeMap::new();
                    let mut batch_refspecs: Vec<String> = Vec::with_capacity(batch_items.len());
                    for (full_ref, name, oid, obj_type, spec) in batch_items {
                        batch_expected_targets.insert(
                            full_ref.clone(),
                            (name.clone(), oid.clone(), obj_type.clone()),
                        );
                        batch_expected_for_reconcile
                            .insert(full_ref.clone(), (name.clone(), oid.clone()));
                        batch_refspecs.push(spec.clone());
                    }

                    let mut remaining_after_current: BTreeMap<String, (String, String)> =
                        BTreeMap::new();
                    for future_batch in item_batches.iter().skip(batch_idx + 1) {
                        for (full_ref, name, oid, _, _) in future_batch {
                            remaining_after_current
                                .insert(full_ref.clone(), (name.clone(), oid.clone()));
                        }
                    }

                    let args = build_safe_tag_sync_git_args_with_overrides(
                        &remote_name,
                        &batch_refspecs,
                        None,
                        &config_overrides,
                    )?;
                    let mut cmd = build_sync_git_command(
                        &runner,
                        &ctx,
                        &args,
                        auth_mode,
                        true,
                        &extra_envs_owned,
                    )?;
                    config_overrides.apply_envs_to_command(&mut cmd);

                    let trace2_guard = tokio::task::spawn_blocking(|| {
                        ExclusiveTempDir::new("turret-tag-push-trace2").ok()
                    })
                    .await
                    .ok()
                    .flatten();
                    let trace2_path = trace2_guard
                        .as_ref()
                        .map(|dir| dir.path().join("trace2.jsonl"));
                    if let Some(t2) = trace2_path.as_ref() {
                        cmd.env("GIT_TRACE2_EVENT", path_for_git_env(t2));
                    }

                    // W4A-R1-P1-09：在 stdout 裁剪前流式逐行解析全部 porcelain 原始字节
                    let porcelain_parser = Arc::new(StdMutex::new(
                        TagPorcelainStreamParser::with_max_records(
                            batch_expected_targets.len().saturating_add(128),
                        ),
                    ));
                    let parser_for_stream = Arc::clone(&porcelain_parser);
                    #[cfg(test)]
                    let batch_termination_fault = if batch_idx == 0 {
                        termination_fault_hook.take()
                    } else {
                        None
                    };

                    // W4A-R4-P0-01 / W4A-R4-P1-01：启动批次推送前经标准只读 Git 复核全部追踪符号引用链与本地直接标签 OID（兼容 files 与 reftable，绝不解引用）
                    let pre_batch_git_check: Result<(), AppError> = async {
                        for tracking_ref in &safe_tracking_targets.mapped_tracking_refs {
                            verify_tag_tracking_ref_exclusive_symref_chain_with_git(
                                &runner,
                                &ctx,
                                tracking_ref,
                                &remote_name,
                                &safe_tracking_targets.other_remote_prefixes,
                                &safe_tracking_targets.other_remote_dst_patterns,
                                &extra_envs_owned,
                            )
                            .await?;
                        }
                        let live_tag_states = read_direct_tag_oids_no_deref_map_readonly(
                            &runner,
                            &ctx,
                            &extra_envs_owned,
                        )
                        .await?;
                        if matches!(mode, TagPushMode::All)
                            && live_tag_states.iter().any(|(raw_ref, state)| {
                                matches!(state, DirectRefOidState::Direct(_))
                                    && std::str::from_utf8(raw_ref).is_err()
                            })
                        {
                            return Err(AppError::invalid_input(
                                "启动全量标签推送前检测到并发新增非 UTF-8 原始字节标签名，当前协议无法无损表达，已中止推送",
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "non_utf8_tag_name_not_supported",
                            })));
                        }
                        for (full_ref, (tag_name, expected_oid)) in &batch_expected_for_reconcile {
                            match live_tag_states.get(full_ref.as_bytes()) {
                                Some(DirectRefOidState::Direct(live_oid))
                                    if live_oid == expected_oid => {}
                                _ => {
                                    return Err(AppError::stale_state(
                                        format!("启动推送前检测到本地标签 '{tag_name}' 已发生并发变更或变为符号引用，已中止推送"),
                                        Some(ctx.operation_id.clone()),
                                        Some(ctx.base_state_version),
                                        Some(ctx.base_index_version),
                                    ));
                                }
                            }
                        }
                        // W4A-R5-P0-01：每个实际推送批次启动前，使用与正式推送完全相同的锁定推送端点覆盖与冻结 refspec
                        // 执行推送侧无写预检（`git push --dry-run --no-verify --porcelain`），核对 Git 解析出的完整目的引用集合；
                        // 无法确认目标或发现目标偏移时拒绝该批次，并复用外层前批只读对账逻辑
                        verify_batch_tag_push_targets_via_dry_run_porcelain(
                            &runner,
                            &ctx,
                            &remote_name,
                            &batch_refspecs,
                            &batch_expected_targets,
                            &config_overrides,
                            auth_mode,
                            ctx.cancel.as_ref(),
                            AUX_GIT_TIMEOUT,
                            &extra_envs_owned,
                        )
                        .await?;
                        Ok(())
                    }
                    .await;
                    if let Err(pre_err) = pre_batch_git_check {
                        if started_targets.is_empty() {
                            return Err(pre_err);
                        }
                        let mut not_started = remaining_after_current;
                        not_started.extend(batch_expected_for_reconcile);
                        let enriched = attach_prior_batches_reconcile_to_error(
                            &runner,
                            &ctx,
                            pre_err,
                            &verified_push_url,
                            &started_targets,
                            &accumulated_ref_results,
                            &not_started,
                            &extra_envs_owned,
                            budget_override,
                            #[cfg(test)]
                            inject_reconcile_probe_error_hook.take(),
                        )
                        .await;
                        return Err(enriched);
                    }

                    let exec_res = run_sync_git_command_with_options(
                        &ctx.env_state,
                        cmd,
                        Arc::clone(&emitter_for_write),
                        auth_mode,
                        &reg_cancel_for_write,
                        SYNC_GIT_TIMEOUT,
                        || {
                            check_cancelled(
                                Some(&reg_cancel_for_write),
                                &ctx.operation_id,
                                "标签推送已取消",
                            )?;
                            verify_handle_live_identity_sync(handle_ref, &ctx)?;
                            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                            config_lock.verify_unchanged_sync(
                                &ctx.operation_id,
                                ctx.base_state_version,
                                ctx.base_index_version,
                            )?;
                            for tracking_ref in &safe_tracking_targets.mapped_tracking_refs {
                                verify_tracking_ref_no_os_symlink_sync(
                                    &ctx.git_dir,
                                    &ctx.common_dir,
                                    tracking_ref,
                                    tracking_ref,
                                    &remote_name,
                                )?;
                            }
                            acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "推送标签")
                        },
                        SyncExecOptions {
                            on_stdout_chunk: Some(Box::new(move |chunk| {
                                lock_std_mutex(&parser_for_stream).push_bytes(chunk);
                            })),
                            #[cfg(test)]
                            termination_fault: batch_termination_fault,
                        },
                    )
                    .await;

                    let exec = match exec_res {
                        Ok(outcome) => outcome,
                        Err(pre_err) => {
                            if started_targets.is_empty() {
                                return Err(pre_err);
                            }
                            let mut not_started = remaining_after_current;
                            not_started.extend(batch_expected_for_reconcile);
                            let enriched = attach_prior_batches_reconcile_to_error(
                                &runner,
                                &ctx,
                                pre_err,
                                &verified_push_url,
                                &started_targets,
                                &accumulated_ref_results,
                                &not_started,
                                &extra_envs_owned,
                                budget_override,
                                #[cfg(test)]
                                inject_reconcile_probe_error_hook.take(),
                            )
                            .await;
                            return Err(enriched);
                        }
                    };
                    let parser_summary = lock_std_mutex(&porcelain_parser).finish();

                    let mut not_started_for_reconcile = remaining_after_current;
                    if exec.spawned {
                        started_targets.extend(batch_expected_for_reconcile);
                    } else {
                        not_started_for_reconcile.extend(batch_expected_for_reconcile);
                    }

                    let raw_stderr = exec.output.stderr_lossy();
                    let raw_stdout = exec.output.stdout_lossy();
                    let batch_diag = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);
                    if !batch_diag.is_empty() {
                        diag_parts.push(batch_diag);
                    }

                    // W4A-R1-P1-10：在途取消、超时或进程树退出未确认 -> 保留前序批次与已解析逐项回执并执行有界远端对账
                    if exec.cleanup_outcome.is_unconfirmed()
                        || exec.output.cancelled
                        || exec.output.timed_out
                    {
                        let err = reconcile_in_flight_tag_sync_interruption(
                            &runner,
                            &ctx,
                            &exec,
                            &parser_summary,
                            &verified_push_url,
                            &started_targets,
                            &accumulated_ref_results,
                            &not_started_for_reconcile,
                            false,
                            &extra_envs_owned,
                            budget_override,
                            #[cfg(test)]
                            inject_reconcile_probe_error_hook.take(),
                        )
                        .await;
                        return Err(err);
                    }

                    // 本地 pre-push Hook 拒绝归类为 HookFailed（若前序批次已写入，则附带对账与禁止自动重试）
                    if !exec.output.success {
                        if let Some(t2) = trace2_path.as_ref() {
                            let raw_t2 = tokio::fs::read(t2).await.unwrap_or_default();
                            if trace2_pre_push_hook_failed(&raw_t2) {
                                let detail = assemble_sanitized_hook_failure_detail(
                                    &raw_stderr,
                                    &raw_stdout,
                                );
                                let msg = match &detail {
                                    Some(d) => format!("本地 pre-push Hook 拒绝了标签推送：{d}"),
                                    None => "本地 pre-push Hook 拒绝了标签推送".to_string(),
                                };
                                let hook_err = AppError::hook_failed(
                                    msg,
                                    exec.output.status_code,
                                    detail,
                                    Some(ctx.operation_id.clone()),
                                    None,
                                    None,
                                );
                                if accumulated_ref_results.is_empty() {
                                    return Err(hook_err);
                                }
                                let enriched = attach_prior_batches_reconcile_to_error(
                                    &runner,
                                    &ctx,
                                    hook_err,
                                    &verified_push_url,
                                    &started_targets,
                                    &accumulated_ref_results,
                                    &not_started_for_reconcile,
                                    &extra_envs_owned,
                                    budget_override,
                                    #[cfg(test)]
                                    inject_reconcile_probe_error_hook.take(),
                                )
                                .await;
                                return Err(enriched);
                            }
                        }
                    }

                    // W4A-R1-P1-10：已启动的进程非零退出且完全没有 porcelain 回执或协议异常（含远端已接受写入后连接中断）->
                    // 统一走有界远端只读对账，保留原始同步错误码与真实远端状态，禁止自动重试
                    if !exec.output.success
                        && !parser_summary.saw_any_record_or_anomaly(exec.stdout_stream_incomplete)
                    {
                        if exec.spawned || !accumulated_ref_results.is_empty() {
                            let err = reconcile_in_flight_tag_sync_interruption(
                                &runner,
                                &ctx,
                                &exec,
                                &parser_summary,
                                &verified_push_url,
                                &started_targets,
                                &accumulated_ref_results,
                                &not_started_for_reconcile,
                                false,
                                &extra_envs_owned,
                                budget_override,
                                #[cfg(test)]
                                inject_reconcile_probe_error_hook.take(),
                            )
                            .await;
                            return Err(err);
                        }
                        return Err(classify_sync_error(
                            &exec,
                            &ctx.git_dir,
                            &ctx.operation_id,
                            "git push tags",
                        ));
                    }

                    // W4A-R1-P1-09：严格集合对账；缺失/重复/异常/截断项标 Unknown，绝不合成成功
                    let reconciled = reconcile_tag_push_porcelain(
                        &parser_summary,
                        &batch_expected_targets,
                        exec.output.success,
                        exec.stdout_stream_incomplete,
                    );
                    accumulated_ref_results.extend(reconciled.ref_results);
                    all_succeeded &= reconciled.all_succeeded;
                    has_rejected |= reconciled.has_rejected;
                    has_unknown |= reconciled.has_unknown;
                    needs_remote_verification |= reconciled.needs_remote_verification;
                    anomaly_notes.extend(reconciled.anomaly_notes);
                }

                let mut diagnostic_output = diag_parts.join("\n");

                // W4A-R1-P1-10：凡存在任意拒绝、未知或协议异常，按已确认唯一推送端点分批只读复查远端实际状态并标注禁止自动重试
                if needs_remote_verification || has_rejected || has_unknown {
                    #[cfg(test)]
                    let probe = if let Some(msg) = inject_reconcile_probe_error_hook.take() {
                        Err(AppError::io_error(msg))
                    } else {
                        read_remote_tags_with_peeled_via_ls_remote_readonly(
                            &runner,
                            &ctx,
                            &verified_push_url,
                            &canonical_tag_refs,
                            SyncAuthMode::NonInteractive,
                            None,
                            ANOMALY_REMOTE_VERIFY_TIMEOUT,
                            &extra_envs_owned,
                            budget_override,
                        )
                        .await
                    };
                    #[cfg(not(test))]
                    let probe = read_remote_tags_with_peeled_via_ls_remote_readonly(
                        &runner,
                        &ctx,
                        &verified_push_url,
                        &canonical_tag_refs,
                        SyncAuthMode::NonInteractive,
                        None,
                        ANOMALY_REMOTE_VERIFY_TIMEOUT,
                        &extra_envs_owned,
                        budget_override,
                    )
                    .await;

                    let reason_summary = if anomaly_notes.is_empty() {
                        "存在部分拒绝或未确认项".to_string()
                    } else {
                        anomaly_notes.join("；")
                    };
                    let verify_summary = match probe {
                        Ok(obs_map) => {
                            let mut drift_or_absent_notes: Vec<String> = Vec::new();
                            // W4A-R1-P1-10：统一对全部目标项（含 Created/Updated/Deleted/UpToDate）执行逐项目标比较，
                            // 保留原始 porcelain 状态与回执，同时明确呈现匹配、缺失或漂移结论，绝不丢弃 post-receive 漂移差异
                            for item in &mut accumulated_ref_results {
                                let expected_oid = expected_targets
                                    .get(&item.remote_ref)
                                    .map(|(_, oid, _)| oid.as_str())
                                    .unwrap_or("");
                                let observed_oid =
                                    obs_map.get(&item.remote_ref).map(|(oid, _)| oid.as_str());
                                let is_deleted_status =
                                    matches!(item.status, TagPushRefStatus::Deleted);
                                let obs = classify_remote_tag_reconcile_observation(
                                    expected_oid,
                                    observed_oid,
                                    is_deleted_status,
                                    None,
                                );
                                match &obs {
                                    RemoteTagReconcileObservation::Drifted {
                                        expected_oid: exp,
                                        observed_oid: actual,
                                    } => {
                                        drift_or_absent_notes.push(format!(
                                            "{} 复查漂移（预期 {}，实际 {}）",
                                            item.remote_ref,
                                            &exp[..exp.len().min(12)],
                                            &actual[..actual.len().min(12)]
                                        ));
                                    }
                                    RemoteTagReconcileObservation::Absent { expected_oid: exp } => {
                                        if matches!(
                                            item.status,
                                            TagPushRefStatus::Created
                                                | TagPushRefStatus::Updated
                                                | TagPushRefStatus::UpToDate
                                        ) {
                                            drift_or_absent_notes.push(format!(
                                                "{} 复查缺失（原回执 {:?}，预期 {}，远端当前不存在）",
                                                item.remote_ref,
                                                item.status,
                                                &exp[..exp.len().min(12)]
                                            ));
                                        }
                                    }
                                    _ => {}
                                }
                                let obs_hint =
                                    format_remote_tag_reconcile_hint(&obs, is_deleted_status, false);
                                item.reason =
                                    append_reconcile_hint_to_reason(item.reason.take(), obs_hint);
                            }
                            if drift_or_absent_notes.is_empty() {
                                format!(
                                    "已对已确认端点完成只读远端对账（{reason_summary}），已逐项核对全部目标标签，禁止自动重试"
                                )
                            } else {
                                format!(
                                    "已对已确认端点完成只读远端对账（{reason_summary}），复查发现远端状态差异：{}，禁止自动重试",
                                    drift_or_absent_notes.join("；")
                                )
                            }
                        }
                        Err(e) => {
                            let clean_err = sanitize_diagnostic(&e.message);
                            let obs = RemoteTagReconcileObservation::Unconfirmed {
                                probe_error: clean_err.clone(),
                            };
                            let fail_hint = format_remote_tag_reconcile_hint(&obs, false, false);
                            for item in &mut accumulated_ref_results {
                                item.reason = append_reconcile_hint_to_reason(
                                    item.reason.take(),
                                    fail_hint.clone(),
                                );
                            }
                            format!(
                                "标签推送存在异常或拒绝（{reason_summary}），且远端只读核实失败：{clean_err}，各标签复查状态未确认且禁止自动重试"
                            )
                        }
                    };
                    if !diagnostic_output.is_empty() {
                        diagnostic_output.push('\n');
                    }
                    diagnostic_output.push_str(&sanitize_diagnostic(&verify_summary));
                }

                finalizer_for_write.mark_finalizing();
                Ok((
                    accumulated_ref_results,
                    all_succeeded,
                    has_rejected,
                    has_unknown,
                    diagnostic_output,
                ))
            },
            move |(ref_results, all_succeeded, has_rejected, has_unknown, diagnostic_output),
                  snapshot,
                  rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                #[cfg(test)]
                if let Some(h) = hook_before_post_refs {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 tag_push before_post_publish_refs 测试钩子失败: {err}"
                        ))
                    })?;
                }
                let (aligned_snapshot, refs, refresh_failed, refresh_error) =
                    assemble_tag_sync_post_publish_in_write_lock(
                        handle,
                        &session_token_for_post,
                        &op_id_for_post,
                        "tag_push",
                        &remote_name_for_post,
                        snapshot,
                        rescan_err,
                        &ref_results,
                        all_succeeded,
                        has_rejected,
                        has_unknown,
                        &diagnostic_output,
                        &emitter_for_post,
                    )
                    .await?;
                let resp = TagPushResponse {
                    operation_id: op_id_for_post,
                    remote_name: remote_name_for_post,
                    snapshot: aligned_snapshot.clone(),
                    refs,
                    ref_results,
                    all_succeeded,
                    has_rejected,
                    has_unknown,
                    diagnostic_output,
                    refresh_failed,
                    refresh_error,
                };
                Ok((resp, aligned_snapshot))
            },
        )
        .await;

    bridge_guard.disarm();
    match write_res {
        Ok(outcome) => {
            session_guard.finish(SyncTerminalOutcome::Completed);
            Ok(outcome.value)
        }
        Err(err) => Err(finalize_sync_error(err, &emitter, &mut session_guard)),
    }
}

/// 删除指定远端上的指定标签（便捷入口）
pub async fn tag_delete_remote<F>(
    handle: &RepoHandle,
    request: TagDeleteRemoteRequest,
    on_frame: F,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    tag_delete_remote_for_session_with_env(handle, &session_token, request, on_frame, &[], None)
        .await
}

/// 支持注入受控测试环境变量与外部取消令牌的远端标签删除入口
pub async fn tag_delete_remote_with_env<F>(
    handle: &RepoHandle,
    request: TagDeleteRemoteRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    tag_delete_remote_for_session_with_env(
        handle,
        &session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
    )
    .await
}

/// 测试专用入口：支持在 `tag_delete_remote` 关键窗口注入钩子
#[cfg(test)]
pub(crate) async fn tag_delete_remote_for_session_with_hooks<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagDeleteRemoteRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: TagRemoteSyncTestHooks,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    tag_delete_remote_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        hooks,
    )
    .await
}

/// 在不可变会话令牌与单仓同步写队列约束下删除指定远端标签（12E.1 / c09 / Q12 / P0-02 / P0-03）
pub async fn tag_delete_remote_for_session_with_env<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagDeleteRemoteRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    tag_delete_remote_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        TagRemoteSyncTestHooks::default(),
    )
    .await
}

async fn tag_delete_remote_internal<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagDeleteRemoteRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: TagRemoteSyncTestHooks,
) -> Result<TagDeleteRemoteResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    if let Err(err) = validate_tag_delete_remote_request(&request) {
        if is_unwritable_non_utf8_tag_identity(&request.tag_name)
            && err.message.contains("tagName")
        {
            return Err(AppError::invalid_input(format!(
                "标签 '{}' 对应的实际引用名包含非 UTF-8 原始字节，属于列表只读不可写标识，当前协议无法无损表达，已拒绝远端删除",
                request.tag_name
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "non_utf8_tag_name_not_supported",
                "tagName": request.tag_name,
            })));
        }
        return Err(err);
    }
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "删除远端标签",
    )?;

    let operation_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let remote_name = request.remote_name.clone();
    let expected_push_url = request.expected_push_url.clone();
    let tag_name = request.tag_name.clone();
    let expected_remote_oid = request.expected_remote_object_oid.to_ascii_lowercase();
    let remote_ref = format!("refs/tags/{tag_name}");
    let auth_mode = request.auth_mode;
    let expected_state_version = request.expected_state_version;
    let extra_envs_owned = merge_git_env_overrides(handle.git_env_overrides(), extra_envs);

    let (mut session_guard, reg_cancel, pre_cancelled) = SyncSessionRegistrationGuard::register(
        &operation_id,
        &repo_id,
        session_token.session_generation(),
        cancel,
    )?;
    let mut bridge_guard = CancelBridgeGuard::link(
        cancel,
        Some(session_token),
        &reg_cancel,
        session_guard.bridge_disarmed_flag(),
    );
    let emitter = Arc::new(SyncFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || reg_cancel.is_cancelled() {
        let (cur_state, cur_index) = handle.current_versions();
        let err = AppError::cancelled(
            Some(operation_id),
            "删除远端标签在执行前已取消",
            Some(cur_state),
            Some(cur_index),
        )
        .with_sanitized_details(serde_json::json!({
            "clientProcessState": "not_started",
            "processSpawned": false,
            "remoteWritePossible": false,
            "autoRetryAllowed": false,
            "partialRefResults": [],
        }));
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    emitter.emit_progress(
        "Pushing",
        None,
        Some(format!("正在从远端 '{remote_name}' 条件删除标签 '{tag_name}'")),
    );

    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), None);
    let emitter_for_write = Arc::clone(&emitter);
    let emitter_for_post = Arc::clone(&emitter);
    let reg_cancel_for_write = reg_cancel.clone();
    let finalizer_for_write = session_guard.finalizer();
    let finalizer_for_post = session_guard.finalizer();
    let op_id_for_post = operation_id.clone();
    let remote_name_for_post = remote_name.clone();
    let tag_name_for_post = tag_name.clone();
    let remote_ref_for_post = remote_ref.clone();
    let session_token_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let hook_after_verify = hooks.after_remote_verify_before_push;
    #[cfg(test)]
    let hook_before_post_refs = hooks.before_post_publish_refs;
    #[cfg(test)]
    let termination_fault_hook = hooks.termination_fault;
    #[cfg(test)]
    let simulated_git_version_hook = hooks.simulated_git_version;
    #[cfg(test)]
    let mut inject_reconcile_probe_error_hook = hooks.inject_reconcile_probe_error;
    #[cfg(not(test))]
    let _ = hooks;

    let write_res = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            Some(&reg_cancel),
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "删除远端标签已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "删除远端标签",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let repo_oid_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
                if expected_remote_oid.len() != repo_oid_len {
                    return Err(AppError::invalid_input(format!(
                        "expectedRemoteObjectOid 哈希长度与当前仓库对象格式不匹配（仓库要求 {repo_oid_len} 位）"
                    )));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());

                // 1. W4A-R1-P0-03：采集全源配置锁 + 唯一推送端点校验（拒绝多 pushurl、地址漂移与重写）
                let config_lock =
                    capture_effective_config_lock_snapshot(&runner, &ctx, &extra_envs_owned)
                        .await?;
                let verified_push_url = verify_configured_remote_and_unique_push_url(
                    &runner,
                    &ctx,
                    &remote_name,
                    &expected_push_url,
                    &extra_envs_owned,
                )
                .await?;
                verify_locked_push_url_safe_against_alias_and_rewrite(
                    &remote_name,
                    &verified_push_url,
                    &config_lock,
                )?;
                if remote_name.contains('=') {
                    ensure_git_version_supports_config_count(
                        &runner,
                        &ctx,
                        &remote_name,
                        &extra_envs_owned,
                    )
                    .await?;
                    ensure_remote_mirror_disabled_with_git_bool(
                        &runner,
                        &ctx,
                        &remote_name,
                        &extra_envs_owned,
                    )
                    .await?;
                }

                // 2. W4A-R1-P0-02 / W4A-R2-P1-02：校验远端 fetch refspec 绝不会在远端删除成功后借 `update_one_tracking_ref()` 同步删除本地标签、分支或其他远端的本地追踪引用！
                let target_refs = vec![remote_ref.clone()];
                let safe_tracking_targets = verify_remote_fetch_refspecs_safe_for_tag_sync(
                    &runner,
                    &ctx,
                    &remote_name,
                    &target_refs,
                    &extra_envs_owned,
                )
                .await?;

                // 3. W4A-R2-P1-03：按实际 Git 版本选择兼容 Git 2.40–2.45 与 Git 2.46+ 的唯一推送端点锁定策略并同参实证
                #[cfg(test)]
                let git_version = match simulated_git_version_hook {
                    Some(v) => Some(v),
                    None => probe_git_version_in_write_lock(&runner, &ctx, &extra_envs_owned)
                        .await?,
                };
                #[cfg(not(test))]
                let git_version =
                    probe_git_version_in_write_lock(&runner, &ctx, &extra_envs_owned).await?;
                let has_explicit_pushurl = config_lock
                    .remotes_with_pushurl
                    .contains(&remote_name);
                let lock_strategy =
                    select_push_url_lock_strategy(git_version, has_explicit_pushurl);
                let config_overrides = build_force_push_config_overrides_with_strategy(
                    &remote_name,
                    &verified_push_url,
                    lock_strategy,
                );
                verify_effective_locked_push_url_with_overrides(
                    &runner,
                    &ctx,
                    &remote_name,
                    &verified_push_url,
                    &config_overrides,
                    &extra_envs_owned,
                )
                .await?;

                // 4. W4A-R1-P0-03：写前重新核验已锁定端点上的远端标签对象 OID 与确认快照严格一致
                verify_remote_tag_object_oid_matches_expected(
                    &runner,
                    &ctx,
                    &remote_name,
                    &verified_push_url,
                    &remote_ref,
                    &expected_remote_oid,
                    auth_mode,
                    &extra_envs_owned,
                )
                .await?;

                #[cfg(test)]
                if let Some(h) = hook_after_verify {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 tag_delete_remote 测试钩子失败: {err}"
                        ))
                    })?;
                }

                // 5. W4A-R1-P0-03：使用明确旧 OID 条件保护 `--force-with-lease=refs/tags/<name>:<expected_remote_oid>`
                //    与完整删除 refspec `:refs/tags/<name>`，严禁无条件重试、严禁误删同名分支
                let delete_refspec = format!(":{remote_ref}");
                let args = build_safe_tag_sync_git_args_with_overrides(
                    &remote_name,
                    &[delete_refspec],
                    Some((&remote_ref, &expected_remote_oid)),
                    &config_overrides,
                )?;
                let mut cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &args,
                    auth_mode,
                    true,
                    &extra_envs_owned,
                )?;
                config_overrides.apply_envs_to_command(&mut cmd);

                let trace2_guard = tokio::task::spawn_blocking(|| {
                    ExclusiveTempDir::new("turret-tag-delrem-trace2").ok()
                })
                .await
                .ok()
                .flatten();
                let trace2_path = trace2_guard
                    .as_ref()
                    .map(|dir| dir.path().join("trace2.jsonl"));
                if let Some(t2) = trace2_path.as_ref() {
                    cmd.env("GIT_TRACE2_EVENT", path_for_git_env(t2));
                }

                let porcelain_parser = Arc::new(StdMutex::new(
                    TagPorcelainStreamParser::with_max_records(64),
                ));
                let parser_for_stream = Arc::clone(&porcelain_parser);

                let mut expected_for_reconcile = BTreeMap::new();
                expected_for_reconcile.insert(
                    remote_ref.clone(),
                    (tag_name.clone(), expected_remote_oid.clone()),
                );

                // W4A-R4-P0-01：启动远端标签删除前经标准只读 Git 再次逐跳核验全部追踪符号引用链（天然兼容 files 与 reftable）
                for tracking_ref in &safe_tracking_targets.mapped_tracking_refs {
                    verify_tag_tracking_ref_exclusive_symref_chain_with_git(
                        &runner,
                        &ctx,
                        tracking_ref,
                        &remote_name,
                        &safe_tracking_targets.other_remote_prefixes,
                        &safe_tracking_targets.other_remote_dst_patterns,
                        &extra_envs_owned,
                    )
                    .await?;
                }

                let exec = run_sync_git_command_with_options(
                    &ctx.env_state,
                    cmd,
                    emitter_for_write,
                    auth_mode,
                    &reg_cancel_for_write,
                    SYNC_GIT_TIMEOUT,
                    || {
                        check_cancelled(
                            Some(&reg_cancel_for_write),
                            &ctx.operation_id,
                            "删除远端标签已取消",
                        )?;
                        verify_handle_live_identity_sync(handle_ref, &ctx)?;
                        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                        config_lock.verify_unchanged_sync(
                            &ctx.operation_id,
                            ctx.base_state_version,
                            ctx.base_index_version,
                        )?;
                        for tracking_ref in &safe_tracking_targets.mapped_tracking_refs {
                            verify_tracking_ref_no_os_symlink_sync(
                                &ctx.git_dir,
                                &ctx.common_dir,
                                tracking_ref,
                                tracking_ref,
                                &remote_name,
                            )?;
                        }
                        acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "删除远端标签")
                    },
                    SyncExecOptions {
                        on_stdout_chunk: Some(Box::new(move |chunk| {
                            lock_std_mutex(&parser_for_stream).push_bytes(chunk);
                        })),
                        #[cfg(test)]
                        termination_fault: termination_fault_hook,
                    },
                )
                .await?;
                let parser_summary = lock_std_mutex(&porcelain_parser).finish();

                let raw_stderr = exec.output.stderr_lossy();
                let raw_stdout = exec.output.stdout_lossy();
                let mut diagnostic_output = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);

                if exec.cleanup_outcome.is_unconfirmed()
                    || exec.output.cancelled
                    || exec.output.timed_out
                {
                    let empty_not_started = BTreeMap::new();
                    let err = reconcile_in_flight_tag_sync_interruption(
                        &runner,
                        &ctx,
                        &exec,
                        &parser_summary,
                        &verified_push_url,
                        &expected_for_reconcile,
                        &[],
                        &empty_not_started,
                        true,
                        &extra_envs_owned,
                        None,
                        #[cfg(test)]
                        inject_reconcile_probe_error_hook.take(),
                    )
                    .await;
                    return Err(err);
                }

                if !exec.output.success {
                    if let Some(t2) = trace2_path.as_ref() {
                        let raw_t2 = tokio::fs::read(t2).await.unwrap_or_default();
                        if trace2_pre_push_hook_failed(&raw_t2) {
                            let detail =
                                assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
                            let msg = match &detail {
                                Some(d) => format!("本地 pre-push Hook 拒绝了删除远端标签：{d}"),
                                None => "本地 pre-push Hook 拒绝了删除远端标签".to_string(),
                            };
                            return Err(AppError::hook_failed(
                                msg,
                                exec.output.status_code,
                                detail,
                                Some(ctx.operation_id.clone()),
                                None,
                                None,
                            ));
                        }
                    }
                }

                // W4A-R1-P1-10：已启动的远端删除非零退出且无 porcelain 回执（如远端接受删除后连接中断）->
                // 统一走有界远端只读对账，返回真实远端观测结果并禁止自动重试
                if !exec.output.success
                    && !parser_summary.saw_any_record_or_anomaly(exec.stdout_stream_incomplete)
                {
                    if exec.spawned {
                        let empty_not_started = BTreeMap::new();
                        let err = reconcile_in_flight_tag_sync_interruption(
                            &runner,
                            &ctx,
                            &exec,
                            &parser_summary,
                            &verified_push_url,
                            &expected_for_reconcile,
                            &[],
                            &empty_not_started,
                            true,
                            &extra_envs_owned,
                            None,
                            #[cfg(test)]
                            inject_reconcile_probe_error_hook.take(),
                        )
                        .await;
                        return Err(err);
                    }
                    return Err(classify_sync_error(
                        &exec,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git push :refs/tags/<name>",
                    ));
                }

                // W4A-R1-P0-03 & P1-09 & P1-10：严格裁定流式 porcelain 摘要，严禁合成 Deleted，过期 lease 返回 StaleState，拒绝/未知均按确认端点复查
                let verdict = evaluate_tag_delete_remote_porcelain(
                    &parser_summary,
                    &tag_name,
                    &remote_ref,
                    exec.output.success,
                    exec.stdout_stream_incomplete,
                );

                let (deleted, mut ref_result, has_unknown) = match verdict {
                    TagDeleteRemotePorcelainVerdict::Deleted { ref_result } => {
                        (true, ref_result, false)
                    }
                    TagDeleteRemotePorcelainVerdict::StaleLeaseRejected { reason } => {
                        return Err(AppError::stale_state(
                            format!(
                                "远端 '{remote_name}' 上的标签 '{remote_ref}' 在删除瞬间已被修改（{reason}），条件删除已拒绝以保护远端新标签，禁止自动重试"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "remote_tag_object_oid_drifted",
                            "remoteName": remote_name,
                            "remoteRef": remote_ref,
                            "expectedRemoteObjectOid": expected_remote_oid,
                            "porcelainReason": reason,
                            "autoRetryAllowed": false,
                        })));
                    }
                    TagDeleteRemotePorcelainVerdict::Rejected { mut ref_result } => {
                        #[cfg(test)]
                        let probe = if let Some(msg) = inject_reconcile_probe_error_hook.take() {
                            Err(AppError::io_error(msg))
                        } else {
                            read_remote_tags_with_peeled_via_ls_remote_readonly(
                                &runner,
                                &ctx,
                                &verified_push_url,
                                &target_refs,
                                SyncAuthMode::NonInteractive,
                                None,
                                ANOMALY_REMOTE_VERIFY_TIMEOUT,
                                &extra_envs_owned,
                                None,
                            )
                            .await
                        };
                        #[cfg(not(test))]
                        let probe = read_remote_tags_with_peeled_via_ls_remote_readonly(
                            &runner,
                            &ctx,
                            &verified_push_url,
                            &target_refs,
                            SyncAuthMode::NonInteractive,
                            None,
                            ANOMALY_REMOTE_VERIFY_TIMEOUT,
                            &extra_envs_owned,
                            None,
                        )
                        .await;
                        let (obs_note, diag_line) = match probe {
                            Ok(obs_map) => {
                                let obs_oid = obs_map.get(&remote_ref).map(|(oid, _)| oid.as_str());
                                let obs = classify_remote_tag_reconcile_observation(
                                    &expected_remote_oid,
                                    obs_oid,
                                    true,
                                    None,
                                );
                                let note = format_remote_tag_reconcile_hint(&obs, true, false);
                                let line = format!("已对已确认端点完成拒绝后只读核实：{note}");
                                (note, line)
                            }
                            Err(e) => {
                                let clean_err = sanitize_diagnostic(&e.message);
                                let obs = RemoteTagReconcileObservation::Unconfirmed {
                                    probe_error: clean_err,
                                };
                                let note = format_remote_tag_reconcile_hint(&obs, true, false);
                                // W4A-R1-P1-10：复查失败时绝不同时宣称“已完成核实”
                                let line = format!("远端删除被拒绝，且未能完成远端只读核实：{note}");
                                (note, line)
                            }
                        };
                        ref_result.reason =
                            append_reconcile_hint_to_reason(ref_result.reason.take(), obs_note);
                        if !diagnostic_output.is_empty() {
                            diagnostic_output.push('\n');
                        }
                        diagnostic_output.push_str(&sanitize_diagnostic(&diag_line));
                        (false, ref_result, false)
                    }
                    TagDeleteRemotePorcelainVerdict::Unknown {
                        mut ref_result,
                        anomaly_notes,
                    } => {
                        // 回执缺失/截断/重复/异常或 `[remote failure]` 时，对已锁定端点做一次有界只读核实，绝不合成 Deleted
                        #[cfg(test)]
                        let probe = if let Some(msg) = inject_reconcile_probe_error_hook.take() {
                            Err(AppError::io_error(msg))
                        } else {
                            read_remote_tags_with_peeled_via_ls_remote_readonly(
                                &runner,
                                &ctx,
                                &verified_push_url,
                                &target_refs,
                                SyncAuthMode::NonInteractive,
                                None,
                                ANOMALY_REMOTE_VERIFY_TIMEOUT,
                                &extra_envs_owned,
                                None,
                            )
                            .await
                        };
                        #[cfg(not(test))]
                        let probe = read_remote_tags_with_peeled_via_ls_remote_readonly(
                            &runner,
                            &ctx,
                            &verified_push_url,
                            &target_refs,
                            SyncAuthMode::NonInteractive,
                            None,
                            ANOMALY_REMOTE_VERIFY_TIMEOUT,
                            &extra_envs_owned,
                            None,
                        )
                        .await;
                        let obs_note = match probe {
                            Ok(obs_map) => {
                                let obs_oid = obs_map.get(&remote_ref).map(|(oid, _)| oid.as_str());
                                let obs = classify_remote_tag_reconcile_observation(
                                    &expected_remote_oid,
                                    obs_oid,
                                    true,
                                    None,
                                );
                                format_remote_tag_reconcile_hint(&obs, true, true)
                            }
                            Err(e) => {
                                let obs = RemoteTagReconcileObservation::Unconfirmed {
                                    probe_error: sanitize_diagnostic(&e.message),
                                };
                                format_remote_tag_reconcile_hint(&obs, true, true)
                            }
                        };
                        ref_result.reason = append_reconcile_hint_to_reason(
                            ref_result.reason.take(),
                            obs_note.clone(),
                        );
                        if !diagnostic_output.is_empty() {
                            diagnostic_output.push('\n');
                        }
                        diagnostic_output.push_str(&sanitize_diagnostic(&format!(
                            "删除回执异常或未收到最终状态（{}）；{obs_note}",
                            anomaly_notes.join("；")
                        )));
                        (false, ref_result, true)
                    }
                };

                if ref_result.reason.is_none() && !diagnostic_output.is_empty() {
                    ref_result.reason = Some(diagnostic_output.clone());
                }

                finalizer_for_write.mark_finalizing();
                Ok((deleted, ref_result, has_unknown, diagnostic_output))
            },
            move |(deleted, ref_result, has_unknown, diagnostic_output),
                  snapshot,
                  rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                #[cfg(test)]
                if let Some(h) = hook_before_post_refs {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 tag_delete_remote before_post_publish_refs 测试钩子失败: {err}"
                        ))
                    })?;
                }
                let has_rejected = matches!(
                    ref_result.status,
                    TagPushRefStatus::Rejected | TagPushRefStatus::Failed
                );
                let ref_results_slice = [ref_result.clone()];
                let (aligned_snapshot, refs, refresh_failed, refresh_error) =
                    assemble_tag_sync_post_publish_in_write_lock(
                        handle,
                        &session_token_for_post,
                        &op_id_for_post,
                        "tag_delete_remote",
                        &remote_name_for_post,
                        snapshot,
                        rescan_err,
                        &ref_results_slice,
                        deleted,
                        has_rejected,
                        has_unknown,
                        &diagnostic_output,
                        &emitter_for_post,
                    )
                    .await?;
                let resp = TagDeleteRemoteResponse {
                    operation_id: op_id_for_post,
                    remote_name: remote_name_for_post,
                    tag_name: tag_name_for_post,
                    remote_ref: remote_ref_for_post,
                    deleted,
                    ref_result,
                    snapshot: aligned_snapshot.clone(),
                    refs,
                    diagnostic_output,
                    refresh_failed,
                    refresh_error,
                };
                Ok((resp, aligned_snapshot))
            },
        )
        .await;

    bridge_guard.disarm();
    match write_res {
        Ok(outcome) => {
            session_guard.finish(SyncTerminalOutcome::Completed);
            Ok(outcome.value)
        }
        Err(err) => Err(finalize_sync_error(err, &emitter, &mut session_guard)),
    }
}
