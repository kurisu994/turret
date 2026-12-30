//! 本地分支创建与重命名：支持 HEAD/指定起点、远端跟踪防漂移、可选检出与写前版本复核。

use super::branch_errors::{
    assemble_branch_response_in_write_lock, classify_branch_write_error_with_common_dir,
};
use super::branch_ref_check::{
    classify_post_checkout_hook_failure_if_applicable, create_branch_trace2_path,
    read_exact_ref_oid_with_cancel, resolve_commit_oid_cancellable,
};
#[cfg(test)]
use super::branch_remote_track::TrackedConfigStepHook;
use super::branch_remote_track::{
    configure_and_verify_tracked_branch, ensure_no_preexisting_branch_tracking_config,
    finalize_tracked_branch_create_cancellation, resolve_trackable_remote_branch_ref,
    verify_remote_ref_unchanged_before_write,
};
use super::branch_validate::{
    capture_active_branch_session, exact_ref_exists, list_local_branch_ref_names,
    normalize_local_branch_name, validate_branch_create_request, validate_branch_rename_request,
    verify_branch_name_with_git,
};
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, compute_index_fingerprint_async,
    ensure_no_external_index_lock, path_for_git_env, probe_state_async, verify_request_repo_id,
    verify_write_context_identity_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::{
    sanitize_json_value, AppError, BranchCreateRequest, BranchOperationResponse,
    BranchRenameRequest, HeadKind, RepoOperationKind,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;
#[cfg(test)]
use std::sync::Arc;

/// 测试专用写前注入钩子（在远端起点校验完成后、执行写前复核与建分支前调用，用于可控复现外部引用漂移/符号引用替换竞态）
#[cfg(test)]
pub(super) type BranchCreatePreWriteHook = Arc<dyn Fn() + Send + Sync>;

/// 测试专用建分支多阶段屏障钩子集合（写前复核前、建分支完成后、首项配置写入后、写后核验前）
#[cfg(test)]
#[derive(Default)]
pub(super) struct BranchCreateTestHooks {
    pub pre_write_hook: Option<BranchCreatePreWriteHook>,
    pub post_branch_create_hook: Option<BranchCreatePreWriteHook>,
    pub after_remote_config_hook: Option<TrackedConfigStepHook>,
    pub after_merge_config_hook: Option<TrackedConfigStepHook>,
}

/// 为 `post-checkout` Hook 失败错误附加跟踪模式上游尚未配置标记，确保调用方如实得知部分写入状态
fn annotate_hook_error_for_unconfigured_upstream(
    mut err: AppError,
    branch_name: &str,
    expected_upstream: &str,
) -> AppError {
    err.message = format!(
        "{}；因 post-checkout Hook 失败已中止上游配置（分支 '{branch_name}' 尚未关联上游 '{expected_upstream}'，请勿重复创建分支）",
        err.message
    );
    let mut map = match err.details.take() {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(other) => {
            let mut wrapper = serde_json::Map::new();
            wrapper.insert("previousDetails".to_string(), other);
            wrapper
        }
        None => serde_json::Map::new(),
    };
    map.insert("partialWrite".to_string(), serde_json::Value::Bool(true));
    map.insert(
        "upstreamConfigured".to_string(),
        serde_json::Value::Bool(false),
    );
    map.insert(
        "expectedUpstream".to_string(),
        serde_json::Value::String(expected_upstream.to_string()),
    );
    err.details = Some(sanitize_json_value(serde_json::Value::Object(map)));
    err
}

/// 在单仓串行写队列内创建本地分支（支持可选完整/短 `start_point`、远端跟踪防漂移与 `checkout_after_create`；
/// 冻结解析后的起点提交 OID、启用 `--no-overwrite-ignore` 防覆盖忽略文件，主动检出保留前台认证交互并准确分类 `post-checkout` Hook 失败）
pub async fn branch_create(
    handle: &RepoHandle,
    request: BranchCreateRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    #[cfg(test)]
    {
        branch_create_with_hooks(handle, request, cancel, BranchCreateTestHooks::default()).await
    }
    #[cfg(not(test))]
    {
        branch_create_core(handle, request, cancel).await
    }
}

/// `branch_create` 测试快捷入口（仅注入写前屏障钩子，保持既有测试调用兼容）
#[cfg(test)]
pub(super) async fn branch_create_internal(
    handle: &RepoHandle,
    request: BranchCreateRequest,
    cancel: Option<&CancellationToken>,
    pre_write_hook: Option<BranchCreatePreWriteHook>,
) -> Result<BranchOperationResponse, AppError> {
    branch_create_with_hooks(
        handle,
        request,
        cancel,
        BranchCreateTestHooks {
            pre_write_hook,
            ..BranchCreateTestHooks::default()
        },
    )
    .await
}

/// `branch_create` 内部实现（测试构建支持注入写前/建分支后/配置间屏障钩子以确定性复现竞态）
#[cfg(test)]
pub(super) async fn branch_create_with_hooks(
    handle: &RepoHandle,
    request: BranchCreateRequest,
    cancel: Option<&CancellationToken>,
    test_hooks: BranchCreateTestHooks,
) -> Result<BranchOperationResponse, AppError> {
    branch_create_core(handle, request, cancel, test_hooks).await
}

/// `branch_create` 核心写锁执行逻辑
async fn branch_create_core(
    handle: &RepoHandle,
    request: BranchCreateRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] test_hooks: BranchCreateTestHooks,
) -> Result<BranchOperationResponse, AppError> {
    validate_branch_create_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "创建分支")?;

    let branch_name = request.name;
    let start_point = request.start_point;
    let checkout_after_create = request.checkout_after_create;
    let track_upstream = request.track_upstream;
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let op_id_for_post = operation_id;

    let outcome = Box::pin(handle.execute_write_for_session_with_post_publish(
            write_req,
            &session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git branch create cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if checkout_after_create
                    && (probe.operation_kind != RepoOperationKind::None || probe.conflict_count > 0)
                {
                    return Err(AppError::repo_conflict(
                        format!(
                            "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再创建并检出分支",
                            probe.operation_kind, probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }

                let pre_index_fp = if track_upstream {
                    Some(compute_index_fingerprint_async(&ctx.git_dir).await?)
                } else {
                    None
                };

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                verify_branch_name_with_git(&runner, &ctx, "name", &branch_name, &extra_envs)
                    .await?;

                let full_new_ref = state::full_local_branch_ref(&branch_name)?;
                let existing_heads =
                    list_local_branch_ref_names(&runner, &ctx, &extra_envs).await?;
                if existing_heads.contains(&full_new_ref) {
                    return Err(AppError::invalid_input(format!(
                        "本地分支 '{branch_name}' 已存在，拒绝覆盖"
                    )));
                }

                // R2-P1-07：Unborn HEAD 指向 `refs/heads/<branch_name>` 时，以不检出模式创建同名分支会静默激活 HEAD 变为 Normal，
                // 与“不检出”语义冲突且导致工作区/Index 与 HEAD 不一致，必须在写前直接拒绝。
                if probe.head_kind == HeadKind::Unborn && !checkout_after_create {
                    if let Some(unborn_branch) = probe
                        .head_branch
                        .as_deref()
                        .map(|raw| raw.strip_prefix("refs/heads/").unwrap_or(raw))
                    {
                        if unborn_branch == branch_name {
                            return Err(AppError::invalid_input(format!(
                                "当前仓库处于未出生（Unborn）状态且 HEAD 指向分支 '{unborn_branch}'，以不检出模式创建同名分支会改变 HEAD 状态；请勾选“创建后立即检出该分支”或更换其他分支名称"
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "unborn_head_same_name_requires_checkout",
                                "unbornHeadBranch": unborn_branch,
                                "checkoutAfterCreate": false,
                            })));
                        }
                    }
                }

                // R2-P0-01：跟踪模式写前检查本地配置是否已有残留或冲突的 branch.<name>.remote / merge，
                // 若存在任何预存配置则写前直接拒绝（不创建分支、不覆盖/删除用户原有配置）。
                if track_upstream {
                    ensure_no_preexisting_branch_tracking_config(
                        &runner,
                        &ctx,
                        &branch_name,
                        &extra_envs,
                    )
                    .await?;
                }

                // 区分两种起点解析路径：
                // 1) track_upstream == true：强制校验唯一有效 fetch refspec 映射并冻结目标提交 OID，彻底消除远端引用漂移窗口；
                // 2) track_upstream == false：沿用原有冻结目标提交 OID 逻辑，100% 保持原行为且消除同名标签歧义。
                let (tracked_remote, resolved_start_oid) = if track_upstream {
                    let raw_sp = start_point.as_deref().ok_or_else(|| {
                        AppError::invalid_input(
                            "创建本地跟踪分支时必须指定合法的远端跟踪分支起点（startPoint）",
                        )
                    })?;
                    let resolved =
                        resolve_trackable_remote_branch_ref(&runner, &ctx, raw_sp, &extra_envs)
                            .await?;
                    let oid = resolved.target_oid.clone();
                    (Some(resolved), oid)
                } else {
                    let oid = match start_point {
                        Some(sp) => {
                            if sp.starts_with("refs/")
                                && !exact_ref_exists(&runner, &ctx, &sp, &extra_envs).await?
                            {
                                return Err(AppError::invalid_input(format!(
                                    "起点引用 '{sp}' 不存在"
                                )));
                            }
                            resolve_commit_oid_cancellable(&runner, &ctx, &sp, &extra_envs)
                                .await?
                                .ok_or_else(|| {
                                    AppError::invalid_input(format!(
                                        "起点引用 '{sp}' 不存在或无法解析为有效提交"
                                    ))
                                })?
                        }
                        None => probe.head_oid.clone().ok_or_else(|| {
                            AppError::invalid_input(
                                "当前仓库处于未出生（Unborn）状态且尚无提交，无法基于 HEAD 创建分支",
                            )
                        })?,
                    };
                    (None, oid)
                };

                #[cfg(test)]
                if let Some(hook) = test_hooks.pre_write_hook {
                    tokio::task::spawn_blocking(move || hook())
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining branch_create pre-write test hook: {err}"
                            ))
                        })?;
                }

                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                if let Some(ref resolved) = tracked_remote {
                    verify_remote_ref_unchanged_before_write(&runner, &ctx, resolved, &extra_envs)
                        .await?;
                    // R2-P0-01：写前复核窗口再次确认无外部新写入的残留 branch.<name>.remote / merge
                    ensure_no_preexisting_branch_tracking_config(
                        &runner,
                        &ctx,
                        &branch_name,
                        &extra_envs,
                    )
                    .await?;
                }

                // R2-P1-01：使用 `<oid>^{commit}` 明确提交表达式，彻底防止 Git `repo_dwim_ref()`
                // 把 40/64 位裸十六进制 OID 二次重解释为同名本地分支而选错提交。
                let explicit_commit_start_expr = format!("{resolved_start_oid}^{{commit}}");

                if checkout_after_create {
                    // 两种模式均按冻结的不可变目标提交表达式 `<oid>^{commit}` 创建并检出，启用 `--no-overwrite-ignore` 保护忽略文件；
                    // 跟踪模式附加 `--no-track` 后再显式配置已唯一核验的上游，杜绝可变远端引用漂移与多远端歧义。
                    let mut args = vec![
                        OsString::from("-c"),
                        OsString::from("color.ui=false"),
                        OsString::from("-c"),
                        OsString::from("core.quotePath=false"),
                        OsString::from("-c"),
                        OsString::from("core.editor=true"),
                        OsString::from("checkout"),
                        OsString::from("--no-overwrite-ignore"),
                    ];
                    if tracked_remote.is_some() {
                        args.push(OsString::from("--no-track"));
                    }
                    args.push(OsString::from("-b"));
                    args.push(OsString::from(&branch_name));
                    args.push(OsString::from(&explicit_commit_start_expr));
                    args.push(OsString::from("--"));
                    let op_label = "git checkout -b";

                    let (_trace2_guard, trace2_path) =
                        create_branch_trace2_path("turret-branch-create-trace2").await?;
                    let mut cmd = build_write_git_command_with_auth_and_envs(
                        &runner,
                        &ctx,
                        &args,
                        true,
                        AuthMode::ForegroundInteractive,
                        &extra_envs,
                    )?;
                    cmd.env("GIT_TRACE2_EVENT", path_for_git_env(&trace2_path));

                    let output = runner
                        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                        .await?;
                    if output.cancelled {
                        if let Some(ref resolved) = tracked_remote {
                            let baseline_index_fp = pre_index_fp
                                .as_ref()
                                .expect("pre_index_fp captured when track_upstream is true");
                            return Err(finalize_tracked_branch_create_cancellation(
                                &runner,
                                &ctx,
                                &branch_name,
                                &full_new_ref,
                                resolved,
                                true,
                                &probe,
                                baseline_index_fp,
                                op_label,
                                &extra_envs,
                            )
                            .await);
                        }
                        return Err(AppError::cancelled(
                            Some(ctx.operation_id),
                            format!("{op_label} cancelled"),
                            None,
                            None,
                        ));
                    }
                    if !output.success {
                        if let Some(hook_err) = classify_post_checkout_hook_failure_if_applicable(
                            &ctx,
                            &output,
                            &trace2_path,
                            op_label,
                            probe.head_kind,
                            probe.head_branch.as_deref(),
                            probe.head_oid.as_deref(),
                            Some(branch_name.as_str()),
                            &resolved_start_oid,
                        )
                        .await
                        {
                            return Err(match tracked_remote.as_ref() {
                                Some(resolved) => annotate_hook_error_for_unconfigured_upstream(
                                    hook_err,
                                    &branch_name,
                                    &resolved.full_remote_ref,
                                ),
                                None => hook_err,
                            });
                        }
                        return Err(classify_branch_write_error_with_common_dir(
                            &output,
                            &ctx.git_dir,
                            Some(&ctx.common_dir),
                            &ctx.operation_id,
                            op_label,
                            None,
                        ));
                    }
                } else {
                    let mut args = vec![
                        OsString::from("-c"),
                        OsString::from("color.ui=false"),
                        OsString::from("-c"),
                        OsString::from("core.quotePath=false"),
                        OsString::from("branch"),
                    ];
                    if tracked_remote.is_some() {
                        args.push(OsString::from("--no-track"));
                    }
                    args.push(OsString::from("--"));
                    args.push(OsString::from(&branch_name));
                    args.push(OsString::from(&explicit_commit_start_expr));
                    let op_label = "git branch";

                    let cmd = build_write_git_command_with_auth_and_envs(
                        &runner,
                        &ctx,
                        &args,
                        false,
                        AuthMode::BackgroundNonInteractive,
                        &extra_envs,
                    )?;
                    let output = runner
                        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                        .await?;
                    if output.cancelled {
                        if let Some(ref resolved) = tracked_remote {
                            let baseline_index_fp = pre_index_fp
                                .as_ref()
                                .expect("pre_index_fp captured when track_upstream is true");
                            return Err(finalize_tracked_branch_create_cancellation(
                                &runner,
                                &ctx,
                                &branch_name,
                                &full_new_ref,
                                resolved,
                                false,
                                &probe,
                                baseline_index_fp,
                                op_label,
                                &extra_envs,
                            )
                            .await);
                        }
                        return Err(AppError::cancelled(
                            Some(ctx.operation_id),
                            format!("{op_label} cancelled"),
                            None,
                            None,
                        ));
                    }
                    if !output.success {
                        return Err(classify_branch_write_error_with_common_dir(
                            &output,
                            &ctx.git_dir,
                            Some(&ctx.common_dir),
                            &ctx.operation_id,
                            op_label,
                            None,
                        ));
                    }
                }

                #[cfg(test)]
                if let Some(hook) = test_hooks.post_branch_create_hook {
                    tokio::task::spawn_blocking(move || hook())
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining branch_create post-branch-create test hook: {err}"
                            ))
                        })?;
                }

                if let Some(ref resolved) = tracked_remote {
                    let baseline_index_fp = pre_index_fp
                        .as_ref()
                        .expect("pre_index_fp captured when track_upstream is true");
                    #[cfg(test)]
                    let after_remote_hook = test_hooks.after_remote_config_hook;
                    #[cfg(test)]
                    let after_merge_hook = test_hooks.after_merge_config_hook;
                    configure_and_verify_tracked_branch(
                        &runner,
                        &ctx,
                        &branch_name,
                        &full_new_ref,
                        resolved,
                        checkout_after_create,
                        &probe,
                        baseline_index_fp,
                        &extra_envs,
                        #[cfg(test)]
                        after_remote_hook,
                        #[cfg(test)]
                        after_merge_hook,
                    )
                    .await?;
                } else {
                    // R2-P1-01：普通非跟踪路径同样在写后核对新分支实际指向的提交 OID 与 HEAD 状态，防止静默选错目标提交
                    let actual_branch_oid = read_exact_ref_oid_with_cancel(
                        &runner,
                        &ctx,
                        &full_new_ref,
                        None,
                        &extra_envs,
                    )
                    .await?;
                    let post_probe = probe_state_async(
                        &ctx.worktree_root,
                        &ctx.env_state,
                        &ctx.git_env_overrides,
                    )
                    .await?;
                    let oid_ok =
                        actual_branch_oid.as_deref() == Some(resolved_start_oid.as_str());
                    let head_ok = if checkout_after_create {
                        post_probe.head_kind == HeadKind::Normal
                            && post_probe.head_branch.as_deref() == Some(branch_name.as_str())
                            && post_probe.head_oid.as_deref() == Some(resolved_start_oid.as_str())
                    } else {
                        post_probe.head_kind == probe.head_kind
                            && post_probe.head_branch == probe.head_branch
                            && post_probe.head_oid == probe.head_oid
                    };
                    if !(oid_ok && head_ok) {
                        return Err(AppError::stale_state(
                            format!(
                                "新分支 '{branch_name}' 写后目标提交核验不一致（预期 {}，实际 {}），请刷新后核对仓库状态",
                                resolved_start_oid,
                                actual_branch_oid.as_deref().unwrap_or("<missing>")
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "post_write_branch_verification_failed",
                            "writeSucceeded": actual_branch_oid.is_some(),
                            "partialWrite": actual_branch_oid.is_some(),
                            "verificationFailed": true,
                            "branchCreated": actual_branch_oid.is_some(),
                            "expectedOid": resolved_start_oid,
                            "actualOid": actual_branch_oid,
                            "checkoutAfterCreate": checkout_after_create,
                            "headKind": post_probe.head_kind,
                            "headBranch": post_probe.head_branch,
                            "headOid": post_probe.head_oid,
                        })));
                    }
                }
                Ok::<(), AppError>(())
            },
            move |(), snapshot, rescan_err| async move {
                assemble_branch_response_in_write_lock(
                    handle,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                )
                .await
            },
        ))
        .await?;

    Ok(outcome.value)
}

/// 在单仓串行写队列内安全重命名本地分支（支持 `old_name` 传入短名或 `refs/heads/<short>`；仅使用 `git branch -m --`，绝不使用 `-M` 覆盖已有分支）
pub async fn branch_rename(
    handle: &RepoHandle,
    request: BranchRenameRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    validate_branch_rename_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "重命名分支")?;

    let old_name = normalize_local_branch_name("oldName", &request.old_name)?;
    let new_name = request.new_name;
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone())
        .with_expected_versions(Some(request.expected_state_version), None);
    let op_id_for_post = operation_id;

    let outcome = Box::pin(handle.execute_write_for_session_with_post_publish(
        write_req,
        &session_token,
        cancel,
        move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git branch rename cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());
            verify_branch_name_with_git(&runner, &ctx, "oldName", &old_name, &extra_envs).await?;
            verify_branch_name_with_git(&runner, &ctx, "newName", &new_name, &extra_envs).await?;

            let full_old_ref = state::full_local_branch_ref(&old_name)?;
            let full_new_ref = state::full_local_branch_ref(&new_name)?;
            let existing_heads = list_local_branch_ref_names(&runner, &ctx, &extra_envs).await?;
            if !existing_heads.contains(&full_old_ref) {
                return Err(AppError::invalid_input(format!(
                    "待重命名的本地分支 '{old_name}' 不存在"
                )));
            }
            if existing_heads.contains(&full_new_ref) {
                return Err(AppError::invalid_input(format!(
                    "目标分支 '{new_name}' 已存在，禁止覆盖重命名"
                )));
            }

            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            let args = [
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("branch"),
                OsString::from("-m"),
                OsString::from("--"),
                OsString::from(&old_name),
                OsString::from(&new_name),
            ];
            let cmd = build_write_git_command_with_auth_and_envs(
                &runner,
                &ctx,
                &args,
                false,
                AuthMode::BackgroundNonInteractive,
                &extra_envs,
            )?;
            let output = runner
                .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                .await?;
            if output.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "git branch -m cancelled",
                    None,
                    None,
                ));
            }
            if !output.success {
                return Err(classify_branch_write_error_with_common_dir(
                    &output,
                    &ctx.git_dir,
                    Some(&ctx.common_dir),
                    &ctx.operation_id,
                    "git branch -m",
                    None,
                ));
            }
            Ok::<(), AppError>(())
        },
        move |(), snapshot, rescan_err| async move {
            assemble_branch_response_in_write_lock(handle, op_id_for_post, snapshot, rescan_err)
                .await
        },
    ))
    .await?;

    Ok(outcome.value)
}
