//! 分支检出与合并/变基操作执行、目标解析及错误响应装配。

use super::branch_errors::{assemble_branch_response_in_write_lock, classify_branch_write_error};
use super::branch_ref_check::{
    classify_post_checkout_hook_failure_if_applicable, create_branch_trace2_path,
    read_exact_ref_oid, resolve_commit_oid_cancellable,
};
use super::branch_validate::{
    capture_active_branch_session, exact_ref_exists, validate_merge_branch_request,
    validate_rebase_branch_request,
};
use super::ignored_tree_check::{
    verify_ignored_worktree_safe_for_operation, IgnoredProtectionMode,
};
use super::ignored_worktree::{
    collect_ignored_untracked_worktree_paths, detect_effective_rebase_merges_for_sync,
};
use super::sync_remote::read_git_config_value_for_sync;
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error, enrich_spawned_abnormal_output_error,
    enrich_spawned_process_failure_error, is_abnormal_spawned_write_output,
    verify_handle_live_identity_async,
};
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, probe_state_async, verify_request_repo_id,
    verify_write_context_identity_async,
};
use super::{COMMIT_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::{
    sanitize_diagnostic, validate_checkout_ref_request, validate_plain_branch_name, AppError,
    BranchOperationResponse, CheckoutRefRequest, HeadKind, MergeBranchRequest, RebaseBranchRequest,
    RefSelectionIntent, RepoOperationKind,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 检出目标解析结果（区分附着本地分支与分离头检出远端分支/标签/提交）
enum ResolvedCheckoutTarget {
    LocalBranch {
        short_name: String,
        target_oid: String,
    },
    DetachedCommit(String),
}

/// 在单仓串行写队列内显式检出目标引用（仅允许 `RefSelectionIntent::Checkout`，拒绝 `BrowseHistory`；
/// 本地分支使用 `git switch --no-overwrite-ignore -- <short>` 彻底消歧同名标签，远端/标签/提交冻结 OID 并使用 `git checkout --no-overwrite-ignore --detach <oid> --`；
/// 标签检出强制要求绑定确认时最终解引用的 `expectedTargetOid`（W4A-R1-P1-08），启动边界持有 `acquire_wave3a_spawn_permit`（W4A-R1-P1-16）；
/// 主动检出保留前台认证交互并准确分类 `post-checkout` Hook 失败，绝不使用 `--force`）
pub async fn checkout_ref(
    handle: &RepoHandle,
    request: CheckoutRefRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    checkout_ref_internal(handle, request, cancel, None).await
}

/// 测试专用入口：支持在 `checkout_ref` 创建 Trace2 后、紧邻子进程 spawn 前注入受控窗口（验证 W4A-R1-P1-16）
#[cfg(test)]
pub(crate) async fn checkout_ref_with_before_spawn_hook(
    handle: &RepoHandle,
    request: CheckoutRefRequest,
    cancel: Option<&CancellationToken>,
    before_spawn_hook: Box<dyn FnOnce() + Send>,
) -> Result<BranchOperationResponse, AppError> {
    checkout_ref_internal(handle, request, cancel, Some(before_spawn_hook)).await
}

async fn checkout_ref_internal(
    handle: &RepoHandle,
    request: CheckoutRefRequest,
    cancel: Option<&CancellationToken>,
    before_spawn_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<BranchOperationResponse, AppError> {
    validate_checkout_ref_request(&request)?;
    if request.intent != RefSelectionIntent::Checkout {
        return Err(AppError::invalid_input(
            "检出写命令 intent 仅允许 Checkout，禁止传入只读浏览意图 BrowseHistory",
        ));
    }
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "检出引用")?;
    let session_token_for_write = Arc::clone(&session_token);
    let handle_ref = handle;

    let target_ref = request.target_ref;
    let expected_target_oid = request
        .expected_target_oid
        .as_deref()
        .map(str::to_ascii_lowercase);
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
                    "git checkout cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_handle_live_identity_async(handle_ref, &ctx).await?;

                let probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if probe.operation_kind != RepoOperationKind::None || probe.conflict_count > 0 {
                    return Err(AppError::repo_conflict(
                        format!(
                            "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再检出引用",
                            probe.operation_kind, probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let resolved_target =
                    if let Some(short_branch) = target_ref.strip_prefix("refs/heads/") {
                        validate_plain_branch_name("targetRef", short_branch, true)?;
                        let target_oid =
                            read_exact_ref_oid(&runner, &ctx, &target_ref, &extra_envs)
                                .await?
                                .ok_or_else(|| {
                                    AppError::invalid_input(format!(
                                        "本地分支 '{short_branch}' 不存在"
                                    ))
                                })?;
                        ResolvedCheckoutTarget::LocalBranch {
                            short_name: short_branch.to_string(),
                            target_oid,
                        }
                    } else if target_ref.starts_with("refs/") {
                        if target_ref.starts_with("refs/tags/") && expected_target_oid.is_none() {
                            return Err(AppError::invalid_input(
                                "检出标签必须提供确认时最终解引用的 expectedTargetOid",
                            ));
                        }
                        if !exact_ref_exists(&runner, &ctx, &target_ref, &extra_envs).await? {
                            return Err(AppError::invalid_input(format!(
                                "目标引用 '{target_ref}' 不存在"
                            )));
                        }
                        let oid =
                            resolve_commit_oid_cancellable(&runner, &ctx, &target_ref, &extra_envs)
                                .await?
                                .ok_or_else(|| {
                                    AppError::invalid_input(format!(
                                        "目标引用 '{target_ref}' 未指向有效提交"
                                    ))
                                })?;
                        ResolvedCheckoutTarget::DetachedCommit(oid)
                    } else {
                        let local_branch_oid =
                            if validate_plain_branch_name("targetRef", &target_ref, true).is_ok() {
                                let full_ref = state::full_local_branch_ref(&target_ref)?;
                                read_exact_ref_oid(&runner, &ctx, &full_ref, &extra_envs).await?
                            } else {
                                None
                            };
                        if let Some(target_oid) = local_branch_oid {
                            ResolvedCheckoutTarget::LocalBranch {
                                short_name: target_ref,
                                target_oid,
                            }
                        } else {
                            // W4A-R1-P1-08：若短名（含 `tags/<name>` 简写）命中标签 `refs/tags/...` 且无同名本地分支，
                            // 禁止省略 `expectedTargetOid` 绕过目标提交绑定
                            let maybe_direct_tag_ref = format!("refs/tags/{target_ref}");
                            let maybe_tags_shorthand_ref = target_ref
                                .strip_prefix("tags/")
                                .filter(|rest| !rest.is_empty())
                                .map(|rest| format!("refs/tags/{rest}"));
                            let hits_tag = exact_ref_exists(
                                &runner,
                                &ctx,
                                &maybe_direct_tag_ref,
                                &extra_envs,
                            )
                            .await?
                                || match maybe_tags_shorthand_ref.as_deref() {
                                    Some(shorthand_ref) => {
                                        exact_ref_exists(&runner, &ctx, shorthand_ref, &extra_envs)
                                            .await?
                                    }
                                    None => false,
                                };
                            if hits_tag && expected_target_oid.is_none() {
                                return Err(AppError::invalid_input(format!(
                                    "检出标签 '{target_ref}' 必须携带确认时最终解引用的 expectedTargetOid，以防标签改指后检出非预期提交"
                                )));
                            }
                            let oid = resolve_commit_oid_cancellable(
                                &runner,
                                &ctx,
                                &target_ref,
                                &extra_envs,
                            )
                            .await?
                            .ok_or_else(|| {
                                AppError::invalid_input(format!(
                                    "目标引用 '{target_ref}' 不存在或无法解析为有效提交"
                                ))
                            })?;
                            ResolvedCheckoutTarget::DetachedCommit(oid)
                        }
                    };

                // W4A-R1-P1-08：若调用方绑定了确认快照提交 OID（检出标签必传），写锁内复核解析结果严格一致，漂移即返回 StaleState
                if let Some(ref exp_oid) = expected_target_oid {
                    let resolved_commit_oid = match &resolved_target {
                        ResolvedCheckoutTarget::LocalBranch { target_oid, .. } => {
                            target_oid.as_str()
                        }
                        ResolvedCheckoutTarget::DetachedCommit(oid) => oid.as_str(),
                    };
                    if !resolved_commit_oid.eq_ignore_ascii_case(exp_oid) {
                        return Err(AppError::stale_state(
                            format!(
                                "待检出目标指向的提交已漂移（预期 {exp_oid}，实际 {resolved_commit_oid}），已拒绝检出，请刷新后重试"
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "checkout_target_oid_drifted",
                            "expectedTargetOid": exp_oid,
                            "actualTargetOid": resolved_commit_oid,
                        })));
                    }
                }

                verify_handle_live_identity_async(handle_ref, &ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                // 本地分支用 `git switch --no-overwrite-ignore -- <short>` 彻底消歧同名标签；
                // 非本地分支用 `git checkout --no-overwrite-ignore --detach <oid> --` 冻结目标提交；
                // 严禁使用 `--force` / `-f` / `--merge`
                let (args, op_label, expected_head_branch, expected_head_oid) = match &resolved_target
                {
                    ResolvedCheckoutTarget::LocalBranch {
                        short_name,
                        target_oid,
                    } => (
                        vec![
                            OsString::from("-c"),
                            OsString::from("color.ui=false"),
                            OsString::from("-c"),
                            OsString::from("core.quotePath=false"),
                            OsString::from("-c"),
                            OsString::from("core.editor=true"),
                            OsString::from("switch"),
                            OsString::from("--no-overwrite-ignore"),
                            OsString::from("--"),
                            OsString::from(short_name),
                        ],
                        "git switch",
                        Some(short_name.as_str()),
                        target_oid.as_str(),
                    ),
                    ResolvedCheckoutTarget::DetachedCommit(oid) => (
                        vec![
                            OsString::from("-c"),
                            OsString::from("color.ui=false"),
                            OsString::from("-c"),
                            OsString::from("core.quotePath=false"),
                            OsString::from("-c"),
                            OsString::from("core.editor=true"),
                            OsString::from("checkout"),
                            OsString::from("--no-overwrite-ignore"),
                            OsString::from("--detach"),
                            // 使用 `<oid>^{commit}` 防止极罕见的 40 位十六进制同名本地分支与目标提交 OID 产生歧义
                            OsString::from(format!("{oid}^{{commit}}")),
                            OsString::from("--"),
                        ],
                        "git checkout",
                        None,
                        oid.as_str(),
                    ),
                };

                let (_trace2_guard, trace2_path) =
                    create_branch_trace2_path("turret-checkout-trace2").await?;
                let (checkout_undo_label, expected_post_head) = match &resolved_target {
                    ResolvedCheckoutTarget::LocalBranch {
                        short_name,
                        target_oid,
                    } => (
                        short_name.clone(),
                        crate::undo_stack::types::CapturedHeadState::Branch {
                            branch_ref: format!("refs/heads/{short_name}"),
                            short_name: short_name.clone(),
                            oid: target_oid.to_ascii_lowercase(),
                        },
                    ),
                    ResolvedCheckoutTarget::DetachedCommit(oid) => (
                        format!("提交 {}", &oid[..oid.len().min(8)]),
                        crate::undo_stack::types::CapturedHeadState::Detached {
                            oid: oid.to_ascii_lowercase(),
                        },
                    ),
                };
                // d04 撤销支持：切换分支/检出前捕获原 HEAD、权威 Index、预期目标 HEAD 与 Unborn 切前存在路径（R3-06）
                let undo_pre = crate::undo_stack::capture_checkout_pre_state(
                    handle_ref,
                    &ctx,
                    &checkout_undo_label,
                    expected_post_head,
                    ctx.cancel.as_ref(),
                )
                .await?;
                let mut cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    true,
                    AuthMode::ForegroundInteractive,
                    &extra_envs,
                )?;
                cmd.env("GIT_TRACE2_EVENT", path_for_git_env(&trace2_path));

                if let Some(hook) = before_spawn_hook {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 checkout_ref 启动前测试钩子失败: {err}"
                        ))
                    })?;
                }

                // W4A-R1-P1-16：紧邻子进程 spawn 边界零 `.await` 复核取消、物理仓库身份、外部 `index.lock` 并持有 `SessionLaunchPermit`
                let spawned = AtomicBool::new(false);
                let output = runner
                    .run_command_tracking_spawn_with_post_spawn(
                        cmd,
                        ctx.cancel.as_ref(),
                        Some(WRITE_GIT_TIMEOUT),
                        Some(&spawned),
                        || {
                            check_cancelled(
                                ctx.cancel.as_ref(),
                                &ctx.operation_id,
                                &format!("{op_label} cancelled"),
                            )?;
                            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                            acquire_wave3a_spawn_permit(
                                handle_ref,
                                &session_token_for_write,
                                &ctx,
                                op_label,
                            )
                        },
                        || {},
                    )
                    .await
                    .map_err(|err| {
                        enrich_spawned_process_failure_error(
                            err,
                            &ctx.operation_id,
                            op_label,
                            "checkout_ref",
                            spawned.load(Ordering::Acquire),
                            None,
                        )
                    })?;

                let did_spawn = spawned.load(Ordering::Acquire);
                if output.cancelled {
                    return Err(build_cancelled_write_error(
                        &ctx.operation_id,
                        op_label,
                        did_spawn,
                    ));
                }
                if is_abnormal_spawned_write_output(&output) {
                    let diag = sanitize_diagnostic(output.stderr_lossy().trim());
                    return Err(enrich_spawned_abnormal_output_error(
                        &output,
                        &ctx.operation_id,
                        op_label,
                        op_label,
                        "checkout_ref",
                        did_spawn,
                        (!diag.is_empty()).then_some(diag),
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
                        expected_head_branch,
                        expected_head_oid,
                    )
                    .await
                    {
                        // R3-09：Checkout 写入已生效（writeSucceeded=true）但 post-checkout Hook 失败走 Err 返回，
                        // 必须立即使旧撤销栈失效并记录原因（绝不保留陈旧栈顶，也不将失败写入入栈）
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle_ref,
                            Err(
                                "切换分支已生效（HEAD 已切换），但 post-checkout Hook 执行失败，已跳过撤销记录并清理过期撤销栈顶"
                                    .to_string(),
                            ),
                        );
                        return Err(hook_err);
                    }
                    return Err(classify_branch_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        op_label,
                        None,
                    ));
                }
                let finalize_res =
                    crate::undo_stack::finalize_checkout_undo_record(handle_ref, &ctx, undo_pre)
                        .await;
                let undo_outcome =
                    crate::undo_stack::capture::flatten_finalize_outcome("切换分支", finalize_res);
                Ok::<Result<Option<crate::undo_stack::types::UndoRecord>, String>, AppError>(
                    undo_outcome,
                )
            },
            move |undo_outcome, snapshot, rescan_err| async move {
                match assemble_branch_response_in_write_lock(
                    handle,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                )
                .await
                {
                    Ok((resp, snap)) => {
                        // P2-04：在写锁内 post_publish 阶段提交撤销记录，保证发布与入栈有序
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle,
                            undo_outcome,
                        );
                        Ok((resp, snap))
                    }
                    Err(err) => {
                        // R2-13：切换分支写入已生效但写后刷新失败，必须使旧撤销栈失效以防陈旧栈顶误撤销
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle,
                            Err("切换分支已生效但写后刷新失败，已跳过撤销记录并清理过期撤销栈顶"
                                .to_string()),
                        );
                        Err(err)
                    }
                }
            },
        ))
        .await?;

    Ok(outcome.value)
}

/// 在单仓串行写队列内显式合并目标引用至当前分支（支持 `--no-overwrite-ignore`、`--no-ff` 与默认尊重仓库 `merge.ff` 配置；
/// 冻结目标提交 OID 防同名标签歧义与确认后漂移；冲突时保留 Merging 现场、写后重扫快照并返回 `Err(AppErrorCode::RepoConflict)`）
pub async fn merge_branch(
    handle: &RepoHandle,
    request: MergeBranchRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    validate_merge_branch_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "合并分支")?;

    let source_ref = request.source_ref;
    let no_fast_forward = request.no_fast_forward;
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
                    "git merge cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if probe.operation_kind != RepoOperationKind::None || probe.conflict_count > 0 {
                    return Err(AppError::repo_conflict(
                        format!(
                            "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再执行合并",
                            probe.operation_kind, probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                if probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none() {
                    return Err(AppError::invalid_input(
                        "当前仓库处于未出生（Unborn）状态且尚无提交，无法执行合并操作",
                    ));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                if source_ref.starts_with("refs/")
                    && !exact_ref_exists(&runner, &ctx, &source_ref, &extra_envs).await?
                {
                    return Err(AppError::invalid_input(format!(
                        "待合并源引用 '{source_ref}' 不存在"
                    )));
                }
                let resolved_source_oid =
                    resolve_commit_oid_cancellable(&runner, &ctx, &source_ref, &extra_envs)
                        .await?
                        .ok_or_else(|| {
                            AppError::invalid_input(format!(
                                "待合并源引用 '{source_ref}' 不存在或无法解析为有效提交"
                            ))
                        })?;

                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                // C-R1-P0-01 / RES-R2-P0-02：非快进 merge-ort 会忽略 --no-overwrite-ignore 覆写本地忽略文件（含目录改名派生路径），
                // 必须在写前核验目标提交树与隔离模拟合并树均与工作区被忽略文件/目录零碰撞
                let allow_fast_forward = if no_fast_forward {
                    false
                } else {
                    let merge_ff =
                        read_git_config_value_for_sync(&runner, &ctx, "merge.ff", &extra_envs)
                            .await?;
                    !merge_ff.as_deref().is_some_and(|v| {
                        matches!(
                            v.trim().to_ascii_lowercase().as_str(),
                            "false" | "no" | "0" | "off"
                        )
                    })
                };
                let ignored_paths =
                    collect_ignored_untracked_worktree_paths(&runner, &ctx, &extra_envs).await?;
                verify_ignored_worktree_safe_for_operation(
                    &runner,
                    &ctx,
                    &ignored_paths,
                    &resolved_source_oid,
                    &IgnoredProtectionMode::Merge {
                        head_oid: probe.head_oid.clone(),
                        allow_fast_forward,
                    },
                    if no_fast_forward {
                        "git merge --no-ff"
                    } else {
                        "git merge"
                    },
                    &extra_envs,
                )
                .await?;

                // d04 撤销支持：合并前捕获当前 HEAD、权威 Index 及既有本地工作区/暂存改动（携带冻结源 OID 供写后归属校验，P0-02 / R2-10 / R2-21）
                let undo_pre = crate::undo_stack::capture_merge_pre_state(
                    handle,
                    &ctx,
                    &source_ref,
                    &resolved_source_oid,
                    no_fast_forward,
                    ctx.cancel.as_ref(),
                )
                .await?;

                // 当 `no_fast_forward == false` 时不传 `--ff`，完整尊重仓库 `merge.ff`（`only`/`false`）配置；
                // 传冻结后的提交 OID 彻底避免同名标签歧义与确认后漂移，并启用 `--no-overwrite-ignore` 保护忽略文件
                let mut args = vec![
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("-c"),
                    OsString::from("core.editor=true"),
                    OsString::from("merge"),
                    OsString::from("--no-overwrite-ignore"),
                    OsString::from("--no-edit"),
                ];
                if no_fast_forward {
                    args.push(OsString::from("--no-ff"));
                }
                args.push(OsString::from("--"));
                args.push(OsString::from(&resolved_source_oid));

                let cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    true,
                    AuthMode::ForegroundInteractive,
                    &extra_envs,
                )?;
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(COMMIT_GIT_TIMEOUT))
                    .await?;
                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git merge cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    let post_probe = probe_state_async(
                        &ctx.worktree_root,
                        &ctx.env_state,
                        &ctx.git_env_overrides,
                    )
                    .await
                    .ok();
                    return Err(classify_branch_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git merge",
                        post_probe.as_ref(),
                    ));
                }
                let finalize_res =
                    crate::undo_stack::finalize_merge_undo_record(handle, &ctx, undo_pre).await;
                let undo_outcome = crate::undo_stack::capture::flatten_finalize_outcome(
                    "合并分支",
                    finalize_res,
                );
                Ok::<Result<Option<crate::undo_stack::types::UndoRecord>, String>, AppError>(
                    undo_outcome,
                )
            },
            move |undo_outcome, snapshot, rescan_err| async move {
                match assemble_branch_response_in_write_lock(
                    handle,
                    op_id_for_post,
                    snapshot,
                    rescan_err,
                )
                .await
                {
                    Ok((resp, snap)) => {
                        // P2-04：在写锁内 post_publish 阶段提交撤销记录，绝不吞错且保证入栈顺序与快照发布一致
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle,
                            undo_outcome,
                        );
                        Ok((resp, snap))
                    }
                    Err(err) => {
                        // R2-13：合并写入已生效但写后刷新失败，必须使旧撤销栈失效以防陈旧栈顶误撤销
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle,
                            Err("合并分支已生效但写后刷新失败，已跳过撤销记录并清理过期撤销栈顶"
                                .to_string()),
                        );
                        Err(err)
                    }
                }
            },
        ))
        .await?;

    Ok(outcome.value)
}

/// 在单仓串行写队列内显式将当前分支变基至 `onto_ref`（完整引用先验存在性并冻结目标提交 OID；
/// 冲突时保留 Rebasing 现场、写后重扫快照并返回 `Err(AppErrorCode::RepoConflict)`，严禁将冲突报为成功）
pub async fn rebase_branch(
    handle: &RepoHandle,
    request: RebaseBranchRequest,
    cancel: Option<&CancellationToken>,
) -> Result<BranchOperationResponse, AppError> {
    validate_rebase_branch_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token =
        capture_active_branch_session(handle, &request.repo_id, &operation_id, "变基分支")?;

    let onto_ref = request.onto_ref;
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
                    "git rebase cancelled",
                )?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let probe =
                    probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                        .await?;
                if probe.operation_kind != RepoOperationKind::None || probe.conflict_count > 0 {
                    return Err(AppError::repo_conflict(
                        format!(
                            "仓库当前处于 {:?} 状态（{} 个未解决冲突），请先完成或中止当前操作后再执行变基",
                            probe.operation_kind, probe.conflict_count
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                if probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none() {
                    return Err(AppError::invalid_input(
                        "当前仓库处于未出生（Unborn）状态且尚无提交，无法执行变基操作",
                    ));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                if onto_ref.starts_with("refs/")
                    && !exact_ref_exists(&runner, &ctx, &onto_ref, &extra_envs).await?
                {
                    return Err(AppError::invalid_input(format!(
                        "变基目标引用 '{onto_ref}' 不存在"
                    )));
                }
                let resolved_onto_oid =
                    resolve_commit_oid_cancellable(&runner, &ctx, &onto_ref, &extra_envs)
                        .await?
                        .ok_or_else(|| {
                            AppError::invalid_input(format!(
                                "变基目标引用 '{onto_ref}' 不存在或无法解析为有效提交"
                            ))
                        })?;

                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                // C-R1-P0-01 / RES-R2-P0-02 / NARROW-P0-04：读取仓库 `rebase.rebaseMerges` 策略与实际执行严格对齐，
                // 写前核验变基目标、`<onto>..HEAD` 历史与逐提交模拟重放树不覆盖本地被忽略文件或目录
                let rebase_merges =
                    detect_effective_rebase_merges_for_sync(&runner, &ctx, None, &extra_envs)
                        .await?;
                let ignored_paths =
                    collect_ignored_untracked_worktree_paths(&runner, &ctx, &extra_envs).await?;
                verify_ignored_worktree_safe_for_operation(
                    &runner,
                    &ctx,
                    &ignored_paths,
                    &resolved_onto_oid,
                    &IgnoredProtectionMode::Rebase {
                        head_oid: probe.head_oid.clone(),
                        rebase_merges,
                    },
                    "git rebase",
                    &extra_envs,
                )
                .await?;

                let mut args = vec![
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("-c"),
                    OsString::from("core.editor=true"),
                    OsString::from("rebase"),
                    OsString::from("--no-autostash"),
                ];
                if rebase_merges {
                    args.push(OsString::from("--rebase-merges"));
                } else {
                    args.push(OsString::from("--no-rebase-merges"));
                }
                args.push(OsString::from("--"));
                args.push(OsString::from(&resolved_onto_oid));

                let cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    true,
                    AuthMode::ForegroundInteractive,
                    &extra_envs,
                )?;
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(COMMIT_GIT_TIMEOUT))
                    .await?;
                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git rebase cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    let post_probe = probe_state_async(
                        &ctx.worktree_root,
                        &ctx.env_state,
                        &ctx.git_env_overrides,
                    )
                    .await
                    .ok();
                    return Err(classify_branch_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git rebase",
                        post_probe.as_ref(),
                    ));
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

// ============================================================================
// 11D.3：单仓身份只读查询与严格白名单 `--local` 串行写入
// ============================================================================
