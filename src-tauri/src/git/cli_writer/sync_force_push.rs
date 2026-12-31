//! M1.2（Wave 3A）独立安全 Force-Push（显式预期 OID 租约 `--force-with-lease=<canonical_remote_ref>:<expected_remote_oid>`）
//!
//! 严格安全不变量（c07 / W3A-R2-P0-05 / P0-06 / P0-11 / P1-08..10 / W3A-R3-P1-06 / P1-10 / P1-15）：
//! - 完全独立于已冻结的 M1.1 `PushRequest` 与 `sync_push.rs`；
//! - 在 URL 校验之前先采集全源有效配置锁定快照（覆盖 local / worktree / include / includeIf / global / system 与 legacy `remotes/`/`branches/`），
//!   核实远端确为标准 Git 配置远端且无遗留 `remotes/`/`branches/` 文件，无损解析唯一有效推送地址并经 `-c remote.<name>.pushurl=`/`<locked_url>`
//!   （或含 `=` 远端在 Git 2.31+ 下经 `GIT_CONFIG_COUNT=3`）锁定唯一推送目标，同时保留命名远端名以维持 `pre-push` Hook 与远端配置语义，彻底隔离地址漂移与 `url.*.(push)?insteadOf` 二次重写；
//! - 强推前及临写前零 `.await` 校验 `remote.<remote>.fetch` 全部非负目标与递归符号引用链（含 OS symlink 与 Git `symbolic-ref`），安全恢复 tracking ref 更新且杜绝附带改写本地分支；
//! - 源 refspec 固定使用 `<expected_local_oid>^{commit}:<canonical_remote_ref>`，彻底消除裸完整 OID 与同名本地分支的引用名歧义；
//! - 在 stdout 64 KiB 尾部裁剪前通过 O(1) 有界流式解析器完整解析 `--porcelain`（绝不对 `src`/`dst` 调用 `.trim()`），协议不完整一律 fail-closed；
//! - 在途取消后诚实分离表达客户端状态、远端观测值与写入归属；不可变 `RepoSessionToken` 贯穿写队列、`post_publish`、引用树刷新与终态交付。

use super::clone_registry::lock_std_mutex;
use super::commit_oid::assemble_sanitized_hook_failure_detail;
use super::sync_command::build_sync_git_command;
use super::sync_error::{
    assemble_sync_diagnostic_output, classify_sync_error, trace2_pre_push_hook_failed,
};
#[cfg(test)]
use super::sync_exec::SyncExecTerminationFault;
use super::sync_exec::{run_sync_git_command_with_options, SyncExecOptions};
#[cfg(test)]
use super::sync_force_push_guard::evaluate_force_push_porcelain;
use super::sync_force_push_guard::{
    classify_remote_rejected_error, ensure_git_version_supports_config_count,
    ensure_remote_mirror_disabled_with_git_bool, evaluate_force_push_porcelain_summary,
    reconcile_in_flight_cancelled_or_timed_out_force_push,
    verify_configured_remote_and_unique_push_url, verify_local_branch_oid_matches_expected,
    ForcePushPorcelainStreamParser, ForcePushPorcelainVerdict,
};
use super::sync_force_push_target::{
    build_force_push_config_overrides, capture_effective_config_lock_snapshot,
    is_lockable_explicit_push_target, verify_effective_locked_push_url_with_overrides,
    verify_locked_push_url_safe_against_alias_and_rewrite, ForcePushConfigOverrides,
};
use super::sync_force_push_tracking::{
    verify_remote_fetch_refspecs_and_symrefs_safe_for_force_push,
    verify_tracking_ref_files_and_symref_chain_sync,
};
use super::sync_progress::SyncFrameEmitter;
use super::sync_ref_guard::{
    verify_local_branch_exists_for_push, verify_sync_branch_name_with_git,
};
use super::sync_registry::{CancelBridgeGuard, SyncSessionRegistrationGuard, SyncTerminalOutcome};
use super::sync_remote::validate_sync_remote_name_final;
use super::sync_response::{assemble_sync_response_in_write_lock, finalize_sync_error};
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, ensure_active_wave3a_session, expected_repo_oid_len,
    resolve_ref_oid_from_files_sync, verify_handle_live_identity_async,
    verify_handle_live_identity_sync,
};
use super::write_support::{
    check_cancelled, ensure_no_external_index_lock, merge_git_env_overrides, path_for_git_env,
    probe_state_async, verify_request_repo_id,
};
use super::SYNC_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::{
    validate_canonical_remote_head_ref, validate_force_push_with_lease_request,
    validate_plain_branch_name, validate_required_commit_oid, AppError, ForcePushWithLeaseRequest,
    HeadKind, SyncOperationResponse, SyncStreamFrame,
};
use crate::ipc_m12::{push_url_contains_embedded_credentials, redact_push_url_for_error};
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteOpRequest};
use std::ffi::OsString;
use std::sync::{Arc, Mutex as StdMutex};

/// 显式租约安全 Force-Push 写队列内部执行结论
struct ForcePushLeaseExecOutcome {
    rejected_non_fast_forward: bool,
    diagnostic_output: String,
}

/// 测试专用确定性窗口钩子（用于在 URL 校验后、临写前、`post_publish` 前复现竞态，捕获真实 Trace2 文件，或注入真实进程终止未确认故障）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ForcePushTestHooks {
    pub after_url_verify_before_push: Option<Box<dyn FnOnce() + Send>>,
    pub before_post_publish_refs: Option<Box<dyn FnOnce() + Send>>,
    pub termination_fault: Option<SyncExecTerminationFault>,
    pub trace2_capture_path: Option<std::path::PathBuf>,
}

#[cfg(not(test))]
#[derive(Default)]
struct ForcePushTestHooks {}

/// 构造严格安全的显式租约 Force-Push Git 参数（纯函数，便于直接单测断言精确 argv 不变量）：
/// - 校验 `effective_remote` 为合法命名远端别名、`locked_push_url` 为可锁定唯一推送地址；
/// - 位置参数恢复为命名远端名 `remote`（保留 `pre-push` Hook `$1 = <remote_name>`、`$2 = <locked_push_url>` 及命名远端配置与安全 tracking 更新语义，W3A-R3-P1-15）；
/// - 当 `!remote.contains('=')` 时，在 `push` 子命令前注入 `-c remote.<remote>.mirror=false`、`-c remote.<remote>.pushurl=`（清空已有全部 pushurl）与 `-c remote.<remote>.pushurl=<locked_push_url>`（锁定唯一推送地址）；
/// - 当 `remote.contains('=')` 时，由命令构造阶段通过 Git 2.31+ `GIT_CONFIG_COUNT=3` 注入同样三项配置；
/// - 显式禁用 `push.followTags`、`push.recurseSubmodules`、`submodule.recurse`，固定包含 `--no-follow-tags`、`--no-recurse-submodules`、`--porcelain`、`--progress` 与精确 `--force-with-lease=<canonical_remote_ref>:<expected_remote_oid_lower>`；
/// - 使用消除引用名歧义的提交对象表达式 `<expected_local_oid_lower>^{commit}:<canonical_remote_ref>`，即使存在与完整 OID 同名的本地分支也绝不推错提交（W3A-R2-P0-11）；
/// - 再次拒绝全零 OID、不可锁定目标，绝对不包含裸 `--force-with-lease`、`--force`、`-f`、`--mirror`、`--all`、`--no-verify` 或 `+<refspec>`。
#[cfg(test)]
pub(crate) fn build_safe_force_push_with_lease_git_args(
    effective_remote: &str,
    locked_push_url: &str,
    local_branch: &str,
    expected_local_oid: &str,
    remote_ref: &str,
    expected_remote_oid: &str,
) -> Result<(Vec<OsString>, String), AppError> {
    let overrides = build_force_push_config_overrides(effective_remote, locked_push_url, true);
    build_safe_force_push_with_lease_git_args_with_overrides(
        effective_remote,
        locked_push_url,
        local_branch,
        expected_local_oid,
        remote_ref,
        expected_remote_oid,
        &overrides,
    )
}

/// 基于已构建并实测验证的 `ForcePushConfigOverrides` 构造安全强推最终 Git 参数（W3A-R4-P0-05 / P1-04）
pub(super) fn build_safe_force_push_with_lease_git_args_with_overrides(
    effective_remote: &str,
    locked_push_url: &str,
    local_branch: &str,
    expected_local_oid: &str,
    remote_ref: &str,
    expected_remote_oid: &str,
    config_overrides: &ForcePushConfigOverrides,
) -> Result<(Vec<OsString>, String), AppError> {
    let remote = validate_sync_remote_name_final(effective_remote)?;
    if remote == "."
        || remote == ".."
        || remote.starts_with("./")
        || remote.starts_with("../")
        || remote.starts_with('/')
        || remote.starts_with('\\')
        || remote.contains("://")
        || remote.contains('\\')
    {
        return Err(AppError::invalid_input(format!(
            "非法的远端别名 '{remote}'，安全强推禁止传入路径或 URL"
        )));
    }
    if push_url_contains_embedded_credentials(locked_push_url) {
        let redacted = redact_push_url_for_error(locked_push_url);
        return Err(AppError::invalid_input(format!(
            "推送目标 '{redacted}' 包含嵌入式明文凭据、HTTP(S) 用户信息或敏感查询参数，禁止拼入 Git 强推配置参数或 Trace2 日志"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_embedded_credentials_not_allowed",
            "pushUrl": redacted,
        })));
    }
    if !is_lockable_explicit_push_target(locked_push_url) {
        return Err(AppError::invalid_input(format!(
            "不可锁定的推送目标 '{}'，安全强推要求显式 URL 或路径目标",
            redact_push_url_for_error(locked_push_url)
        )));
    }
    validate_plain_branch_name("localBranch", local_branch, true)?;
    validate_required_commit_oid("expectedLocalOid", expected_local_oid)?;
    let canonical_remote_ref = validate_canonical_remote_head_ref("remoteRef", remote_ref)?;
    validate_required_commit_oid("expectedRemoteOid", expected_remote_oid)?;

    let expected_local_lower = expected_local_oid.to_ascii_lowercase();
    let expected_remote_lower = expected_remote_oid.to_ascii_lowercase();
    if expected_local_lower.bytes().all(|b| b == b'0')
        || expected_remote_lower.bytes().all(|b| b == b'0')
    {
        return Err(AppError::invalid_input(
            "安全强推禁止使用全零空 OID 作为源提交或远端租约预期提交",
        ));
    }
    if expected_local_lower.len() != expected_remote_lower.len() {
        return Err(AppError::invalid_input(
            "expectedLocalOid 与 expectedRemoteOid 哈希长度不一致，已拒绝构造强推参数",
        ));
    }

    // W3A-R2-P0-11：采用 `<oid>^{commit}` 提交对象表达式，杜绝 Git 将 40/64 位裸十六进制 OID 优先解析为同名本地分支
    let refspec = format!("{expected_local_lower}^{{commit}}:{canonical_remote_ref}");
    if refspec.starts_with('+')
        || refspec.starts_with('-')
        || refspec.matches(':').count() != 1
        || !canonical_remote_ref.starts_with("refs/heads/")
    {
        return Err(AppError::invalid_input(format!(
            "构造安全强推 refspec 违反租约安全边界：'{refspec}'"
        )));
    }

    let lease_arg = format!("--force-with-lease={canonical_remote_ref}:{expected_remote_lower}");
    let mut args = Vec::with_capacity(config_overrides.cli_config_args.len() + 9);
    args.extend(config_overrides.cli_config_args.iter().cloned());
    args.push(OsString::from("push"));
    args.push(OsString::from("--no-follow-tags"));
    args.push(OsString::from("--no-recurse-submodules"));
    args.push(OsString::from("--porcelain"));
    args.push(OsString::from("--progress"));
    args.push(OsString::from(lease_arg));
    args.push(OsString::from("--"));
    args.push(OsString::from(remote));
    args.push(OsString::from(refspec));

    Ok((args, canonical_remote_ref))
}

/// 兼容单测调用的 porcelain 租约拒推便捷判定辅助
#[cfg(test)]
pub(crate) fn parse_force_push_lease_porcelain_rejected(
    raw_stdout: &str,
    expected_dst_ref: &str,
    expected_local_oid: &str,
    expected_remote_oid: &str,
) -> bool {
    matches!(
        evaluate_force_push_porcelain(
            raw_stdout,
            expected_dst_ref,
            expected_local_oid,
            expected_remote_oid,
            false,
        ),
        ForcePushPorcelainVerdict::StaleLeaseRejected { .. }
    )
}

/// 在单仓串行写队列内执行显式预期 OID 租约安全 Force-Push（默认捕获当前活跃会话令牌）
pub async fn force_push_with_lease<F>(
    handle: &RepoHandle,
    request: ForcePushWithLeaseRequest,
    on_frame: F,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    force_push_with_lease_for_session_with_env(handle, &session_token, request, on_frame, &[], None)
        .await
}

/// 支持注入受控隔离环境变量与外部取消令牌的安全 Force-Push 入口（默认捕获当前活跃会话令牌）
pub async fn force_push_with_lease_with_env<F>(
    handle: &RepoHandle,
    request: ForcePushWithLeaseRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    let session_token = handle.session_token();
    force_push_with_lease_for_session_with_env(
        handle,
        &session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
    )
    .await
}

/// 测试专用入口：支持在强推关键窗口注入确定性同步屏障钩子
#[cfg(test)]
pub(crate) async fn force_push_with_lease_with_hooks<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: ForcePushWithLeaseRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: ForcePushTestHooks,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    force_push_with_lease_internal(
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

/// 在不可变仓库会话令牌全程贯穿约束下执行显式预期 OID 租约安全 Force-Push（W3A-P0-07 / P0-08 / W3A-R2-P0-05 / P0-06 / P0-11 / P1-08..10）
pub async fn force_push_with_lease_for_session_with_env<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: ForcePushWithLeaseRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    force_push_with_lease_internal(
        handle,
        session_token,
        request,
        on_frame,
        extra_envs,
        cancel,
        ForcePushTestHooks::default(),
    )
    .await
}

async fn force_push_with_lease_internal<F>(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: ForcePushWithLeaseRequest,
    on_frame: F,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: ForcePushTestHooks,
) -> Result<SyncOperationResponse, AppError>
where
    F: Fn(SyncStreamFrame) + Send + Sync + 'static,
{
    validate_force_push_with_lease_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "安全强推",
    )?;

    let operation_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let remote_name = request.remote_name.clone();
    let expected_push_url = request.expected_push_url.clone();
    let local_branch = request.local_branch.clone();
    let expected_local_oid = request.expected_local_oid.to_ascii_lowercase();
    let remote_ref = request.remote_ref.clone();
    let expected_remote_oid = request.expected_remote_oid.to_ascii_lowercase();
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
            "安全强推（force-with-lease）在执行前已取消",
            Some(cur_state),
            Some(cur_index),
        )
        .with_sanitized_details(serde_json::json!({
            "clientProcessState": "not_started",
            "observedRemoteState": "not_probed",
            "writeAttribution": "none",
            "remoteOutcome": "not_started",
            "remoteWritePossible": false,
            "autoRetryAllowed": false,
        }));
        bridge_guard.disarm();
        return Err(finalize_sync_error(err, &emitter, &mut session_guard));
    }

    emitter.emit_progress(
        "Pushing",
        None,
        Some("正在执行显式预期 OID 租约校验的安全强推".to_string()),
    );

    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(expected_state_version), None);
    let emitter_for_write = Arc::clone(&emitter);
    let emitter_for_post = Arc::clone(&emitter);
    let reg_cancel_for_write = reg_cancel.clone();
    let finalizer_for_write = session_guard.finalizer();
    let finalizer_for_post = session_guard.finalizer();
    let op_id_for_post = operation_id.clone();
    let session_token_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let after_url_verify_hook = hooks.after_url_verify_before_push;
    #[cfg(test)]
    let before_post_publish_refs_hook = hooks.before_post_publish_refs;
    #[cfg(test)]
    let termination_fault_hook = hooks.termination_fault;
    #[cfg(test)]
    let trace2_capture_path = hooks.trace2_capture_path;
    #[cfg(not(test))]
    let _ = hooks;

    let write_res = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            Some(&reg_cancel),
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "安全强推（force-with-lease）已取消",
                )?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "安全强推",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                // W3A-P1-11：写锁内核验对象哈希长度与当前仓库对象格式（SHA-1=40 / SHA-256=64）严格一致
                let repo_oid_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
                if expected_local_oid.len() != repo_oid_len
                    || expected_remote_oid.len() != repo_oid_len
                {
                    return Err(AppError::invalid_input(format!(
                        "强推确认提交 OID 长度与当前仓库对象格式不匹配（仓库要求 {repo_oid_len} 位十六进制 OID）"
                    )));
                }

                let pre_probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if pre_probe.head_kind == HeadKind::Unborn || pre_probe.head_oid.is_none() {
                    return Err(AppError::invalid_input(
                        "当前仓库处于未出生（Unborn）状态且尚无提交，无法执行安全强推",
                    ));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());

                let effective_remote = validate_sync_remote_name_final(&remote_name)?;
                let canonical_remote_ref =
                    validate_canonical_remote_head_ref("remoteRef", &remote_ref)?;
                let dst_branch_short = canonical_remote_ref
                    .strip_prefix("refs/heads/")
                    .ok_or_else(|| {
                        AppError::invalid_input(format!(
                            "目标远端引用 '{canonical_remote_ref}' 必须以 refs/heads/ 开头"
                        ))
                    })?;

                // W3A-R2-P0-05 第 0 步：必须在 URL 校验**之前**先采集全源有效配置锁定快照，
                // 彻底封死“URL 校验之后、配置摘要采集之前”外部换址到其他 bare 仓的时间窗口！
                let config_lock = capture_effective_config_lock_snapshot(
                    &runner,
                    &ctx,
                    &extra_envs_owned,
                )
                .await?;

                // W3A-P0-07 / W3A-R2-P0-05：验证已配置远端名 + 无损解析唯一推送地址严格等于 expectedPushUrl
                let verified_push_url = verify_configured_remote_and_unique_push_url(
                    &runner,
                    &ctx,
                    &effective_remote,
                    &expected_push_url,
                    &extra_envs_owned,
                )
                .await?;

                #[cfg(test)]
                if let Some(hook) = after_url_verify_hook {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行安全强推 after_url_verify_before_push 测试钩子失败: {err}"
                        ))
                    })?;
                }

                // W3A-R2-P0-05 / W3A-R3-P1-15：核实远端确为标准 Git 配置远端且无遗留 remotes/branches 文件，
                // 并确保锁定推送地址绝不与远端别名重名、不会被 url.*.(push)?insteadOf 二次改写
                verify_locked_push_url_safe_against_alias_and_rewrite(
                    &effective_remote,
                    &verified_push_url,
                    &config_lock,
                )?;

                // W3A-P0-08 / W3A-R2-P0-06：核验全部 fetch refspec 目标与递归 tracking 符号引用链（磁盘 + OS symlink + Git symbolic-ref）
                let mapped_tracking_refs =
                    verify_remote_fetch_refspecs_and_symrefs_safe_for_force_push(
                        &runner,
                        &ctx,
                        &effective_remote,
                        &canonical_remote_ref,
                        &extra_envs_owned,
                    )
                    .await?;

                // W3A-P1-12 / W3A-R3-P1-15：含 `=` 的远端名需核验 Git 版本 >= 2.31 以通过 GIT_CONFIG_COUNT 锁定配置，并核验 mirror=false
                if effective_remote.contains('=') {
                    ensure_git_version_supports_config_count(
                        &runner,
                        &ctx,
                        &effective_remote,
                        &extra_envs_owned,
                    )
                    .await?;
                    ensure_remote_mirror_disabled_with_git_bool(
                        &runner,
                        &ctx,
                        &effective_remote,
                        &extra_envs_owned,
                    )
                    .await?;
                }

                // 写锁内使用 git check-ref-format 与本地源分支存在性 + 精确提交 OID 校验（W3A-P0-07 场景 C）
                verify_sync_branch_name_with_git(
                    &runner,
                    &ctx,
                    &local_branch,
                    true,
                    &extra_envs_owned,
                )
                .await?;
                verify_sync_branch_name_with_git(
                    &runner,
                    &ctx,
                    dst_branch_short,
                    false,
                    &extra_envs_owned,
                )
                .await?;
                verify_local_branch_exists_for_push(
                    &runner,
                    &ctx,
                    &local_branch,
                    &extra_envs_owned,
                )
                .await?;
                verify_local_branch_oid_matches_expected(
                    &runner,
                    &ctx,
                    &local_branch,
                    &expected_local_oid,
                    &extra_envs_owned,
                )
                .await?;

                let local_full_ref = state::full_local_branch_ref(&local_branch)?;

                // W3A-R4-P0-05 / W3A-R4-P1-04：统一构建最终配置覆盖（仅在仓库确已配置 pushurl 时才发送清空对以兼容 Git < 2.46），
                // 并使用完全相同的配置覆盖参数及环境先执行一次只读 `remote get-url --push --all` 实证唯一且逐字节等于已确认地址！
                let clear_existing_pushurl = config_lock
                    .remotes_with_pushurl
                    .contains(&effective_remote);
                let config_overrides = build_force_push_config_overrides(
                    &effective_remote,
                    &verified_push_url,
                    clear_existing_pushurl,
                );
                verify_effective_locked_push_url_with_overrides(
                    &runner,
                    &ctx,
                    &effective_remote,
                    &verified_push_url,
                    &config_overrides,
                    &extra_envs_owned,
                )
                .await?;

                // 保留命名远端名并锁定唯一 pushurl 与消歧表达式 `<expected_local_oid>^{commit}:<canonical_remote_ref>`
                let (args, expected_dst_ref) =
                    build_safe_force_push_with_lease_git_args_with_overrides(
                        &effective_remote,
                        &verified_push_url,
                        &local_branch,
                        &expected_local_oid,
                        &canonical_remote_ref,
                        &expected_remote_oid,
                        &config_overrides,
                    )?;

                let mut cmd = build_sync_git_command(
                    &runner,
                    &ctx,
                    &args,
                    auth_mode,
                    false,
                    &extra_envs_owned,
                )?;
                config_overrides.apply_envs_to_command(&mut cmd);

                // W3A-R6-P1-03：启动 `git push` 与配置 `GIT_TRACE2_EVENT` 之前再次双重确认锁定地址绝对不含嵌入式凭据或敏感查询参数
                if push_url_contains_embedded_credentials(&verified_push_url) {
                    let redacted = redact_push_url_for_error(&verified_push_url);
                    return Err(AppError::invalid_input(format!(
                        "远端推送目标 '{redacted}' 包含嵌入式明文凭据、HTTP(S) 用户信息或敏感查询参数，已拒绝进入安全强推命令与 Trace2 日志"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "push_url_embedded_credentials_not_allowed",
                        "pushUrl": redacted,
                    })));
                }

                // 记录 trace2 事件以准确识别本地 pre-push Hook 拒绝
                #[cfg(test)]
                let (push_trace2_guard, push_trace2_path) = if let Some(custom_path) =
                    trace2_capture_path
                {
                    (None, Some(custom_path))
                } else {
                    let guard = tokio::task::spawn_blocking(|| {
                        ExclusiveTempDir::new("turret-fpush-trace2").ok()
                    })
                    .await
                    .ok()
                    .flatten();
                    let path = guard.as_ref().map(|dir| dir.path().join("trace2.jsonl"));
                    (guard, path)
                };
                #[cfg(not(test))]
                let (push_trace2_guard, push_trace2_path) = {
                    let guard = tokio::task::spawn_blocking(|| {
                        ExclusiveTempDir::new("turret-fpush-trace2").ok()
                    })
                    .await
                    .ok()
                    .flatten();
                    let path = guard.as_ref().map(|dir| dir.path().join("trace2.jsonl"));
                    (guard, path)
                };
                let _keep_trace2_guard = push_trace2_guard;
                if let Some(trace2_path) = push_trace2_path.as_ref() {
                    cmd.env("GIT_TRACE2_EVENT", path_for_git_env(trace2_path));
                }

                // W3A-R3-P1-06：在 stdout 64 KiB 诊断尾部裁剪前以 O(1) 有界内存流式解析全部 porcelain 原始字节
                let porcelain_parser =
                    Arc::new(StdMutex::new(ForcePushPorcelainStreamParser::new()));
                let parser_for_stream = Arc::clone(&porcelain_parser);

                // 单次执行，拒推后绝不自动重试；临写前零 await 复核全源配置快照、tracking 符号引用链、
                // 本地源分支 OID、物理仓库节点身份与统一锁序会话启动许可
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
                            "安全强推（force-with-lease）已取消",
                        )?;
                        verify_handle_live_identity_sync(handle_ref, &ctx)?;
                        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                        config_lock.verify_unchanged_sync(
                            &ctx.operation_id,
                            ctx.base_state_version,
                            ctx.base_index_version,
                        )?;
                        for tracking_ref in &mapped_tracking_refs {
                            verify_tracking_ref_files_and_symref_chain_sync(
                                &ctx.git_dir,
                                &ctx.common_dir,
                                tracking_ref,
                                &effective_remote,
                            )?;
                        }
                        let live_local_oid = resolve_ref_oid_from_files_sync(
                            &ctx.git_dir,
                            &ctx.common_dir,
                            &local_full_ref,
                        )?;
                        if live_local_oid.as_deref() != Some(expected_local_oid.as_str()) {
                            return Err(AppError::stale_state(
                                format!(
                                    "启动安全强推前检测到本地源分支 '{local_branch}' 提交已漂移，已中止推送"
                                ),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ));
                        }
                        acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "安全强推")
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
                let diagnostic_output = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);

                if exec.cleanup_outcome.is_unconfirmed()
                    || exec.output.cancelled
                    || exec.output.timed_out
                {
                    let err = reconcile_in_flight_cancelled_or_timed_out_force_push(
                        &runner,
                        &ctx,
                        &exec,
                        &verified_push_url,
                        &expected_dst_ref,
                        &expected_local_oid,
                        &expected_remote_oid,
                        &extra_envs_owned,
                    )
                    .await;
                    return Err(err);
                }

                // 优先检查本地 pre-push Hook（基于 trace2 权威事件）
                if !exec.output.success {
                    if let Some(trace2_path) = push_trace2_path.as_ref() {
                        let raw_trace2 = tokio::fs::read(trace2_path).await.unwrap_or_default();
                        if trace2_pre_push_hook_failed(&raw_trace2) {
                            let detail =
                                assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
                            let msg = match &detail {
                                Some(d) => format!("本地 pre-push Hook 拒绝了安全强推：{d}"),
                                None => "本地 pre-push Hook 拒绝了安全强推".to_string(),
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

                // W3A-P1-13 / W3A-R2-P1-09 / W3A-R3-P1-06：基于完整未裁剪 stdout 流式摘要统一严格裁定
                let verdict = evaluate_force_push_porcelain_summary(
                    &parser_summary,
                    &expected_dst_ref,
                    &expected_local_oid,
                    &expected_remote_oid,
                    exec.output.success,
                    exec.stdout_stream_incomplete,
                );

                match verdict {
                    ForcePushPorcelainVerdict::Updated
                    | ForcePushPorcelainVerdict::UpToDateMatchingExpected => {
                        finalizer_for_write.mark_finalizing();
                        Ok(ForcePushLeaseExecOutcome {
                            rejected_non_fast_forward: false,
                            diagnostic_output,
                        })
                    }
                    ForcePushPorcelainVerdict::StaleLeaseRejected { reason } => {
                        finalizer_for_write.mark_finalizing();
                        let final_diag = if reason == "remote_already_moved_to_source_commit_up_to_date"
                        {
                            let note = format!(
                                "远端目标引用 '{expected_dst_ref}' 已处于提交 {}，不再匹配确认时的预期远端提交 {}，已按租约过期拒绝强推",
                                &expected_local_oid[..expected_local_oid.len().min(12)],
                                &expected_remote_oid[..expected_remote_oid.len().min(12)]
                            );
                            if diagnostic_output.is_empty() {
                                note
                            } else {
                                format!("{note}\n{diagnostic_output}")
                            }
                        } else {
                            diagnostic_output
                        };
                        Ok(ForcePushLeaseExecOutcome {
                            rejected_non_fast_forward: true,
                            diagnostic_output: final_diag,
                        })
                    }
                    ForcePushPorcelainVerdict::RemoteRejected { reason } => Err(
                        classify_remote_rejected_error(&exec, &reason, &ctx.operation_id),
                    ),
                    ForcePushPorcelainVerdict::UnexpectedOutcome {
                        reason,
                        partial_write,
                    } => {
                        let porcelain_incomplete =
                            parser_summary.is_protocol_incomplete(exec.stdout_stream_incomplete);
                        if !exec.output.success
                            && !partial_write
                            && !porcelain_incomplete
                            && !parser_summary.saw_any_porcelain_or_protocol_anomaly()
                        {
                            // 网络/认证/外部锁等未产生 porcelain 记录且输出流完整无异常的常规同步失败走统一错误分类
                            return Err(classify_sync_error(
                                &exec,
                                &ctx.git_dir,
                                &ctx.operation_id,
                                "git push --force-with-lease",
                            ));
                        }
                        let reason_code = if porcelain_incomplete {
                            "porcelain_stream_incomplete"
                        } else if partial_write {
                            "partial_force_push_outcome"
                        } else {
                            "unexpected_force_push_porcelain"
                        };
                        Err(AppError::git_error(
                            reason,
                            exec.output.status_code,
                            if diagnostic_output.is_empty() {
                                None
                            } else {
                                Some(diagnostic_output)
                            },
                            Some(ctx.operation_id.clone()),
                            None,
                            None,
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": reason_code,
                            "partialWrite": partial_write,
                            "porcelainIncomplete": porcelain_incomplete,
                            "stdoutTruncated": exec.stdout_truncated,
                            "stdoutStreamIncomplete": exec.stdout_stream_incomplete,
                            "totalRecordCount": parser_summary.total_record_count,
                            "malformedTabLineCount": parser_summary.malformed_tab_line_count,
                            "oversizedLineTruncated": parser_summary.oversized_line_truncated,
                            "nonUtf8Detected": parser_summary.non_utf8_detected,
                            "nulByteDetected": parser_summary.nul_byte_detected,
                            "unterminatedTrailingLine": parser_summary.unterminated_trailing_line,
                            "autoRetryAllowed": false,
                        })))
                    }
                }
            },
            move |push_exec, snapshot, rescan_err| async move {
                finalizer_for_post.mark_finalizing();
                #[cfg(test)]
                if let Some(hook) = before_post_publish_refs_hook {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行安全强推 before_post_publish_refs 测试钩子失败: {err}"
                        ))
                    })?;
                }
                // W3A-R2-P1-08：不可变原会话令牌贯穿引用树刷新与终态交付，绝不返回新代次引用树或误发 Completed
                let assembled = assemble_sync_response_in_write_lock(
                    handle,
                    &session_token_for_post,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                    push_exec.rejected_non_fast_forward,
                    false,
                    push_exec.diagnostic_output,
                    &emitter_for_post,
                )
                .await?;
                Ok(assembled)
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
