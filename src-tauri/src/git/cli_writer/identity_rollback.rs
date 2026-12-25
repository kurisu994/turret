//! 身份字段写入失败后的定向回滚尝试（普通与固定目录）。

use super::identity_config_guard::VerifiedLocalConfigTarget;
use super::identity_core::IdentityGitTarget;
use super::identity_guard_support::{
    capture_local_config_raw_entries_async, capture_pinned_fd_local_config_raw_entries_async,
    make_identity_target_drifted_error, partition_raw_config_entries_for_key,
    verify_config_mutation_owned_by_this_write,
};
use super::identity_pinned::PinnedLocalConfigSession;
use super::identity_pinned_cmd::{
    build_pinned_fd_identity_git_command, build_strict_pinned_identity_write_git_command,
};
use super::identity_read::run_readonly_git_config_get_all;
use super::identity_write::{acquire_identity_spawn_permit, ensure_identity_session_still_active};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::RepoIdentityGitConfigKey;
use crate::repo_manager::{RepoSessionToken, WriteContext};
use std::ffi::OsString;
use std::sync::Arc;

/// 在真实目标仓 `git config --local` 写入失败且已改动 `.git/config` 后，尝试仅通过真实目标仓 `git config --local` 恢复写前本地值（NARROW-P0-02）：
/// 1) 写前仅允许最多 1 条目标键记录且须可无损 UTF-8 编码；先核验当前配置变化严格归属于本次写入（非目标键零变化且目标键恰为本次尝试写入值），
///    若发现任何外部并发修改则立即拒绝回滚以防覆盖外部写入；
/// 2) 对无等号写法的 `commit.gpgSign`（布尔真值 `true`），绝不写回空串导致签名被关掉，而是用 `"true"` 恢复签名启用语义，
///    同时因原始词条由无等号变为显式 `gpgSign = true` 无法证明零变更，返回 `None` 进入 `StartedOutcomeUncertain` 与真实恢复流程；
/// 3) 回滚启动前用 `SessionLaunchPermit` 仅覆盖同步 `spawn` 边界（不跨子进程执行期或写后复核持有），并用 `verify_entries_matching_expected_sync` 锁定当前目标与版本；
/// 4) 仅当回滚后完整无损原始词条表与写前快照 100% 完全一致且布尔语义与安全核验均通过时才返回 `Some((target, version))`。
#[allow(clippy::too_many_arguments)]
pub(super) async fn try_rollback_direct_local_identity_key(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    session_token: &Arc<RepoSessionToken>,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    key: RepoIdentityGitConfigKey,
    attempted_value: Option<&str>,
    current_target: &VerifiedLocalConfigTarget,
    current_version: &str,
    prev_raw_entries: &[Vec<u8>],
    prev_gpg_bool_values: Option<&[String]>,
    had_config_before: bool,
) -> Option<(VerifiedLocalConfigTarget, String)> {
    if session_token.is_closed() {
        return None;
    }
    let (prev_key_vals, _) = partition_raw_config_entries_for_key(prev_raw_entries, key);
    if prev_key_vals.len() > 1 {
        return None;
    }

    // 1. 回滚前必须先证明当前本地配置的变化严格归属于本次写入尝试，严禁覆盖并发外部修改
    let cur_raw_entries = capture_local_config_raw_entries_async(runner, target)
        .await
        .ok()?;
    if !verify_config_mutation_owned_by_this_write(
        prev_raw_entries,
        &cur_raw_entries,
        key,
        attempted_value,
    ) {
        return None;
    }

    let key_str = key.as_str();
    let mut exact_raw_restorable = true;
    let rollback_args: Vec<OsString> = match prev_key_vals.first() {
        None => vec![
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--unset-all"),
            OsString::from("--"),
            OsString::from(key_str),
        ],
        Some(None) => {
            // 写前为无等号语法（例如 `[commit]\n\tgpgSign`）：
            // 对 `commit.gpgSign` 必须按 `--type=bool` 解析的真实布尔值 `"true"` 恢复以防关闭签名，
            // 但因 CLI 无法写回无等号原格式，标记 `exact_raw_restorable = false` 绝不误报 VerifiedNoOp
            if key == RepoIdentityGitConfigKey::CommitGpgSign
                && prev_gpg_bool_values == Some(&["true".to_string()][..])
            {
                exact_raw_restorable = false;
                vec![
                    OsString::from("config"),
                    OsString::from("--local"),
                    OsString::from("--replace-all"),
                    OsString::from("--"),
                    OsString::from(key_str),
                    OsString::from("true"),
                ]
            } else {
                return None;
            }
        }
        Some(Some(raw_bytes)) => {
            // 含非 UTF-8 原始字节时拒绝经 UTF-8 argv 做有损回滚，转交不确定恢复流程
            let prev_utf8 = std::str::from_utf8(raw_bytes).ok()?;
            vec![
                OsString::from("config"),
                OsString::from("--local"),
                OsString::from("--replace-all"),
                OsString::from("--"),
                OsString::from(key_str),
                OsString::from(prev_utf8),
            ]
        }
    };

    let current_cfg_bytes = pinned
        .read_pinned_config_identity_and_bytes_sync(Some(&ctx.operation_id), key, true)
        .ok()?
        .map(|(_, bytes)| bytes);
    let cmd = build_strict_pinned_identity_write_git_command(
        runner,
        target,
        pinned,
        current_target,
        current_cfg_bytes,
        &rollback_args,
        &ctx.operation_id,
    )
    .ok()?;
    let rb_out = runner
        .run_command_tracking_spawn_with_post_spawn(
            cmd,
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
            None,
            || {
                ensure_identity_session_still_active(
                    session_token,
                    ctx,
                    "session_closed_before_identity_rollback",
                )?;
                let permit = acquire_identity_spawn_permit(session_token, ctx)?;
                // 回滚启动前严格锁定 current_target 与 current_version 未发生外部漂移（绝不丢弃核验结果）
                let _ = pinned.verify_entries_matching_expected_sync(
                    Some(&ctx.operation_id),
                    key,
                    true,
                    current_target,
                    current_version,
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
            || {},
        )
        .await
        .ok()?;

    let unset_missing_ok = prev_key_vals.is_empty()
        && !rb_out.timed_out
        && !rb_out.cancelled
        && rb_out.status_code == Some(5)
        && rb_out.stderr_lossy().trim().is_empty();
    if !rb_out.success && !unset_missing_ok {
        return None;
    }

    if session_token.is_closed() {
        return None;
    }
    let path_ok = pinned
        .verify_target_paths_and_ancestors_sync(&ctx.worktree_root, &ctx.git_dir, &ctx.common_dir)
        .is_ok();
    let rb_after = pinned
        .verify_after_exec_with_version_sync(Some(&ctx.operation_id), key, had_config_before)
        .ok();
    if !path_ok {
        return None;
    }
    let (rb_target, rb_ver) = rb_after?;

    if key == RepoIdentityGitConfigKey::CommitGpgSign {
        let rb_bool =
            run_readonly_git_config_get_all(runner, target, &["--local", "--type=bool"], key_str)
                .await
                .ok()?;
        if prev_gpg_bool_values != Some(rb_bool.as_slice()) {
            return None;
        }
    }

    if !exact_raw_restorable {
        // 已将无等号 gpgSign 保护性恢复为 `true`（签名未关闭），但原词条格式已改变，绝不误报 VerifiedNoOp
        return None;
    }

    let rb_raw_entries = capture_local_config_raw_entries_async(runner, target)
        .await
        .ok()?;
    if rb_raw_entries != prev_raw_entries {
        return None;
    }
    Some((rb_target, rb_ver))
}

/// 当真实 `git config --local` 退出后检测到 `.git` 目录路径在执行期间被外部 `rename` 移走并可能替换为诱饵链接时，
/// 仅在已钉住的原目录内核句柄（`pinned.common_dir_handle`）上执行受控 `git config --local` 回滚，
/// 保护移走的原 `.git/config` 恢复写前状态且绝不触碰原路径上的诱饵目录。
#[allow(clippy::too_many_arguments)]
pub(super) async fn try_rollback_moved_pinned_dir_identity_key(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    key: RepoIdentityGitConfigKey,
    attempted_value: Option<&str>,
    prev_raw_entries: &[Vec<u8>],
    prev_gpg_bool_values: Option<&[String]>,
) {
    let (prev_key_vals, _) = partition_raw_config_entries_for_key(prev_raw_entries, key);
    if prev_key_vals.len() > 1 {
        return;
    }
    let Some(cur_raw_entries) =
        capture_pinned_fd_local_config_raw_entries_async(runner, target, pinned, &ctx.operation_id)
            .await
    else {
        return;
    };
    if !verify_config_mutation_owned_by_this_write(
        prev_raw_entries,
        &cur_raw_entries,
        key,
        attempted_value,
    ) {
        return;
    }

    let key_str = key.as_str();
    let rollback_args: Vec<OsString> = match prev_key_vals.first() {
        None => vec![
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--unset-all"),
            OsString::from("--"),
            OsString::from(key_str),
        ],
        Some(None) => {
            if key == RepoIdentityGitConfigKey::CommitGpgSign
                && prev_gpg_bool_values == Some(&["true".to_string()][..])
            {
                vec![
                    OsString::from("config"),
                    OsString::from("--local"),
                    OsString::from("--replace-all"),
                    OsString::from("--"),
                    OsString::from(key_str),
                    OsString::from("true"),
                ]
            } else {
                return;
            }
        }
        Some(Some(raw_bytes)) => {
            let Ok(prev_utf8) = std::str::from_utf8(raw_bytes) else {
                return;
            };
            vec![
                OsString::from("config"),
                OsString::from("--local"),
                OsString::from("--replace-all"),
                OsString::from("--"),
                OsString::from(key_str),
                OsString::from(prev_utf8),
            ]
        }
    };

    let Ok(cur_cfg_pair) =
        pinned.read_pinned_config_identity_and_bytes_sync(Some(&ctx.operation_id), key, true)
    else {
        return;
    };
    let (cur_cfg_id, cur_cfg_bytes) = match cur_cfg_pair {
        Some((id, bytes)) => (Some(id), Some(bytes)),
        None => (None, None),
    };
    let Ok(cmd) = build_pinned_fd_identity_git_command(
        runner,
        target,
        pinned,
        cur_cfg_id,
        cur_cfg_bytes,
        &rollback_args,
        false,
        &ctx.operation_id,
    ) else {
        return;
    };
    let _ = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
        .await;
}
