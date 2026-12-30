//! 克隆核心编排：暂存创建、Git 执行、清单校验、交付与失败清理。

use super::branch_validate::validate_branch_name_lexical;
use super::clone_cleanup::{
    cleanup_clone_staging_dir_async, remove_staging_wrapper_after_delivery_sync,
};
use super::clone_cleanup_manifest::capture_verified_interrupted_live_clone_manifest_async;
use super::clone_command::{
    build_clone_git_command, classify_clone_error_for_mode, CloneGitCommandParams,
};
use super::clone_crypto::run_blocking_hook_propagating_panic;
use super::clone_finalization::{
    deliver_clone_workspace_async, finish_drifted_clone_registration,
    resolve_clone_target_path_async, verify_clone_after_git_clone, verify_opened_clone_handle,
};
use super::clone_frames::{sanitize_retained_temp_path, CloneFrameEmitter};
use super::clone_manifest::CloneCleanupBaseline;
use super::clone_process::{run_clone_git_command, CloneProcessTreeExitState};
use super::clone_registry::{
    CloneFailureOrCancelAdjudication, CloneSessionRegistrationGuard, CloneTerminalOutcome,
    TargetPathMutexGuard,
};
use super::clone_staging::{create_owned_clone_staging_dir_sync, CloneInternalOptions};
use super::write_support::merge_git_env_overrides;
use super::CLONE_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    validate_clone_request, AppError, CloneCleanupStatus, ClonePhase, CloneRepoRequest,
    CloneRepoResponse, CloneStreamFrame, CloneTerminalKind, SyncAuthMode,
};
use crate::repo_manager::{CloneDeliveryExpectation, RepoManager};
use std::sync::Arc;
use tokio::sync::watch;

pub(super) async fn clone_repo_internal<F>(
    manager: &RepoManager,
    request: CloneRepoRequest,
    on_frame: F,
    mut options: CloneInternalOptions,
) -> Result<CloneRepoResponse, AppError>
where
    F: Fn(CloneStreamFrame) + Send + Sync + 'static,
{
    validate_clone_request(&request)?;
    if let Some(ref branch) = request.branch {
        validate_branch_name_lexical(branch)?;
    }

    let operation_id = request.operation_id.trim().to_string();
    let remote_url = request.remote_url.trim().to_string();
    let raw_target = request.target_path.clone();

    // 1. 在首次异步等待之前即同步注册 Clone 会话并消费可能先到达的提前取消记录，彻底消除快速取消丢失窗口
    let (mut session_guard, cancel_token, pre_cancelled) =
        CloneSessionRegistrationGuard::register(&operation_id)?;
    let emitter = Arc::new(CloneFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || session_guard.is_cancelling_or_cancelled() {
        emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
    }

    // 2. 写前校验目标路径安全边界（保留原始路径空白、拒绝既有目录/文件、符号链接、.. 穿越、裸仓库完整祖先链与 .git 路径）
    let resolved_res = resolve_clone_target_path_async(raw_target).await?;

    if session_guard.is_cancelling_or_cancelled() {
        emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
    }

    let resolved = match resolved_res {
        Ok(r) => r,
        Err(err) => {
            if session_guard.lock_failed_or_cancelled(false)
                == CloneFailureOrCancelAdjudication::AlreadyCancelled
            {
                emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
            }
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            return Err(err);
        }
    };

    // 3. 按实际文件系统大小写语义构造的规范化父目录 + 叶子名获取全局目标互斥锁
    let _target_guard = match TargetPathMutexGuard::try_acquire(
        resolved.mutex_key.clone(),
        &operation_id,
        &resolved.target_path,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            if session_guard.lock_failed_or_cancelled(false)
                == CloneFailureOrCancelAdjudication::AlreadyCancelled
            {
                emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
            }
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            return Err(err);
        }
    };

    let env_state = options
        .env_state
        .take()
        .unwrap_or_else(|| manager.env_state().clone());
    // I-R2-P1-06：自动合并 `manager.git_env_overrides()` 与 `options.extra_envs`，确保所有 Clone/验证/清理子进程均继承完整隔离环境
    let merged_extra_envs =
        merge_git_env_overrides(manager.git_env_overrides(), &options.extra_envs);
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(merged_extra_envs.clone());

    // P1-R9-03：在发送 Preparing 进度和创建 .turret-clone-tmp-* 暂存目录前先执行隔离环境预检，零副作用 fail-closed 拦截
    if let Err(err) = runner.ensure_git_isolation_ready_with_extra(&merged_extra_envs) {
        if session_guard.lock_failed_or_cancelled(false)
            == CloneFailureOrCancelAdjudication::AlreadyCancelled
        {
            emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            return Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Cancelled,
                repo_id: None,
                worktree_path: None,
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
        }
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Err(err);
    }

    emitter.emit_progress(
        ClonePhase::Preparing,
        None,
        None,
        None,
        Some("Preparing clone workspace".to_string()),
    );

    if session_guard.is_cancelling_or_cancelled() {
        emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
    }

    // 4. 在目标同父目录下创建独占暂存目录并第一时间挂载 RAII 回收守卫与写入归属标记
    let resolved_for_staging = resolved.clone();
    let op_id_for_staging = operation_id.clone();
    let fail_marker_hook = options.fail_marker_write_hook.take();
    let staging_res = tokio::task::spawn_blocking(move || {
        create_owned_clone_staging_dir_sync(
            &resolved_for_staging,
            &op_id_for_staging,
            fail_marker_hook,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining clone staging directory setup: {err}"
        ))
    })?;

    let staging_ctx = match staging_res {
        Ok(ctx) => ctx
            .with_expected_remote_url(remote_url.clone())
            .with_expected_branch(request.branch.clone()),
        Err(alloc_err) => match session_guard.lock_failed_or_cancelled(false) {
            CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                emitter.emit_cancelled(
                    alloc_err.cleanup_status,
                    alloc_err.retained_temp_path.clone(),
                );
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path,
                });
            }
            CloneFailureOrCancelAdjudication::LockedFailed => {
                emitter.emit_failed(
                    alloc_err.error,
                    alloc_err.cleanup_status,
                    alloc_err.retained_temp_path.clone(),
                );
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Failed,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path,
                });
            }
        },
    };
    session_guard.set_retained_path_fallback(sanitize_retained_temp_path(Some(
        staging_ctx.display_staging_path(),
    )));

    if session_guard.is_cancelling_or_cancelled() {
        emitter.emit_progress(
            ClonePhase::CleaningUp,
            None,
            None,
            None,
            Some("Cleaning up cancelled clone workspace".to_string()),
        );
        if let Some(hook) = options.before_cleanup_hook.take() {
            let staging_path = staging_ctx.staging_dir.clone();
            run_blocking_hook_propagating_panic(
                move || hook(&staging_path),
                "clone pre-spawn cancelled before_cleanup_hook",
            )
            .await?;
        }
        let (cleanup_status, retained_temp_path) = cleanup_clone_staging_dir_async(
            &staging_ctx,
            &env_state,
            &merged_extra_envs,
            CloneCleanupBaseline::GitNotStarted,
        )
        .await;
        emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status,
            retained_temp_path: retained_temp_path.clone(),
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status,
            retained_temp_path,
        });
    }

    // 5. 构建并运行受监管的 `git clone --progress` 子进程树
    #[cfg(test)]
    if let Some(hook) = options.after_staging_before_build_cmd_hook.take() {
        let staging_path = staging_ctx.staging_dir.clone();
        run_blocking_hook_propagating_panic(
            move || hook(&staging_path),
            "clone after_staging_before_build_cmd_hook",
        )
        .await?;
    }
    let effective_foreground_interactive =
        !runner.is_d0_isolated() && request.auth_mode == SyncAuthMode::ForegroundInteractive;
    let clone_timeout = options.timeout_override.unwrap_or(CLONE_GIT_TIMEOUT);
    // P1-R9-03：已创建暂存目录并发送 Preparing 后，命令构造（隔离复核或 D0 空 Hook 目录核验）失败严禁直接 `?` 绕过清理，
    // 统一并入下方 NotStarted 清理、终态裁定与 Failed/Cancelled 终帧发送分支。
    let exec_res = match build_clone_git_command(
        &runner,
        &CloneGitCommandParams {
            remote_url: &remote_url,
            branch: request.branch.as_deref(),
            auth_mode: request.auth_mode,
            staging_dir: &staging_ctx.staging_dir,
            clone_work_dir: &staging_ctx.clone_work_dir,
            extra_clone_args: &options.extra_clone_args,
            extra_envs: &merged_extra_envs,
        },
    ) {
        Ok(cmd) => {
            run_clone_git_command(
                &env_state,
                cmd,
                Arc::clone(&emitter),
                &cancel_token,
                clone_timeout,
            )
            .await
        }
        Err(err) => Err(err),
    };

    let mut exec = match exec_res {
        Ok(outcome) => outcome,
        Err(err) => {
            // spawn 失败意味着进程从未启动（NotStarted），同一锁内先锁定终态再进入清理（11A-P0-02：仅允许回收空包装与标记）
            let adj = session_guard.lock_failed_or_cancelled(false);
            emitter.emit_progress(
                ClonePhase::CleaningUp,
                None,
                None,
                None,
                Some("Cleaning up failed clone workspace".to_string()),
            );
            if let Some(hook) = options.before_cleanup_hook.take() {
                let staging_path = staging_ctx.staging_dir.clone();
                run_blocking_hook_propagating_panic(
                    move || hook(&staging_path),
                    "clone spawn-error before_cleanup_hook",
                )
                .await?;
            }
            let (cleanup_status, retained_temp_path) = cleanup_clone_staging_dir_async(
                &staging_ctx,
                &env_state,
                &merged_extra_envs,
                CloneCleanupBaseline::GitNotStarted,
            )
            .await;
            match adj {
                CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                    emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Cancelled,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
                CloneFailureOrCancelAdjudication::LockedFailed => {
                    emitter.emit_failed(err, cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Failed,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
            }
        }
    };

    // 6. 同一注册表锁内先确定 Failed 或 Cancelled 唯一终态再进入清理（彻底消除清理期接受取消竞态）
    if exec.output.cancelled || !exec.output.success || session_guard.is_cancelling_or_cancelled() {
        let adj = session_guard.lock_failed_or_cancelled(exec.output.cancelled);
        let cleanup_msg = match adj {
            CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                "Cleaning up cancelled clone workspace"
            }
            CloneFailureOrCancelAdjudication::LockedFailed => "Cleaning up failed clone workspace",
        };
        emitter.emit_progress(
            ClonePhase::CleaningUp,
            None,
            None,
            None,
            Some(cleanup_msg.to_string()),
        );
        let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
        let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
            let baseline = if final_tree_state == CloneProcessTreeExitState::NotStarted {
                CloneCleanupBaseline::GitNotStarted
            } else {
                // 在 `before_cleanup_hook` 执行前完成本次中断会话的本地归属审计并冻结基线清单：
                // - 正常取消残留（空 `repo/`、半删 `.git` 骨架、合法中断 `tmp_pack_*`/`tmp_idx_*` 等）被精确冻结并安全回收；
                // - 任意已有外来文件或 `before_cleanup_hook` 之后注入/篡改的条目均无法命中清单，保守返回 `RetainedUncertain`。
                let interrupted_manifest = capture_verified_interrupted_live_clone_manifest_async(
                    &staging_ctx,
                    &env_state,
                    &merged_extra_envs,
                )
                .await;
                CloneCleanupBaseline::GitInterruptedLiveSession(interrupted_manifest)
            };
            if let Some(hook) = options.before_cleanup_hook.take() {
                let staging_path = staging_ctx.staging_dir.clone();
                run_blocking_hook_propagating_panic(
                    move || hook(&staging_path),
                    "clone failed/cancelled before_cleanup_hook",
                )
                .await?;
            }
            cleanup_clone_staging_dir_async(&staging_ctx, &env_state, &merged_extra_envs, baseline)
                .await
        } else {
            (
                CloneCleanupStatus::RetainedUncertain,
                sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
            )
        };
        match adj {
            CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status,
                    retained_temp_path: retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status,
                    retained_temp_path,
                });
            }
            CloneFailureOrCancelAdjudication::LockedFailed => {
                let err = classify_clone_error_for_mode(
                    &exec.output,
                    &operation_id,
                    exec.termination_detail.as_deref(),
                    effective_foreground_interactive,
                );
                emitter.emit_failed(err, cleanup_status, retained_temp_path.clone());
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status,
                    retained_temp_path: retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Failed,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status,
                    retained_temp_path,
                });
            }
        }
    }

    // 7. Verifying 阶段（RES-R1-P0-03）：
    //    在 `git clone` 退出后、发出 `after_verify_start_hook` 之前，先行完成结构核验与已审计可信内容基线清单采集，
    //    绝不把验证开始后外部注入的任意文件吸纳进可信清单；钩子之后再复核身份与清单零漂移。
    let verify_res = verify_clone_after_git_clone(
        &staging_ctx,
        &env_state,
        &merged_extra_envs,
        &emitter,
        &mut options.after_verify_start_hook,
    )
    .await?;

    let (verified_identity, post_clone_manifest) = match verify_res {
        Ok((identity, manifest)) => (identity, Arc::new(manifest)),
        Err((verify_err, maybe_trusted_manifest)) => {
            let adj = session_guard.lock_failed_or_cancelled(false);
            emitter.emit_progress(
                ClonePhase::CleaningUp,
                None,
                None,
                None,
                Some("Cleaning up unverified clone workspace".to_string()),
            );
            let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
            let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
                let baseline = if final_tree_state == CloneProcessTreeExitState::NotStarted {
                    CloneCleanupBaseline::GitNotStarted
                } else if let Some(m) = maybe_trusted_manifest {
                    CloneCleanupBaseline::GitVerifiedManifest(m)
                } else {
                    CloneCleanupBaseline::GitStartedNoManifest
                };
                if let Some(hook) = options.before_cleanup_hook.take() {
                    let staging_path = staging_ctx.staging_dir.clone();
                    run_blocking_hook_propagating_panic(
                        move || hook(&staging_path),
                        "clone verify-failed before_cleanup_hook",
                    )
                    .await?;
                }
                cleanup_clone_staging_dir_async(
                    &staging_ctx,
                    &env_state,
                    &merged_extra_envs,
                    baseline,
                )
                .await
            } else {
                (
                    CloneCleanupStatus::RetainedUncertain,
                    sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
                )
            };
            match adj {
                CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                    emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Cancelled,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
                CloneFailureOrCancelAdjudication::LockedFailed => {
                    emitter.emit_failed(verify_err, cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Failed,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
            }
        }
    };

    // 8. 原子切换至 Delivering 不可逆交付阶段（与 cancel_clone 严格互斥）
    if !session_guard.try_enter_delivering() {
        emitter.emit_progress(
            ClonePhase::CleaningUp,
            None,
            None,
            None,
            Some("Cleaning up cancelled clone workspace before delivery".to_string()),
        );
        let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
        let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
            if let Some(hook) = options.before_cleanup_hook.take() {
                let staging_path = staging_ctx.staging_dir.clone();
                run_blocking_hook_propagating_panic(
                    move || hook(&staging_path),
                    "clone pre-delivery cancelled before_cleanup_hook",
                )
                .await?;
            }
            cleanup_clone_staging_dir_async(
                &staging_ctx,
                &env_state,
                &merged_extra_envs,
                CloneCleanupBaseline::GitVerifiedManifest(Arc::clone(&post_clone_manifest)),
            )
            .await
        } else {
            (
                CloneCleanupStatus::RetainedUncertain,
                sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
            )
        };
        emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status,
            retained_temp_path: retained_temp_path.clone(),
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status,
            retained_temp_path,
        });
    }

    emitter.emit_progress(
        ClonePhase::Delivering,
        None,
        None,
        None,
        Some("Delivering cloned repository".to_string()),
    );

    if let Some(hook) = options.before_deliver_hook.take() {
        let target_for_hook = resolved.target_path.clone();
        run_blocking_hook_propagating_panic(
            move || hook(&target_for_hook),
            "clone before_deliver_hook",
        )
        .await?;
    }
    if let Some(hook) = options.before_deliver_staging_hook.take() {
        let staging_for_hook = staging_ctx.staging_dir.clone();
        let target_for_hook = resolved.target_path.clone();
        run_blocking_hook_propagating_panic(
            move || hook(&staging_for_hook, &target_for_hook),
            "clone before_deliver_staging_hook",
        )
        .await?;
    }

    // 9. 原子无覆盖目录交付：交付前复核已验证身份，通过平台原生 `rename_dir_no_replace` 原子交付，交付后复核身份一致
    let deliver_res = deliver_clone_workspace_async(
        &staging_ctx,
        &resolved.target_path,
        &operation_id,
        &verified_identity,
        &env_state,
        &merged_extra_envs,
        &mut options.after_final_existence_check_before_rename_hook,
    )
    .await?;

    let (delivered_canonical, delivered_canonical_git_dir) = match deliver_res {
        Ok(paths) => paths,
        Err(deliver_err) => {
            let _ = session_guard.lock_failed_or_cancelled(false);
            emitter.emit_progress(
                ClonePhase::CleaningUp,
                None,
                None,
                None,
                Some("Cleaning up staging directory after delivery failure".to_string()),
            );
            let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
            let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
                if let Some(hook) = options.before_cleanup_hook.take() {
                    let staging_path = staging_ctx.staging_dir.clone();
                    run_blocking_hook_propagating_panic(
                        move || hook(&staging_path),
                        "clone delivery-failed before_cleanup_hook",
                    )
                    .await?;
                }
                cleanup_clone_staging_dir_async(
                    &staging_ctx,
                    &env_state,
                    &merged_extra_envs,
                    CloneCleanupBaseline::GitVerifiedManifest(Arc::clone(&post_clone_manifest)),
                )
                .await
            } else {
                (
                    CloneCleanupStatus::RetainedUncertain,
                    sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
                )
            };
            emitter.emit_failed(deliver_err, cleanup_status, retained_temp_path.clone());
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status,
                retained_temp_path: retained_temp_path.clone(),
            });
            return Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Failed,
                repo_id: None,
                worktree_path: None,
                cleanup_status,
                retained_temp_path,
            });
        }
    };

    // 交付完成后仅删除暂存包装目录自身与归属标记文件，不触碰交付目标
    let wrapper_cleanup_ctx = staging_ctx.clone();
    let _ = tokio::task::spawn_blocking(move || {
        remove_staging_wrapper_after_delivery_sync(&wrapper_cleanup_ctx);
    })
    .await;

    // 10. 通过传入的 RepoManager 打开并登记新仓库，登记后再次复核精确身份匹配再发射唯一 Completed 终态帧
    match manager.open_repo_handle(&delivered_canonical, None).await {
        Ok((handle, snapshot)) => {
            let check = verify_opened_clone_handle(
                &handle,
                &snapshot,
                &delivered_canonical,
                &delivered_canonical_git_dir,
                &verified_identity,
            )
            .await;

            if !check.matches_basic || !check.matches_live_fs || check.common_dir_identity.is_none()
            {
                return Ok(finish_drifted_clone_registration(
                    manager,
                    &handle,
                    &mut session_guard,
                    exec,
                    &emitter,
                    operation_id,
                )
                .await);
            }

            exec.disarm_on_completed();
            let repo_id = handle.repo_id().to_string();
            let session_generation = handle.session_generation();
            let worktree_path = snapshot.worktree_path.clone();
            let canonical_git_dir_path = snapshot.git_dir_path.clone();
            let state_version = snapshot.state_version;
            // I-R2-P1-04 & I-R2-P1-05：在发射 Completed 帧前登记完整物理目录身份、克隆操作代次与精确会话代次，
            // 确保随后开窗全流程（含异步建窗与最终提交）无需依赖 requestId 后缀即可拦截跨路径与同路径物理仓库掉包
            manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
                raw_target_path: resolved.target_path.clone(),
                canonical_worktree_root: delivered_canonical.clone(),
                canonical_git_dir: delivered_canonical_git_dir.clone(),
                canonical_common_dir: handle.common_dir().to_path_buf(),
                expected_repo_id: repo_id.clone(),
                session_generation,
                operation_id: operation_id.clone(),
                clone_generation: session_guard.generation(),
                worktree_identity: check.expected_worktree_identity,
                git_dir_identity: check.expected_git_dir_identity,
                common_dir_identity: check
                    .common_dir_identity
                    .expect("verified common_dir identity"),
            });
            emitter.emit_completed(
                repo_id.clone(),
                worktree_path.clone(),
                canonical_git_dir_path,
                state_version,
            );
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Completed,
                repo_id: Some(repo_id),
                worktree_path: Some(worktree_path),
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            })
        }
        Err(open_err) => {
            let _ = session_guard.lock_failed_or_cancelled(false);
            exec.disarm_on_completed();
            emitter.emit_failed(open_err, CloneCleanupStatus::NotNeeded, None);
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Failed,
                repo_id: None,
                worktree_path: None,
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            })
        }
    }
}

pub(super) async fn wait_clone_terminal_outcome(
    terminal_rx: &mut watch::Receiver<Option<CloneTerminalOutcome>>,
) -> CloneTerminalOutcome {
    loop {
        if let Some(outcome) = terminal_rx.borrow_and_update().clone() {
            return outcome;
        }
        if terminal_rx.changed().await.is_err() {
            return CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::RetainedUncertain,
                retained_temp_path: None,
            };
        }
    }
}
