//! 单个本地身份配置键的直接执行流程：写入、读回验证与结果事实。

use super::identity_config_guard::VerifiedLocalConfigTarget;
use super::identity_core::{sha256_bytes_32, IdentityGitTarget, IdentityWriteTestHooks};
use super::identity_guard;
use super::identity_guard_support::{
    capture_local_config_raw_entries_async, make_identity_target_drifted_error,
    IdentityFieldWriteFact,
};
use super::identity_pinned::PinnedLocalConfigSession;
use super::identity_pinned_cmd::build_strict_pinned_identity_write_git_command;
use super::identity_read::{classify_identity_config_write_error, run_readonly_git_config_get_all};
use super::identity_rollback::{
    try_rollback_direct_local_identity_key, try_rollback_moved_pinned_dir_identity_key,
};
use super::identity_write::{
    acquire_identity_spawn_permit, ensure_identity_session_still_active,
    is_non_aborting_identity_pre_spawn_refusal, mark_error_as_uncertain_identity_write,
    IdentityFieldExecOutcome,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    is_allowed_repo_identity_git_key, AppError, AppErrorCode, RepoIdentityGitConfigKey,
};
use crate::platform;
use crate::repo_manager::{RepoSessionToken, WriteContext};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 统一对真实目标仓库直接执行单字段 `git config --local` 修改（RES-R2-P0-01 / Q11 红线）：
/// 1) 固定 `common_dir` 与祖先目录链，核对预期版本与基线，并只读采集完整无损原始词条快照（含 `commit.gpgSign` 布尔语义）用于失败回滚归属证明；
/// 2) 仅对真实目标仓库执行独立 argv `git config --local --replace-all/--unset-all -- <key> [value]`，严禁在临时目录改副本再由 Rust 写入真实 `config.lock` 或替换真实 `config`；
/// 3) 在 `pre_spawn_check` 内完成安全校验、祖先归属校验并申请 `SessionLaunchPermit`（该许可仅覆盖同步 `spawn` 瞬间，不跨子进程执行期或写后复核持有），POSIX `pre_exec` 紧邻 `execve` 复核目录链、无锁、节点身份与完整原始字节；
/// 4) 任何已启动进程后的超时、取消、排流异常、目录/归属漂移或无法证明无损恢复的回滚失败一律归类为 `StartedOutcomeUncertain` 并触发真实恢复，绝不静默归类为 `VerifiedNoOp` 或 `writeSucceeded=true`。
#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_direct_local_identity_config_key(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    session_token: &Arc<RepoSessionToken>,
    target: &IdentityGitTarget<'_>,
    key: RepoIdentityGitConfigKey,
    value_to_set: Option<&str>,
    expected_target: &VerifiedLocalConfigTarget,
    expected_version: &str,
    hooks: &mut IdentityWriteTestHooks,
) -> IdentityFieldExecOutcome {
    let key_str = key.as_str();
    let is_unset = value_to_set.is_none();
    if !is_allowed_repo_identity_git_key(key_str) {
        return IdentityFieldExecOutcome {
            write_fact: IdentityFieldWriteFact::NotStarted,
            abort_remaining_fields: false,
            session_stale_before_spawn: false,
            verified_target: None,
            result: Err(AppError::invalid_input(format!(
                "拒绝修改非白名单 Git 配置键 '{key_str}'"
            ))),
        };
    }

    if let Err(err) = ensure_identity_session_still_active(
        session_token,
        ctx,
        "session_closed_before_identity_pin",
    ) {
        return IdentityFieldExecOutcome {
            write_fact: IdentityFieldWriteFact::NotStarted,
            abort_remaining_fields: true,
            session_stale_before_spawn: err.code == AppErrorCode::StaleState,
            verified_target: None,
            result: Err(err),
        };
    }

    let (pinned, _pre_verified, _pre_version) =
        match PinnedLocalConfigSession::open_and_verify_expected_sync(
            &ctx.git_dir,
            &ctx.common_dir,
            Some(&ctx.operation_id),
            key,
            true,
            expected_target,
            expected_version,
        ) {
            Ok(triple) => triple,
            Err(err) => {
                let abort = !is_non_aborting_identity_pre_spawn_refusal(&err);
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::NotStarted,
                    abort_remaining_fields: abort,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(err),
                };
            }
        };

    // 写前采集已钉住配置文件的精确原始字节，供 `pre_exec` 在紧邻 `execve` 前拦截同 inode 原地改写
    let expected_cfg_bytes = match pinned.read_pinned_config_identity_and_bytes_sync(
        Some(&ctx.operation_id),
        key,
        true,
    ) {
        Ok(Some((id, bytes))) => {
            if Some(id) != expected_target.config_identity
                || Some(sha256_bytes_32(&bytes)) != expected_target.config_sha256
            {
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::NotStarted,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(AppError::stale_state(
                        format!(
                            "读取配置键 '{key_str}' 写前基线字节时检测到本地配置已发生外部漂移，拒绝写入"
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "mid_write_external_config_drift",
                        "gitConfigKey": key_str,
                    }))
                    .sanitize()),
                };
            }
            Some(bytes)
        }
        Ok(None) => {
            if expected_target.config_identity.is_some() {
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::NotStarted,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(AppError::stale_state(
                        format!("读取配置键 '{key_str}' 写前基线时本地配置文件已消失，拒绝写入"),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "mid_write_external_config_drift",
                        "gitConfigKey": key_str,
                    }))
                    .sanitize()),
                };
            }
            None
        }
        Err(err) => {
            let abort = !is_non_aborting_identity_pre_spawn_refusal(&err);
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::NotStarted,
                abort_remaining_fields: abort,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(err),
            };
        }
    };

    // 写前只读采集完整无损原始词条表（以及 `commit.gpgSign` 的 `--type=bool` 布尔语义），供崩溃回滚前归属证明与无损校验（NARROW-P0-02）
    let prev_raw_entries = match capture_local_config_raw_entries_async(runner, target).await {
        Ok(entries) => entries,
        Err(err) => {
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::NotStarted,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(err),
            };
        }
    };
    let prev_gpg_bool_values = if key == RepoIdentityGitConfigKey::CommitGpgSign {
        match run_readonly_git_config_get_all(runner, target, &["--local", "--type=bool"], key_str)
            .await
        {
            Ok(vals) => Some(vals),
            Err(err) => {
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::NotStarted,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(err),
                };
            }
        }
    } else {
        None
    };

    let args: Vec<OsString> = match value_to_set {
        Some(value) => vec![
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--replace-all"),
            OsString::from("--"),
            OsString::from(key_str),
            OsString::from(value),
        ],
        None => vec![
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--unset-all"),
            OsString::from("--"),
            OsString::from(key_str),
        ],
    };
    let cmd = match build_strict_pinned_identity_write_git_command(
        runner,
        target,
        &pinned,
        expected_target,
        expected_cfg_bytes,
        &args,
        &ctx.operation_id,
    ) {
        Ok(cmd) => cmd,
        Err(err) => {
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::NotStarted,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(err),
            };
        }
    };

    if let Some(hook) = hooks.before_spawn_hook.as_mut() {
        hook(key);
    }

    let spawned_flag = AtomicBool::new(false);
    let during_fs_hook = &mut hooks.during_pre_spawn_fs_check_hook;
    let during_exec_hook = &mut hooks.during_git_exec_hook;
    let output = match runner
        .run_command_tracking_spawn_with_post_spawn(
            cmd,
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
            Some(&spawned_flag),
            || {
                ensure_identity_session_still_active(
                    session_token,
                    ctx,
                    "session_closed_at_identity_spawn_boundary",
                )?;
                let _ = pinned.verify_entries_matching_expected_sync(
                    Some(&ctx.operation_id),
                    key,
                    true,
                    expected_target,
                    expected_version,
                )?;
                pinned
                    .verify_target_paths_and_ancestors_sync(
                        &ctx.worktree_root,
                        &ctx.git_dir,
                        &ctx.common_dir,
                    )
                    .map_err(|detail| make_identity_target_drifted_error(ctx, key, &detail))?;
                if let Some(hook) = during_fs_hook.as_mut() {
                    hook(key);
                }
                // 获取会话启动许可并作为返回值交由 ProcessRunner 跨越 spawn_supervised_async 持有，持 permit 后二次复核目录归属与基线防并发替换
                let permit = acquire_identity_spawn_permit(session_token, ctx)?;
                let _ = pinned.verify_entries_matching_expected_sync(
                    Some(&ctx.operation_id),
                    key,
                    true,
                    expected_target,
                    expected_version,
                )?;
                pinned
                    .verify_target_paths_and_ancestors_sync(
                        &ctx.worktree_root,
                        &ctx.git_dir,
                        &ctx.common_dir,
                    )
                    .map_err(|detail| make_identity_target_drifted_error(ctx, key, &detail))?;
                Ok(permit)
            },
            || {
                if let Some(hook) = during_exec_hook.as_mut() {
                    hook(key);
                }
            },
        )
        .await
    {
        Ok(out) => out,
        Err(run_err) => {
            if spawned_flag.load(Ordering::Acquire) {
                // 真实目标仓的 git config --local 已经启动但在等待/排流阶段异常，结果不确定且必须触发真实恢复
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(mark_error_as_uncertain_identity_write(run_err)),
                };
            }
            let is_stale_session =
                run_err.code == AppErrorCode::StaleState && session_token.is_closed();
            let abort = !is_non_aborting_identity_pre_spawn_refusal(&run_err);
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::NotStarted,
                abort_remaining_fields: abort,
                session_stale_before_spawn: is_stale_session,
                verified_target: None,
                result: Err(run_err),
            };
        }
    };

    // 1. `--unset-all` 命中原本不存在的键（exit 5 且 stderr 为空）：核验目标归属与基线分毫未变后返回 VerifiedNoOp
    if is_unset
        && !output.success
        && !output.cancelled
        && !output.timed_out
        && output.status_code == Some(5)
        && output.stderr_lossy().trim().is_empty()
    {
        if let Err(detail) = pinned.verify_target_paths_and_ancestors_sync(
            &ctx.worktree_root,
            &ctx.git_dir,
            &ctx.common_dir,
        ) {
            let err = mark_error_as_uncertain_identity_write(make_identity_target_drifted_error(
                ctx, key, &detail,
            ));
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(err),
            };
        }
        let unset_res = pinned.verify_entries_matching_expected_sync(
            Some(&ctx.operation_id),
            key,
            false,
            expected_target,
            expected_version,
        );
        return match unset_res {
            Ok(post_pair) => IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::VerifiedNoOp,
                abort_remaining_fields: false,
                session_stale_before_spawn: false,
                verified_target: Some(post_pair),
                result: Ok(()),
            },
            Err(post_err) => IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(mark_error_as_uncertain_identity_write(post_err)),
            },
        };
    }

    // 2. 真实 `git config --local` 失败、超时或取消：
    //    仅当确认未超时未取消、目标归属未漂移且本地配置零变动（或经真实 `git config --local` 无损回滚并证明无外部修改）才可报 VerifiedNoOp；
    //    凡进入真实发布阶段且无法确认结果或无法证明无损恢复的，一律归为 StartedOutcomeUncertain 并触发恢复。
    if !output.success {
        let git_err =
            classify_identity_config_write_error(&output, &ctx.common_dir, &ctx.operation_id, key);
        if output.timed_out || output.cancelled {
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(mark_error_as_uncertain_identity_write(git_err)),
            };
        }

        if pinned
            .verify_target_paths_and_ancestors_sync(
                &ctx.worktree_root,
                &ctx.git_dir,
                &ctx.common_dir,
            )
            .is_err()
        {
            try_rollback_moved_pinned_dir_identity_key(
                runner,
                ctx,
                target,
                &pinned,
                key,
                value_to_set,
                &prev_raw_entries,
                prev_gpg_bool_values.as_deref(),
            )
            .await;
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(mark_error_as_uncertain_identity_write(git_err)),
            };
        }

        let after_check = pinned.compute_target_and_version_from_pinned_sync(
            Some(&ctx.operation_id),
            key,
            false,
            false,
            true,
        );
        match after_check {
            Ok((after_target, _)) if after_target == *expected_target => {
                // 真实 .git/config 底层节点与字节 SHA-256 确认与写前完全一致（零写入，如外部锁或只读文件拒写）
                let abort = !is_non_aborting_identity_pre_spawn_refusal(&git_err);
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::VerifiedNoOp,
                    abort_remaining_fields: abort,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(git_err),
                };
            }
            Ok((after_target, after_version)) => {
                // git config --local 崩溃前已改动真实 .git/config：仅在证明变更属于本次写入且成功无损恢复时才报 VerifiedNoOp
                if let Some((rb_target, rb_ver)) = try_rollback_direct_local_identity_key(
                    runner,
                    ctx,
                    session_token,
                    target,
                    &pinned,
                    key,
                    value_to_set,
                    &after_target,
                    &after_version,
                    &prev_raw_entries,
                    prev_gpg_bool_values.as_deref(),
                    expected_target.config_identity.is_some(),
                )
                .await
                {
                    return IdentityFieldExecOutcome {
                        write_fact: IdentityFieldWriteFact::VerifiedNoOp,
                        abort_remaining_fields: true,
                        session_stale_before_spawn: false,
                        verified_target: Some((rb_target, rb_ver)),
                        result: Err(git_err),
                    };
                }
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(mark_error_as_uncertain_identity_write(git_err)),
                };
            }
            Err(_) => {
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(mark_error_as_uncertain_identity_write(git_err)),
                };
            }
        }
    }

    // 3. 真实 `git config --local` 退出码 0：
    //    先在写后钩子之前核验执行期间 `.git` 目录归属与祖先链未发生移位/替换漂移；
    //    若执行期间目录已漂移，立即在已钉住原目录 fd 上安全回滚本次写入并严格归类为 StartedOutcomeUncertain（writeSucceeded=false, needsRecovery=true）。
    if let Err(detail) = pinned.verify_target_paths_and_ancestors_sync(
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
    ) {
        try_rollback_moved_pinned_dir_identity_key(
            runner,
            ctx,
            target,
            &pinned,
            key,
            value_to_set,
            &prev_raw_entries,
            prev_gpg_bool_values.as_deref(),
        )
        .await;
        return IdentityFieldExecOutcome {
            write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
            abort_remaining_fields: true,
            session_stale_before_spawn: false,
            verified_target: None,
            result: Err(mark_error_as_uncertain_identity_write(
                make_identity_target_drifted_error(ctx, key, &detail),
            )),
        };
    }

    if let Some(hook) = hooks.after_exec_before_post_verify_hook.as_mut() {
        hook(key);
    }

    if let Err(detail) = pinned.verify_target_paths_and_ancestors_sync(
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
    ) {
        let common_dir_identity_drifted = platform::symlink_file_identity(&ctx.common_dir).ok()
            != Some(pinned.common_dir_handle.identity());
        if common_dir_identity_drifted {
            try_rollback_moved_pinned_dir_identity_key(
                runner,
                ctx,
                target,
                &pinned,
                key,
                value_to_set,
                &prev_raw_entries,
                prev_gpg_bool_values.as_deref(),
            )
            .await;
            return IdentityFieldExecOutcome {
                write_fact: IdentityFieldWriteFact::StartedOutcomeUncertain,
                abort_remaining_fields: true,
                session_stale_before_spawn: false,
                verified_target: None,
                result: Err(mark_error_as_uncertain_identity_write(
                    make_identity_target_drifted_error(ctx, key, &detail),
                )),
            };
        }
        // 执行期归属已确认且 git config --local 退出码 0 落盘，仅写后复核发现仓库元数据（如 HEAD/config）故障：
        // 保留 GitExitedSuccessPostVerifyFailed 事实（writeSucceeded=true, anyConfigMutated=true）并触发恢复
        return IdentityFieldExecOutcome {
            write_fact: IdentityFieldWriteFact::GitExitedSuccessPostVerifyFailed,
            abort_remaining_fields: true,
            session_stale_before_spawn: false,
            verified_target: None,
            result: Err(make_identity_target_drifted_error(ctx, key, &detail)),
        };
    }

    let (post_target, post_ver) =
        match pinned.verify_after_exec_with_version_sync(Some(&ctx.operation_id), key, true) {
            Ok(pair) => pair,
            Err(post_err) => {
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::GitExitedSuccessPostVerifyFailed,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(post_err),
                };
            }
        };

    let readback_res = if key == RepoIdentityGitConfigKey::CommitGpgSign {
        run_readonly_git_config_get_all(runner, target, &["--local", "--type=bool"], key_str).await
    } else {
        run_readonly_git_config_get_all(runner, target, &["--local"], key_str).await
    };

    match readback_res {
        Ok(readback) => {
            let matches_expected = match value_to_set {
                Some(expected) => readback.last().map(String::as_str) == Some(expected),
                None => readback.is_empty(),
            };
            if !matches_expected {
                let drift_err = AppError::stale_state(
                    format!(
                        "配置键 '{key_str}' 写入完成后只读回读结果与预期不一致，已中止后续字段写入"
                    ),
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "post_commit_external_config_drift",
                    "gitConfigKey": key_str,
                }))
                .sanitize();
                return IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::MutatedThenReadbackMismatch,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(drift_err),
                };
            }
            match identity_guard::verify_identity_write_ownership_after_success(
                runner,
                target,
                &pinned,
                ctx,
                key,
                value_to_set,
                expected_target,
                expected_version,
                &post_target,
                &post_ver,
                &prev_raw_entries,
            )
            .await
            {
                Ok(verified_post) => IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::VerifiedMutated,
                    abort_remaining_fields: false,
                    session_stale_before_spawn: false,
                    verified_target: Some((verified_post.target, verified_post.version)),
                    result: Ok(()),
                },
                Err(ownership_err) => IdentityFieldExecOutcome {
                    write_fact: IdentityFieldWriteFact::GitExitedSuccessPostVerifyFailed,
                    abort_remaining_fields: true,
                    session_stale_before_spawn: false,
                    verified_target: None,
                    result: Err(ownership_err),
                },
            }
        }
        Err(readback_err) => IdentityFieldExecOutcome {
            write_fact: IdentityFieldWriteFact::GitExitedSuccessPostVerifyFailed,
            abort_remaining_fields: true,
            session_stale_before_spawn: false,
            verified_target: None,
            result: Err(readback_err),
        },
    }
}
