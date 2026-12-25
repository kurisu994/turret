//! 固定 FD 身份写 Git 命令构造（严格普通与测试变体）。

use super::identity_config_guard::VerifiedLocalConfigTarget;
use super::identity_core::IdentityGitTarget;
use super::identity_pinned::PinnedLocalConfigSession;
use super::sync_progress::is_non_interactive_blocked_auth_env_key;
use super::write_support::is_protected_repo_identity_env_key;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode};
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

/// 在钉住目录句柄存活期间，以纯 `git config --local` 独立 argv 构造锚定到 `common_dir` 内核目录节点的写入子进程命令（保留既有辅助入口供直接句柄测试使用）
#[cfg(test)]
pub(super) fn build_pinned_identity_write_git_command(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    args: &[OsString],
    operation_id: &str,
) -> Result<std::process::Command, AppError> {
    let mut full_args = Vec::with_capacity(args.len() + 2);
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("color.ui=false"));
    full_args.extend(args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    for (k, v) in target.extra_envs {
        if !is_protected_repo_identity_env_key(k) && !is_non_interactive_blocked_auth_env_key(k) {
            cmd.env(k, v);
        }
    }

    pinned
        .common_dir_handle()
        .bind_command_cwd(&mut cmd)
        .map_err(|err| {
            let mut app_err = AppError::io_error(format!(
                "将 git config --local 子进程绑定至已钉住目录 '{}' 失败: {err}",
                target.common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "pinned_dir_command_bind_failed",
                "commonGitDirPath": target.common_dir.to_string_lossy(),
            }));
            app_err.operation_id = Some(operation_id.to_string());
            app_err.sanitize()
        })?;

    cmd.env("GIT_DIR", ".");
    cmd.env("GIT_COMMON_DIR", ".");
    cmd.env_remove("GIT_WORK_TREE");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    Ok(cmd)
}

/// 生产路径专用严格身份写入子进程命令构造器（直接针对已钉住真实目标仓执行 `git config --local`）
pub(super) fn build_strict_pinned_identity_write_git_command(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    expected_target: &VerifiedLocalConfigTarget,
    expected_config_bytes: Option<Arc<[u8]>>,
    args: &[OsString],
    operation_id: &str,
) -> Result<std::process::Command, AppError> {
    let mut full_args = Vec::with_capacity(args.len() + 2);
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("color.ui=false"));
    full_args.extend(args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    for (k, v) in target.extra_envs {
        if !is_protected_repo_identity_env_key(k) && !is_non_interactive_blocked_auth_env_key(k) {
            cmd.env(k, v);
        }
    }

    pinned
        .common_dir_handle()
        .bind_strict_identity_command_cwd(
            &mut cmd,
            pinned.common_dir_ancestors(),
            expected_target.config_identity,
            expected_config_bytes,
        )
        .map_err(|err| {
            let mut app_err = AppError::io_error(format!(
                "将 git config --local 子进程严格绑定至已钉住目录 '{}' 失败: {err}",
                target.common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "pinned_dir_command_bind_failed",
                "commonGitDirPath": target.common_dir.to_string_lossy(),
            }));
            app_err.operation_id = Some(operation_id.to_string());
            app_err.sanitize()
        })?;

    cmd.env("GIT_DIR", ".");
    cmd.env("GIT_COMMON_DIR", ".");
    cmd.env_remove("GIT_WORK_TREE");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    Ok(cmd)
}

/// 仅锚定在已持有的 `common_dir` 内核目录句柄上构造真实 `git config --local` 回滚/只读命令：
/// 当 `.git` 目录在执行期间被外部 `rename` 移走并替换为诱饵链接时，绝不经由原路径解析，
/// 仅在已钉住的原目录节点上以 `GIT_DIR=.` 操作，100% 隔离仓外诱饵。
#[allow(clippy::too_many_arguments)]
pub(super) fn build_pinned_fd_identity_git_command(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    expected_config_identity: Option<platform::FileIdentity>,
    expected_config_bytes: Option<Arc<[u8]>>,
    args: &[OsString],
    readonly: bool,
    operation_id: &str,
) -> Result<std::process::Command, AppError> {
    let mut full_args = Vec::with_capacity(args.len() + 3);
    if readonly {
        full_args.push(OsString::from("--no-optional-locks"));
    }
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("color.ui=false"));
    full_args.extend(args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    for (k, v) in target.extra_envs {
        if !is_protected_repo_identity_env_key(k) && !is_non_interactive_blocked_auth_env_key(k) {
            cmd.env(k, v);
        }
    }

    let bind_res = if readonly {
        pinned.common_dir_handle().bind_command_cwd(&mut cmd)
    } else {
        pinned
            .common_dir_handle()
            .bind_pinned_fd_identity_command_cwd(
                &mut cmd,
                expected_config_identity,
                expected_config_bytes,
            )
    };
    bind_res.map_err(|err| {
        let mut app_err = AppError::io_error(format!(
            "将锚定目录句柄上的 git config 命令绑定至已钉住目录 '{}' 失败: {err}",
            target.common_dir.display()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "pinned_dir_command_bind_failed",
            "commonGitDirPath": target.common_dir.to_string_lossy(),
        }));
        app_err.operation_id = Some(operation_id.to_string());
        app_err.sanitize()
    })?;

    cmd.env("GIT_DIR", ".");
    cmd.env("GIT_COMMON_DIR", ".");
    cmd.env_remove("GIT_WORK_TREE");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if readonly {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    Ok(cmd)
}
