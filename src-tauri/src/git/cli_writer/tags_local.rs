//! Tags 本地写操作（12E.1，对应 c06 / c09）：
//! - `tag_create`：创建轻量、附注或 GPG/SSH 签名附注标签；
//!   - 严禁 `-f` 静默覆盖重名标签；
//!   - 强制绑定并复核 `expectedTargetOid` 变旧保护（W4A-R1-P1-08）；
//!   - `sign = false` 时显式传入 `-c tag.gpgSign=false` 与 `--no-sign`，彻底阻断仓库 `tag.gpgSign=true` 触发默认签名，写后核对创建类型与签名意图（W4A-R1-P1-11）；
//!   - 附注说明经 stdin `-F -` 与 `--cleanup=verbatim` 无损传递，并经 pre-spawn 守卫保护（W4A-R1-P1-16）；
//!   - 写后专项元数据复读失败时保留已确认创建结论并置 `refreshFailed = true`（W4A-R1-P1-07）；
//! - `tag_delete_local`：强制经 `git update-ref --no-deref -d refs/tags/<name> <expectedObjectOid>` 原子比较删除，绝不退回普通 `git tag -d`，绝不触碰远端或同名分支（W4A-R1-P1-08 / P1-16）。

use super::branch_ref_check::read_exact_ref_oid;
use super::process_stdin::run_command_with_stdin_file_with_pre_spawn;
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error,
    enrich_post_write_rescan_failure_with_status, enrich_spawned_abnormal_output_error,
    enrich_spawned_process_failure_error, ensure_active_wave3a_session,
    ensure_wave3a_session_before_delivery, expected_repo_oid_len, is_abnormal_spawned_write_output,
    read_direct_ref_oid_no_deref_readonly, verify_handle_live_identity_async, DirectRefOidState,
    WriteCompletionStatus,
};
use super::write_errors::classify_git_write_error;
use super::write_support::{
    build_readonly_aux_git_command, build_write_git_command_with_auth_and_envs, check_cancelled,
    ensure_no_external_index_lock, verify_request_repo_id,
};
use super::{AUX_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{read_tags_readonly_for_binding, GitRepoBinding};
use crate::ipc::{
    sanitize_diagnostic, validate_tag_create_request, validate_tag_delete_local_request, AppError,
    TagCreateRequest, TagCreateResponse, TagDeleteLocalRequest, TagDeleteLocalResponse, TagEntry,
    TagKind, TagSignatureStatus,
};
use crate::platform::{AuthMode, ExclusiveTempDir};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::ffi::OsString;
use std::fs::{self, File};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 测试专用确定性钩子（用于在写前启动窗口或写后复读前注入受控条件，验证 W4A-R1-P1-07 / P1-16）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TagLocalWriteTestHooks {
    pub before_primary_write_spawn: Option<Box<dyn FnOnce() + Send>>,
    pub before_post_write_metadata_read: Option<Box<dyn FnOnce() + Send>>,
    pub inject_post_write_metadata_read_error: Option<String>,
}

#[cfg(not(test))]
#[derive(Default)]
struct TagLocalWriteTestHooks {}

/// 借助原生 `git check-ref-format refs/tags/<name>` 二次核验标签名合法性
async fn verify_tag_name_with_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tag_name: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let full_ref = format!("refs/tags/{tag_name}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("check-ref-format"),
        OsString::from(full_ref),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "校验标签名称格式已取消",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::invalid_input(format!(
            "标签名称 '{tag_name}' 不符合 Git 引用命名规范"
        )));
    }
    Ok(())
}

/// 将创建标签的目标引用完整解引用为最终对象 OID（递归剥离所有嵌套附注标签，兼容 commit/tree/blob，拒绝不存在目标）
async fn resolve_tag_target_oid_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    target_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    let peeled_spec = format!("{target_ref}^{{}}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--no-replace-objects"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("--quiet"),
        OsString::from(&peeled_spec),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "解析标签目标对象已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::invalid_input(format!(
            "标签目标 '{target_ref}' 不存在或无法解析为有效 Git 对象"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "tag_target_not_found",
            "targetRef": target_ref,
        })));
    }
    let text = out.stdout_lossy();
    let trimmed = text.trim();
    if matches!(trimmed.len(), 40 | 64) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(AppError::invalid_input(format!(
            "标签目标 '{target_ref}' 解析结果不是有效的对象 OID"
        )))
    }
}

/// 准备传递给 `git tag -F - --cleanup=verbatim` 的原始消息字节（确保以 `\n` 结尾使 GPG/SSH 签名块位于独立行首）
fn prepare_tag_message_stdin_bytes(raw_message: &str) -> Vec<u8> {
    let mut bytes = raw_message.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes
}

/// 创建本地标签（便捷入口，默认捕获当前活跃会话令牌）
pub async fn tag_create(
    handle: &RepoHandle,
    request: TagCreateRequest,
    cancel: Option<&CancellationToken>,
) -> Result<TagCreateResponse, AppError> {
    let session_token = handle.session_token();
    tag_create_for_session(handle, &session_token, request, cancel).await
}

/// 测试专用入口：支持在 `tag_create` 启动前或写后复读前注入钩子
#[cfg(test)]
pub(crate) async fn tag_create_for_session_with_hooks(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagCreateRequest,
    cancel: Option<&CancellationToken>,
    hooks: TagLocalWriteTestHooks,
) -> Result<TagCreateResponse, AppError> {
    tag_create_internal(handle, session_token, request, cancel, hooks).await
}

/// 在不可变会话令牌与单仓写队列约束下创建本地轻量、附注或签名附注标签（12E.1）
pub async fn tag_create_for_session(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagCreateRequest,
    cancel: Option<&CancellationToken>,
) -> Result<TagCreateResponse, AppError> {
    tag_create_internal(
        handle,
        session_token,
        request,
        cancel,
        TagLocalWriteTestHooks::default(),
    )
    .await
}

async fn tag_create_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagCreateRequest,
    cancel: Option<&CancellationToken>,
    hooks: TagLocalWriteTestHooks,
) -> Result<TagCreateResponse, AppError> {
    validate_tag_create_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "创建标签",
    )?;

    let op_id = request.operation_id.clone();
    let tag_name = request.name.clone();
    let target_ref = request.target_ref.clone();
    let expected_target_oid = request.expected_target_oid.to_ascii_lowercase();
    let kind = request.kind;
    let message = request.message.clone();
    let sign = request.sign;
    let signing_key = request.signing_key.clone();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(op_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let session_for_post = Arc::clone(session_token);
    let handle_ref = handle;

    #[cfg(test)]
    let hook_before_spawn = hooks.before_primary_write_spawn;
    #[cfg(test)]
    let hook_before_post_read = hooks.before_post_write_metadata_read;
    #[cfg(test)]
    let injected_post_read_err = hooks.inject_post_write_metadata_read_error;
    #[cfg(not(test))]
    let _ = hooks;

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "创建标签已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "创建标签",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let repo_oid_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
                if expected_target_oid.len() != repo_oid_len {
                    return Err(AppError::invalid_input(format!(
                        "expectedTargetOid 哈希长度与当前仓库对象格式不匹配（仓库要求 {repo_oid_len} 位十六进制 OID）"
                    )));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                verify_tag_name_with_git(&runner, &ctx, &tag_name, &extra_envs).await?;

                // 1. 严禁重名覆盖（禁止 `-f`）
                let full_tag_ref = format!("refs/tags/{tag_name}");
                if read_exact_ref_oid(&runner, &ctx, &full_tag_ref, &extra_envs)
                    .await?
                    .is_some()
                {
                    return Err(AppError::invalid_input(format!(
                        "标签 '{tag_name}' 已存在，禁止静默覆盖"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "tag_already_exists",
                        "tagName": tag_name,
                    })));
                }

                // 2. 强校验目标对象 OID 与已确认快照 `expectedTargetOid` 严格一致（W4A-R1-P1-08）
                let resolved_target_oid = resolve_tag_target_oid_in_write_lock(
                    &runner,
                    &ctx,
                    &target_ref,
                    &extra_envs,
                )
                .await?;
                if resolved_target_oid != expected_target_oid {
                    return Err(AppError::stale_state(
                        format!(
                            "目标 '{target_ref}' 指向的对象已漂移（预期 {expected_target_oid}，实际 {resolved_target_oid}），已拒绝创建标签"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "tag_target_oid_drifted",
                        "targetRef": target_ref,
                        "expectedTargetOid": expected_target_oid,
                        "actualTargetOid": resolved_target_oid,
                    })));
                }

                // 3. 构造独立 argv 执行 `git tag`（传入冻结的 resolved_target_oid；sign=false 显式传 `-c tag.gpgSign=false` 与 `--no-sign`，W4A-R1-P1-11）
                let mut args = vec![
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("-c"),
                    OsString::from("core.editor=true"),
                ];
                if !sign {
                    args.push(OsString::from("-c"));
                    args.push(OsString::from("tag.gpgSign=false"));
                }
                args.push(OsString::from("tag"));

                let auth_mode = if sign {
                    AuthMode::ForegroundInteractive
                } else {
                    AuthMode::BackgroundNonInteractive
                };

                #[cfg(test)]
                if let Some(h) = hook_before_spawn {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!("执行 tag_create 测试钩子失败: {err}"))
                    })?;
                }

                let spawned = AtomicBool::new(false);
                let out = match kind {
                    TagKind::Lightweight => {
                        args.push(OsString::from("--no-sign"));
                        args.push(OsString::from("--"));
                        args.push(OsString::from(&tag_name));
                        args.push(OsString::from(&resolved_target_oid));
                        let mut cmd = build_write_git_command_with_auth_and_envs(
                            &runner,
                            &ctx,
                            &args,
                            true,
                            auth_mode,
                            &extra_envs,
                        )?;
                        cmd.env("LC_ALL", "C").env("LANG", "C");
                        runner
                            .run_command_tracking_spawn_with_post_spawn(
                                cmd,
                                ctx.cancel.as_ref(),
                                Some(WRITE_GIT_TIMEOUT),
                                Some(&spawned),
                                || {
                                    check_cancelled(
                                        ctx.cancel.as_ref(),
                                        &ctx.operation_id,
                                        "创建标签已取消",
                                    )?;
                                    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                                    acquire_wave3a_spawn_permit(
                                        handle_ref,
                                        session_token,
                                        &ctx,
                                        "创建标签",
                                    )
                                },
                                || {},
                            )
                            .await
                            .map_err(|err| {
                                enrich_spawned_process_failure_error(
                                    err,
                                    &ctx.operation_id,
                                    "创建标签",
                                    "tag_create",
                                    spawned.load(Ordering::Acquire),
                                    None,
                                )
                            })?
                    }
                    TagKind::Annotated => {
                        if sign {
                            if let Some(ref key) = signing_key {
                                args.push(OsString::from("-u"));
                                args.push(OsString::from(key));
                            } else {
                                args.push(OsString::from("-s"));
                            }
                        } else {
                            args.push(OsString::from("-a"));
                            args.push(OsString::from("--no-sign"));
                        }
                        args.push(OsString::from("--cleanup=verbatim"));
                        args.push(OsString::from("-F"));
                        args.push(OsString::from("-"));
                        args.push(OsString::from("--"));
                        args.push(OsString::from(&tag_name));
                        args.push(OsString::from(&resolved_target_oid));

                        let msg_bytes =
                            prepare_tag_message_stdin_bytes(message.as_deref().unwrap_or_default());
                        let (_tmp_dir, stdin_file) = tokio::task::spawn_blocking(move || {
                            let dir = ExclusiveTempDir::new("turret-tag-msg").map_err(|err| {
                                AppError::io_error(format!("创建标签说明临时目录失败: {err}"))
                            })?;
                            let path = dir.path().join("tag-message.txt");
                            fs::write(&path, &msg_bytes).map_err(|err| {
                                AppError::io_error(format!("写入标签说明临时文件失败: {err}"))
                            })?;
                            let file = File::open(&path).map_err(|err| {
                                AppError::io_error(format!("打开标签说明临时文件失败: {err}"))
                            })?;
                            Ok::<(ExclusiveTempDir, File), AppError>((dir, file))
                        })
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!("等待标签说明临时文件任务失败: {err}"))
                        })??;

                        let mut cmd = build_write_git_command_with_auth_and_envs(
                            &runner,
                            &ctx,
                            &args,
                            true,
                            auth_mode,
                            &extra_envs,
                        )?;
                        cmd.env("LC_ALL", "C").env("LANG", "C");
                        run_command_with_stdin_file_with_pre_spawn(
                            &ctx.env_state,
                            cmd,
                            stdin_file,
                            ctx.cancel.as_ref(),
                            Some(WRITE_GIT_TIMEOUT),
                            Some(&spawned),
                            || {
                                check_cancelled(
                                    ctx.cancel.as_ref(),
                                    &ctx.operation_id,
                                    "创建标签已取消",
                                )?;
                                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                                acquire_wave3a_spawn_permit(
                                    handle_ref,
                                    session_token,
                                    &ctx,
                                    "创建标签",
                                )
                            },
                        )
                        .await
                        .map_err(|err| {
                            enrich_spawned_process_failure_error(
                                err,
                                &ctx.operation_id,
                                "创建标签",
                                "tag_create",
                                spawned.load(Ordering::Acquire),
                                None,
                            )
                        })?
                    }
                };

                let did_spawn = spawned.load(Ordering::Acquire);
                if out.cancelled {
                    return Err(build_cancelled_write_error(
                        &ctx.operation_id,
                        "创建标签",
                        did_spawn,
                    ));
                }
                if is_abnormal_spawned_write_output(&out) {
                    let diag = sanitize_diagnostic(out.stderr_lossy().trim());
                    return Err(enrich_spawned_abnormal_output_error(
                        &out,
                        &ctx.operation_id,
                        if sign { "git tag -s" } else { "git tag" },
                        "创建标签",
                        "tag_create",
                        did_spawn,
                        (!diag.is_empty()).then_some(diag),
                        None,
                    ));
                }
                if !out.success {
                    return Err(classify_git_write_error(
                        &out,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        if sign { "git tag -s" } else { "git tag" },
                    ));
                }

                #[cfg(test)]
                if let Some(h) = hook_before_post_read {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 tag_create 写后复读前测试钩子失败: {err}"
                        ))
                    })?;
                }

                // 4. 写后只读回读刚创建的完整 `TagEntry`，核对创建类型与签名意图；
                //    若专项元数据复读失败则保留已确认写入成功结论并置 refresh_failed=true（W4A-R1-P1-07 / P1-11）
                let binding = GitRepoBinding::from_write_context(&ctx);
                #[cfg(test)]
                let post_tag_res = if let Some(err_msg) = injected_post_read_err {
                    Err(AppError::io_error(err_msg))
                } else {
                    read_tags_readonly_for_binding(&runner, &binding, Some(&full_tag_ref), sign)
                        .await
                };
                #[cfg(not(test))]
                let post_tag_res =
                    read_tags_readonly_for_binding(&runner, &binding, Some(&full_tag_ref), sign)
                        .await;
                let (created_tag, meta_refresh_err): (Option<TagEntry>, Option<String>) =
                    match post_tag_res {
                        Ok(mut list) => match list.pop() {
                            Some(entry) => {
                                // W4A-R1-P1-11：核对实际创建类型与签名意图严格符合请求
                                let intent_mismatch = match (kind, sign) {
                                    (TagKind::Lightweight, _) => {
                                        entry.kind != TagKind::Lightweight
                                            || entry.signature_status != TagSignatureStatus::Unsigned
                                    }
                                    (TagKind::Annotated, false) => {
                                        entry.kind != TagKind::Annotated
                                            || entry.signature_status != TagSignatureStatus::Unsigned
                                    }
                                    (TagKind::Annotated, true) => {
                                        entry.kind != TagKind::Annotated
                                            || entry.signature_status == TagSignatureStatus::Unsigned
                                    }
                                };
                                if intent_mismatch {
                                    return Err(AppError::git_error(
                                        format!(
                                            "标签 '{tag_name}' 写后核对与请求类型或签名意图不一致（预期 kind={kind:?}, sign={sign}，实际 kind={:?}, signature={:?}）",
                                            entry.kind, entry.signature_status
                                        ),
                                        None,
                                        None,
                                        Some(ctx.operation_id.clone()),
                                        None,
                                        None,
                                    )
                                    .with_sanitized_details(serde_json::json!({
                                        "reason": "tag_create_intent_mismatch",
                                        "tagName": tag_name,
                                        "autoRetryAllowed": false,
                                    })));
                                }
                                (Some(entry), None)
                            }
                            None => (
                                None,
                                Some(format!(
                                    "标签 '{tag_name}' 已执行创建，但写后未能读回引用元数据"
                                )),
                            ),
                        },
                        Err(err) => {
                            let clean = sanitize_diagnostic(&err.message);
                            let msg = if clean.trim().is_empty() {
                                format!("标签 '{tag_name}' 已创建成功，但写后刷新标签元数据失败")
                            } else {
                                format!(
                                    "标签 '{tag_name}' 已创建成功，但写后刷新标签元数据失败：{clean}"
                                )
                            };
                            (None, Some(msg))
                        }
                    };

                Ok((tag_name, created_tag, meta_refresh_err))
            },
            move |(created_tag_name, created_tag, meta_refresh_err), snapshot, rescan_err| async move {
                let known = serde_json::json!({
                    "tagName": created_tag_name,
                    "objectOid": created_tag.as_ref().map(|t| t.object_oid.as_str()),
                    "targetOid": created_tag.as_ref().map(|t| t.target_oid.as_str()),
                    "kind": created_tag.as_ref().map(|t| t.kind),
                    "metadataRefreshFailed": meta_refresh_err.is_some(),
                });
                ensure_wave3a_session_before_delivery(
                    handle,
                    &session_for_post,
                    &op_id,
                    "tag_create",
                    "创建标签",
                    WriteCompletionStatus::Succeeded,
                    known.clone(),
                    rescan_err.as_ref(),
                    meta_refresh_err.as_deref(),
                )?;
                if let Some(err) = rescan_err {
                    return Err(enrich_post_write_rescan_failure_with_status(
                        err,
                        &op_id,
                        &snapshot,
                        "tag_create",
                        WriteCompletionStatus::Succeeded,
                        known,
                        meta_refresh_err.as_deref(),
                    ));
                }
                let refresh_failed = meta_refresh_err.is_some();
                let resp = TagCreateResponse {
                    operation_id: op_id,
                    snapshot: snapshot.clone(),
                    created_tag_name,
                    created_tag,
                    refresh_failed,
                    refresh_error: meta_refresh_err,
                };
                Ok((resp, snapshot))
            },
        )
        .await?;

    Ok(outcome.value)
}

/// 删除本地标签（便捷入口，默认捕获当前活跃会话令牌）
pub async fn tag_delete_local(
    handle: &RepoHandle,
    request: TagDeleteLocalRequest,
    cancel: Option<&CancellationToken>,
) -> Result<TagDeleteLocalResponse, AppError> {
    let session_token = handle.session_token();
    tag_delete_local_for_session(handle, &session_token, request, cancel).await
}

/// 测试专用入口：支持在 `tag_delete_local` 启动前注入钩子
#[cfg(test)]
pub(crate) async fn tag_delete_local_for_session_with_hooks(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagDeleteLocalRequest,
    cancel: Option<&CancellationToken>,
    hooks: TagLocalWriteTestHooks,
) -> Result<TagDeleteLocalResponse, AppError> {
    tag_delete_local_internal(handle, session_token, request, cancel, hooks).await
}

/// 在不可变会话令牌与单仓写队列约束下删除本地标签（12E.1：强制 `update-ref --no-deref -d` 原子比较删除，绝不碰远端或同名分支）
pub async fn tag_delete_local_for_session(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagDeleteLocalRequest,
    cancel: Option<&CancellationToken>,
) -> Result<TagDeleteLocalResponse, AppError> {
    tag_delete_local_internal(
        handle,
        session_token,
        request,
        cancel,
        TagLocalWriteTestHooks::default(),
    )
    .await
}

async fn tag_delete_local_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: TagDeleteLocalRequest,
    cancel: Option<&CancellationToken>,
    hooks: TagLocalWriteTestHooks,
) -> Result<TagDeleteLocalResponse, AppError> {
    validate_tag_delete_local_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "删除本地标签",
    )?;

    let op_id = request.operation_id.clone();
    let tag_name = request.name.clone();
    let expected_object_oid = request.expected_object_oid.to_ascii_lowercase();
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(op_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let session_for_post = Arc::clone(session_token);
    let handle_ref = handle;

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
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "删除本地标签已取消")?;
                ensure_active_wave3a_session(
                    handle_ref,
                    session_token,
                    &ctx.repo_id,
                    &ctx.operation_id,
                    "删除本地标签",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let repo_oid_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
                if expected_object_oid.len() != repo_oid_len {
                    return Err(AppError::invalid_input(format!(
                        "expectedObjectOid 哈希长度与当前仓库对象格式不匹配（仓库要求 {repo_oid_len} 位十六进制 OID）"
                    )));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let full_tag_ref = format!("refs/tags/{tag_name}");
                // W4A-R4-P1-01：使用标准只读 Git 精确读取直接标签 OID（兼容 files 与 reftable，禁止解引用符号引用）
                let actual_oid = match read_direct_ref_oid_no_deref_readonly(
                    &runner,
                    &ctx,
                    &full_tag_ref,
                    &extra_envs,
                )
                .await?
                {
                    DirectRefOidState::Direct(oid) => oid,
                    DirectRefOidState::Missing => {
                        return Err(AppError::invalid_input(format!(
                            "本地标签 '{tag_name}' 不存在，无法删除"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "tag_not_found",
                            "tagName": tag_name,
                        })));
                    }
                    DirectRefOidState::Symbolic(sym_target) => {
                        return Err(AppError::stale_state(
                            format!(
                                "本地标签 '{tag_name}' 是符号引用（指向 '{}'），禁止解引用按普通直接标签删除",
                                sanitize_diagnostic(&sym_target)
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "tag_is_symbolic_ref",
                            "tagName": tag_name,
                        })));
                    }
                };

                if actual_oid != expected_object_oid {
                    return Err(AppError::stale_state(
                        format!(
                            "本地标签 '{tag_name}' 指向的对象已变更（预期 {expected_object_oid}，实际 {actual_oid}），已拒绝删除"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "tag_object_oid_drifted",
                        "tagName": tag_name,
                        "expectedObjectOid": expected_object_oid,
                        "actualObjectOid": actual_oid,
                    })));
                }

                #[cfg(test)]
                if let Some(h) = hook_before_spawn {
                    tokio::task::spawn_blocking(h).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 tag_delete_local 测试钩子失败: {err}"
                        ))
                    })?;
                }

                // W4A-R4-P1-01：启动删除前再次经标准只读 Git 复核直接标签 OID 未漂移且未变为符号引用（天然兼容 files 与 reftable）
                match read_direct_ref_oid_no_deref_readonly(
                    &runner,
                    &ctx,
                    &full_tag_ref,
                    &extra_envs,
                )
                .await?
                {
                    DirectRefOidState::Direct(live_oid) if live_oid == expected_object_oid => {}
                    _ => {
                        return Err(AppError::stale_state(
                            format!("启动删除前检测到本地标签 '{tag_name}' 已发生并发变更或变为符号引用，已中止删除"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                }

                // W4A-R1-P1-08：强制统一使用 `git update-ref --no-deref -d refs/tags/<name> <expectedObjectOid>` 原子比较删除
                let args: Vec<OsString> = vec![
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from("-d"),
                    OsString::from(&full_tag_ref),
                    OsString::from(&expected_object_oid),
                ];

                let mut cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    true,
                    AuthMode::BackgroundNonInteractive,
                    &extra_envs,
                )?;
                cmd.env("LC_ALL", "C").env("LANG", "C");

                let spawned = AtomicBool::new(false);
                let out = runner
                    .run_command_tracking_spawn_with_post_spawn(
                        cmd,
                        ctx.cancel.as_ref(),
                        Some(WRITE_GIT_TIMEOUT),
                        Some(&spawned),
                        || {
                            check_cancelled(
                                ctx.cancel.as_ref(),
                                &ctx.operation_id,
                                "删除本地标签已取消",
                            )?;
                            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                            acquire_wave3a_spawn_permit(
                                handle_ref,
                                session_token,
                                &ctx,
                                "删除本地标签",
                            )
                        },
                        || {},
                    )
                    .await
                    .map_err(|err| {
                        enrich_spawned_process_failure_error(
                            err,
                            &ctx.operation_id,
                            "删除本地标签",
                            "tag_delete_local",
                            spawned.load(Ordering::Acquire),
                            None,
                        )
                    })?;

                let did_spawn = spawned.load(Ordering::Acquire);
                if out.cancelled {
                    return Err(build_cancelled_write_error(
                        &ctx.operation_id,
                        "删除本地标签",
                        did_spawn,
                    ));
                }
                if is_abnormal_spawned_write_output(&out) {
                    let diag = sanitize_diagnostic(out.stderr_lossy().trim());
                    return Err(enrich_spawned_abnormal_output_error(
                        &out,
                        &ctx.operation_id,
                        "git update-ref -d",
                        "删除本地标签",
                        "tag_delete_local",
                        did_spawn,
                        (!diag.is_empty()).then_some(diag),
                        None,
                    ));
                }
                if !out.success {
                    let stderr_lower = out.stderr_lossy().to_ascii_lowercase();
                    if stderr_lower.contains("is at") && stderr_lower.contains("but expected") {
                        return Err(AppError::stale_state(
                            format!("本地标签 '{tag_name}' 在删除瞬间已被并发修改，原子删除已拒绝"),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "tag_object_oid_drifted",
                            "tagName": tag_name,
                        })));
                    }
                    return Err(classify_git_write_error(
                        &out,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git update-ref -d",
                    ));
                }

                Ok((tag_name, actual_oid))
            },
            move |(deleted_tag_name, deleted_object_oid), snapshot, rescan_err| async move {
                let known = serde_json::json!({
                    "deletedTagName": deleted_tag_name,
                    "deletedObjectOid": deleted_object_oid,
                });
                ensure_wave3a_session_before_delivery(
                    handle,
                    &session_for_post,
                    &op_id,
                    "tag_delete_local",
                    "删除本地标签",
                    WriteCompletionStatus::Succeeded,
                    known.clone(),
                    rescan_err.as_ref(),
                    None,
                )?;
                if let Some(err) = rescan_err {
                    return Err(enrich_post_write_rescan_failure_with_status(
                        err,
                        &op_id,
                        &snapshot,
                        "tag_delete_local",
                        WriteCompletionStatus::Succeeded,
                        known,
                        None,
                    ));
                }
                let resp = TagDeleteLocalResponse {
                    operation_id: op_id,
                    snapshot: snapshot.clone(),
                    deleted_tag_name,
                    deleted_object_oid,
                };
                Ok((resp, snapshot))
            },
        )
        .await?;

    Ok(outcome.value)
}
