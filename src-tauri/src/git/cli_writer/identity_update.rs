//! 身份更新主流程：补丁规划、写前守卫、逐字段执行与最终快照响应。

use super::clone_registry::lock_std_mutex;
use super::identity_api::make_aborted_remaining_field_error;
use super::identity_core::{
    bump_identity_write_epoch, get_shared_identity_write_mutex, IdentityGitTarget,
    IdentityWriteTestHooks,
};
use super::identity_guard_support::IdentityFieldWriteFact;
use super::identity_pinned::PinnedLocalConfigSession;
use super::identity_read::read_repo_identity_snapshot;
use super::identity_readback::{verify_identity_readback_results, IdentityReadbackPatches};
use super::identity_safety::{common_git_dir_matches_async, verify_local_config_file_safe_async};
use super::identity_write::{
    acquire_shared_identity_mutex_for_session, attach_identity_write_results_to_error,
    ensure_identity_session_still_active, is_non_aborting_identity_pre_spawn_refusal,
    make_identity_write_result, set_local_identity_config_key, unset_local_identity_config_key,
    verify_mid_write_config_continuity,
};
use super::write_support::{verify_request_repo_id, verify_write_context_identity_async};
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    validate_repo_identity_update_request, AppError, AppErrorCode, GpgSignFieldPatch,
    GpgSignSetting, RepoIdentityField, RepoIdentityGitConfigKey, RepoIdentityUpdateRequest,
    RepoIdentityUpdateResponse, StringFieldPatch,
};
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

pub(super) async fn set_repo_identity_with_test_hooks(
    handle: &RepoHandle,
    request: RepoIdentityUpdateRequest,
    mut test_hooks: IdentityWriteTestHooks,
) -> Result<RepoIdentityUpdateResponse, AppError> {
    validate_repo_identity_update_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;

    let operation_id = request.operation_id.trim().to_string();
    let session_token = handle.session_token();
    if !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库 '{}' 的会话已关闭或过期，拒绝写入身份配置",
                request.repo_id
            ),
            Some(operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let expected_config_version = request.expected_config_version;
    let expected_common_git_dir_path = request.expected_common_git_dir_path;
    let user_name_patch = request.user_name;
    let user_email_patch = request.user_email;
    let gpg_sign_patch = request.gpg_sign;
    let extra_envs = handle.git_env_overrides();
    let operation_id_for_recovery = operation_id.clone();
    let write_req = WriteOpRequest::new(operation_id);
    let session_token_for_write = Arc::clone(&session_token);
    let field_facts_shared = Arc::new(StdMutex::new([IdentityFieldWriteFact::NotStarted; 3]));
    let field_facts_for_post = Arc::clone(&field_facts_shared);
    let field_facts_for_err = Arc::clone(&field_facts_shared);

    let outcome = match handle
        .execute_write_for_session_with_post_publish(
            write_req,
            &session_token,
            None,
            move |ctx| async move {
                let waiting_notify = test_hooks.waiting_on_shared_lock_notify.take();
                // D-R2-P1-03：按规范 `common_dir` 获取跨工作树共享异步写锁，等待期间实时响应旧会话失效并立即中止
                let shared_identity_mutex = get_shared_identity_write_mutex(&ctx.common_dir);
                let _shared_identity_guard = acquire_shared_identity_mutex_for_session(
                    &shared_identity_mutex,
                    &session_token_for_write,
                    &ctx,
                    waiting_notify,
                )
                .await?;

                ensure_identity_session_still_active(
                    &session_token_for_write,
                    &ctx,
                    "session_closed_after_shared_identity_lock",
                )?;
                verify_write_context_identity_async(&ctx).await?;

                // D-R2-P0-01：写前在共享写锁内拒绝符号链接、Windows 重解析点、硬链接、异常文件类型、配置路径越界与元数据失败
                let _ = verify_local_config_file_safe_async(
                    &ctx.git_dir,
                    &ctx.common_dir,
                    Some(&ctx.operation_id),
                    None,
                    false,
                )
                .await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(extra_envs.clone());
                let target = IdentityGitTarget {
                    worktree_root: &ctx.worktree_root,
                    git_dir: &ctx.git_dir,
                    common_dir: &ctx.common_dir,
                    extra_envs: &extra_envs,
                };

                // 写锁内重新读取当前身份快照，防止外部进程或并发窗口覆盖
                let current = read_repo_identity_snapshot(&runner, &ctx.repo_id, &target).await?;

                if !common_git_dir_matches_async(&expected_common_git_dir_path, &ctx.common_dir)
                    .await
                {
                    return Err(AppError::stale_state(
                        format!(
                            "仓库 '{}' 的 commonGitDirPath 不匹配，拒绝写入身份配置（预期 '{}'，实际 '{}'）",
                            ctx.repo_id, expected_common_git_dir_path, current.common_git_dir_path
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "common_git_dir_mismatch",
                        "expectedCommonGitDirPath": expected_common_git_dir_path,
                        "actualCommonGitDirPath": current.common_git_dir_path,
                        "latestConfigVersion": current.config_version,
                    })));
                }

                if expected_config_version != current.config_version {
                    return Err(AppError::stale_state(
                        format!(
                            "仓库 '{}' 的本地配置版本已过期，拒绝写入身份配置（预期 '{}'，最新 '{}'）",
                            ctx.repo_id, expected_config_version, current.config_version
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "stale_config_version",
                        "expectedConfigVersion": expected_config_version,
                        "latestConfigVersion": current.config_version,
                    })));
                }

                // 在确认快照版本一致后立即采集与该版本精确对应的钉住目标身份与版本，并贯穿后续每个字段直至 `pre_spawn_check`（I-R2-P0-01）
                let (mut running_config_target, mut running_config_version) = {
                    let gd_owned = ctx.git_dir.clone();
                    let cd_owned = ctx.common_dir.clone();
                    let op_owned = ctx.operation_id.clone();
                    tokio::task::spawn_blocking(move || {
                        let (pinned_init, _) = PinnedLocalConfigSession::open_and_verify_sync(
                            &gd_owned,
                            &cd_owned,
                            Some(&op_owned),
                            RepoIdentityGitConfigKey::UserName,
                            false,
                        )?;
                        pinned_init.compute_target_and_version_from_pinned_sync(
                            Some(&op_owned),
                            RepoIdentityGitConfigKey::UserName,
                            false,
                            false,
                            false,
                        )
                    })
                    .await
                    .map_err(|err| {
                        AppError::internal_error(format!(
                            "Failed joining initial pinned identity target verification: {err}"
                        ))
                    })??
                };
                if running_config_version != current.config_version {
                    return Err(AppError::stale_state(
                        format!(
                            "仓库 '{}' 在快照确认与目标钉住之间发生本地配置变更，拒绝写入身份配置",
                            ctx.repo_id
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "stale_config_version",
                        "expectedConfigVersion": current.config_version,
                        "latestConfigVersion": running_config_version,
                    })));
                }

                // 首次实际写入前再次确认会话依然有效
                ensure_identity_session_still_active(
                    &session_token_for_write,
                    &ctx,
                    "session_closed_before_first_identity_write",
                )?;

                let mut results = Vec::with_capacity(3);
                let mut field_facts = [IdentityFieldWriteFact::NotStarted; 3];
                let mut any_definitely_mutated = false;
                let mut any_maybe_mutated = false;
                let mut abort_remaining_fields = false;

                // 1. user.name
                let name_op = user_name_patch.op();
                let name_outcome = match &user_name_patch {
                    StringFieldPatch::Keep => Ok(()),
                    StringFieldPatch::Set { value } => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::UserName,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = set_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::UserName,
                                    value,
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[0] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                abort_remaining_fields |= exec.abort_remaining_fields;
                                let field_res =
                                    if exec.session_stale_before_spawn && !any_maybe_mutated {
                                        exec.result?;
                                        Ok(())
                                    } else {
                                        exec.result
                                    };
                                if let Some((post_target, post_version)) = exec.verified_target {
                                    if exec.write_fact == IdentityFieldWriteFact::VerifiedMutated {
                                        running_config_target = post_target;
                                        running_config_version = post_version;
                                    }
                                }
                                field_res
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                if !is_non_aborting_identity_pre_spawn_refusal(&err) {
                                    abort_remaining_fields = true;
                                }
                                Err(err)
                            }
                        }
                    }
                    StringFieldPatch::Clear => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::UserName,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = unset_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::UserName,
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[0] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                abort_remaining_fields |= exec.abort_remaining_fields;
                                let field_res =
                                    if exec.session_stale_before_spawn && !any_maybe_mutated {
                                        exec.result?;
                                        Ok(())
                                    } else {
                                        exec.result
                                    };
                                if let Some((post_target, post_version)) = exec.verified_target {
                                    if exec.write_fact == IdentityFieldWriteFact::VerifiedMutated {
                                        running_config_target = post_target;
                                        running_config_version = post_version;
                                    }
                                }
                                field_res
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                if !is_non_aborting_identity_pre_spawn_refusal(&err) {
                                    abort_remaining_fields = true;
                                }
                                Err(err)
                            }
                        }
                    }
                };
                results.push(make_identity_write_result(
                    RepoIdentityField::UserName,
                    name_op,
                    name_outcome,
                ));
                if let Some(hook) = test_hooks.after_field_hook.as_mut() {
                    hook(RepoIdentityField::UserName);
                }

                // 2. user.email
                let email_op = user_email_patch.op();
                let email_outcome = match &user_email_patch {
                    StringFieldPatch::Keep => Ok(()),
                    _ if abort_remaining_fields => Err(make_aborted_remaining_field_error(
                        &ctx,
                        RepoIdentityGitConfigKey::UserEmail,
                    )),
                    StringFieldPatch::Set { value } => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::UserEmail,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = set_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::UserEmail,
                                    value,
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[1] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                abort_remaining_fields |= exec.abort_remaining_fields;
                                let field_res =
                                    if exec.session_stale_before_spawn && !any_maybe_mutated {
                                        exec.result?;
                                        Ok(())
                                    } else {
                                        exec.result
                                    };
                                if let Some((post_target, post_version)) = exec.verified_target {
                                    if exec.write_fact == IdentityFieldWriteFact::VerifiedMutated {
                                        running_config_target = post_target;
                                        running_config_version = post_version;
                                    }
                                }
                                field_res
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                if !is_non_aborting_identity_pre_spawn_refusal(&err) {
                                    abort_remaining_fields = true;
                                }
                                Err(err)
                            }
                        }
                    }
                    StringFieldPatch::Clear => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::UserEmail,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = unset_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::UserEmail,
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[1] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                abort_remaining_fields |= exec.abort_remaining_fields;
                                let field_res =
                                    if exec.session_stale_before_spawn && !any_maybe_mutated {
                                        exec.result?;
                                        Ok(())
                                    } else {
                                        exec.result
                                    };
                                if let Some((post_target, post_version)) = exec.verified_target {
                                    if exec.write_fact == IdentityFieldWriteFact::VerifiedMutated {
                                        running_config_target = post_target;
                                        running_config_version = post_version;
                                    }
                                }
                                field_res
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                if !is_non_aborting_identity_pre_spawn_refusal(&err) {
                                    abort_remaining_fields = true;
                                }
                                Err(err)
                            }
                        }
                    }
                };
                results.push(make_identity_write_result(
                    RepoIdentityField::UserEmail,
                    email_op,
                    email_outcome,
                ));
                if let Some(hook) = test_hooks.after_field_hook.as_mut() {
                    hook(RepoIdentityField::UserEmail);
                }

                // 3. commit.gpgSign
                let gpg_op = gpg_sign_patch.op();
                let gpg_outcome = match &gpg_sign_patch {
                    GpgSignFieldPatch::Keep => Ok(()),
                    _ if abort_remaining_fields => Err(make_aborted_remaining_field_error(
                        &ctx,
                        RepoIdentityGitConfigKey::CommitGpgSign,
                    )),
                    GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Enabled,
                    } => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::CommitGpgSign,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = set_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::CommitGpgSign,
                                    "true",
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[2] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                if exec.session_stale_before_spawn && !any_maybe_mutated {
                                    exec.result?;
                                    Ok(())
                                } else {
                                    exec.result
                                }
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                Err(err)
                            }
                        }
                    }
                    GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Disabled,
                    } => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::CommitGpgSign,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = set_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::CommitGpgSign,
                                    "false",
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[2] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                if exec.session_stale_before_spawn && !any_maybe_mutated {
                                    exec.result?;
                                    Ok(())
                                } else {
                                    exec.result
                                }
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                Err(err)
                            }
                        }
                    }
                    GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Inherit,
                    }
                    | GpgSignFieldPatch::Clear => {
                        match verify_mid_write_config_continuity(
                            &ctx,
                            &session_token_for_write,
                            RepoIdentityGitConfigKey::CommitGpgSign,
                            &running_config_version,
                            running_config_target,
                        )
                        .await
                        {
                            Ok(()) => {
                                let exec = unset_local_identity_config_key(
                                    &runner,
                                    &ctx,
                                    &session_token_for_write,
                                    &target,
                                    RepoIdentityGitConfigKey::CommitGpgSign,
                                    &running_config_target,
                                    &running_config_version,
                                    &mut test_hooks,
                                )
                                .await;
                                field_facts[2] = exec.write_fact;
                                *lock_std_mutex(&field_facts_shared) = field_facts;
                                any_definitely_mutated |= exec.write_fact.is_definitely_mutated();
                                any_maybe_mutated |= exec.write_fact.is_maybe_mutated();
                                if exec.session_stale_before_spawn && !any_maybe_mutated {
                                    exec.result?;
                                    Ok(())
                                } else {
                                    exec.result
                                }
                            }
                            Err(err) => {
                                if err.code == AppErrorCode::StaleState
                                    && session_token_for_write.is_closed()
                                    && !any_maybe_mutated
                                {
                                    return Err(err);
                                }
                                Err(err)
                            }
                        }
                    }
                };
                results.push(make_identity_write_result(
                    RepoIdentityField::GpgSign,
                    gpg_op,
                    gpg_outcome,
                ));
                if let Some(hook) = test_hooks.after_field_hook.as_mut() {
                    hook(RepoIdentityField::GpgSign);
                }

                // 只要存在已确认写入或已启动但不确定结果，都必须推进写代次以防止旧版本复写（I-R2-P1-03）
                if any_definitely_mutated || any_maybe_mutated {
                    let _ = bump_identity_write_epoch(&ctx.common_dir);
                }

                let snapshot = match read_repo_identity_snapshot(&runner, &ctx.repo_id, &target).await
                {
                    Ok(snap) => snap,
                    Err(readback_err) => {
                        return Err(attach_identity_write_results_to_error(
                            readback_err,
                            "post_write_identity_readback",
                            &ctx.operation_id,
                            &ctx.repo_id,
                            &results,
                            &field_facts,
                            None,
                        ));
                    }
                };

                verify_identity_readback_results(
                    IdentityReadbackPatches {
                        user_name: &user_name_patch,
                        user_email: &user_email_patch,
                        gpg_sign: &gpg_sign_patch,
                    },
                    &snapshot,
                    &mut results,
                    &mut field_facts,
                    &field_facts_shared,
                    &ctx,
                );
                let all_succeeded = results.iter().all(|item| item.succeeded);

                Ok::<RepoIdentityUpdateResponse, AppError>(RepoIdentityUpdateResponse {
                    repo_id: ctx.repo_id,
                    operation_id: ctx.operation_id,
                    all_succeeded,
                    results,
                    snapshot,
                })
            },
            move |response, snapshot, rescan_err| async move {
                // RES-R1-P1-01 / RES-R2-P0-01：严格从逐字段写入事实数组读取真实修改/不确定状态，禁止经由 `r.succeeded` 反推落盘
                let facts_snapshot = *lock_std_mutex(&field_facts_for_post);
                if let Some(err) = rescan_err {
                    return Err(attach_identity_write_results_to_error(
                        err,
                        "post_write_repo_rescan",
                        &response.operation_id,
                        &response.repo_id,
                        &response.results,
                        &facts_snapshot,
                        Some(&response.snapshot),
                    ));
                }
                if facts_snapshot.iter().any(|f| {
                    f.is_uncertain()
                        || *f == IdentityFieldWriteFact::GitExitedSuccessPostVerifyFailed
                }) {
                    let recovery_err = response
                        .results
                        .iter()
                        .find_map(|r| r.error.clone())
                        .unwrap_or_else(|| {
                            AppError::io_error(
                                "单仓身份配置写入结果不确定或写后归属复核失败，需要执行仓库恢复重扫",
                            )
                        });
                    handle.mark_post_write_refresh_failure(&response.operation_id, &recovery_err);
                }
                Ok((response, snapshot))
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            let facts_snapshot = *lock_std_mutex(&field_facts_for_err);
            if facts_snapshot.iter().any(|f| {
                f.is_uncertain() || *f == IdentityFieldWriteFact::GitExitedSuccessPostVerifyFailed
            }) && !handle.needs_recovery()
            {
                handle.mark_post_write_refresh_failure(&operation_id_for_recovery, &err);
            }
            return Err(err);
        }
    };

    Ok(outcome.value)
}
