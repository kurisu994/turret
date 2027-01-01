//! 同步 Git 命令构造、认证与非交互环境参数装配及清理结果类型。

use super::sync_progress::{
    effective_sync_auth_mode, is_non_interactive_blocked_auth_env_key,
    FOREGROUND_AUTH_PRESERVED_GIT_ENVS,
};
use super::write_support::{
    apply_d0_isolation_auth_env_lockdown, is_protected_repo_identity_env_key, path_for_git_env,
    prepend_d0_isolation_git_config_args, resolve_d0_safe_hooks_path,
};
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::ipc::{AppError, SyncAuthMode};
use crate::platform::{AuthMode, PathResolutionMode};
use crate::repo_manager::WriteContext;
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// 构造远程同步或只读远端探测 Git 子进程命令（基于显式仓库路径，无写锁依赖，W4A-R2-P1-05）
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_sync_git_command_for_paths(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    args: &[OsString],
    auth_mode: SyncAuthMode,
    non_interactive_editor: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    runner.ensure_git_isolation_ready_with_extra(extra_envs)?;
    let d0_isolated = runner.is_d0_isolated();
    let effective_mode = effective_sync_auth_mode(auth_mode, d0_isolated);
    let platform_auth = match effective_mode {
        SyncAuthMode::ForegroundInteractive => AuthMode::ForegroundInteractive,
        SyncAuthMode::NonInteractive => AuthMode::BackgroundNonInteractive,
    };

    let mut full_args: Vec<OsString> = Vec::with_capacity(args.len() + 6);
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("color.ui=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.quotePath=false"));
    if non_interactive_editor {
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.editor=true"));
    }
    if effective_mode == SyncAuthMode::NonInteractive && !d0_isolated {
        // 仅作用于本次子进程，阻断仓库/全局 core.askPass 弹出交互提示，绝不修改任何 gitconfig 文件
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.askPass="));
    }
    full_args.extend(args.iter().cloned());

    let final_args = if d0_isolated {
        prepend_d0_isolation_git_config_args(
            &full_args,
            resolve_d0_safe_hooks_path(common_dir)?,
        )
    } else {
        full_args
    };

    let arg_refs: Vec<&OsStr> = final_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(worktree_root),
        platform_auth,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_DIR", path_for_git_env(git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(worktree_root));
    if common_dir != git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(common_dir));
    }
    cmd.env("LC_ALL", "C").env("LANG", "C");
    if non_interactive_editor {
        cmd.env("GIT_EDITOR", "true");
        cmd.env("EDITOR", "true");
    }

    match effective_mode {
        SyncAuthMode::ForegroundInteractive => {
            // `build_std_command_os` 先统一剥离了所有继承 `GIT_*` 变量；非隔离前台模式显式恢复安全凭据/SSH 助手白名单
            for &key in FOREGROUND_AUTH_PRESERVED_GIT_ENVS {
                if let Some(val) = std::env::var_os(key) {
                    if !val.is_empty() {
                        cmd.env(key, val);
                    }
                }
            }
            for (k, v) in extra_envs {
                if !is_protected_repo_identity_env_key(k) {
                    cmd.env(k, v);
                }
            }
        }
        SyncAuthMode::NonInteractive => {
            let mut custom_ssh_cmd: Option<OsString> = None;
            for (k, v) in extra_envs {
                if is_protected_repo_identity_env_key(k) {
                    continue;
                }
                if !d0_isolated
                    && k.as_encoded_bytes()
                        .eq_ignore_ascii_case(b"GIT_SSH_COMMAND")
                {
                    custom_ssh_cmd = Some(v.clone());
                    continue;
                }
                if is_non_interactive_blocked_auth_env_key(k) {
                    continue;
                }
                cmd.env(k, v);
            }
            if d0_isolated {
                apply_d0_isolation_auth_env_lockdown(&mut cmd);
            } else {
                // 无论宿主环境或测试注入了何种凭据助手，NonInteractive 均强制阻断交互认证
                cmd.env("GIT_TERMINAL_PROMPT", "0");
                cmd.env("GCM_INTERACTIVE", "never");
                cmd.env("GIT_ASKPASS", "");
                cmd.env("SSH_ASKPASS", "");
                cmd.env("SSH_ASKPASS_REQUIRE", "never");
                let effective_ssh = match custom_ssh_cmd {
                    Some(raw) if !raw.is_empty() => {
                        let text = raw.to_string_lossy();
                        if text.to_ascii_lowercase().contains("batchmode=yes") {
                            raw
                        } else {
                            let mut merged = raw;
                            merged.push(" -o BatchMode=yes");
                            merged
                        }
                    }
                    _ => OsString::from("ssh -o BatchMode=yes"),
                };
                cmd.env("GIT_SSH_COMMAND", effective_ssh);
            }
        }
    }

    Ok(cmd)
}

/// 构造远程同步（Fetch / Pull / Push）Git 子进程命令：
/// - 绑定经校验的仓库规范身份（`GIT_DIR` / `GIT_WORK_TREE` / 可选 `GIT_COMMON_DIR`）与 `LC_ALL=C`；
/// - 非隔离生产模式 `ForegroundInteractive`：保留系统 `SSH_AUTH_SOCK`、`GIT_ASKPASS`、`SSH_ASKPASS`、`GCM_*` 等凭据助手，严禁强塞 `GIT_TERMINAL_PROMPT=0`；
/// - `NonInteractive` 或 D0 隔离模式：强制阻断宿主 Askpass/SSH 认证助手；D0 隔离模式额外约束 `core.hooksPath`、`credential.helper` 与 `core.fsmonitor`（P1-08）。
pub(crate) fn build_sync_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    auth_mode: SyncAuthMode,
    non_interactive_editor: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    build_sync_git_command_for_paths(
        runner,
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
        args,
        auth_mode,
        non_interactive_editor,
        extra_envs,
    )
}

/// 同步子进程树的退出确认与终止清理状态（R1-P1-09：严禁静默丢弃或提前结算未确认进程树）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SyncProcessCleanupOutcome {
    /// 子进程未启动或已严格确认整棵进程树（含全部后代进程与输出管道 EOF）完全退出
    ConfirmedExited,
    /// 平台进程树终止明确失败，已保留后台监管责任，绝不可提前结算
    TerminationFailed(String),
    /// 未能在确认窗口内证实整棵进程树退出（含管道未 EOF 或正常退出后二次清理未确认），绝不可提前结算
    ExitUnconfirmed(String),
}

impl SyncProcessCleanupOutcome {
    pub(super) fn is_unconfirmed(&self) -> bool {
        !matches!(self, Self::ConfirmedExited)
    }

    pub(super) fn state_label(&self) -> &'static str {
        match self {
            Self::ConfirmedExited => "ConfirmedExited",
            Self::TerminationFailed(_) => "TerminationFailed",
            Self::ExitUnconfirmed(_) => "ExitUnconfirmed",
        }
    }

    pub(super) fn detail(&self) -> Option<&str> {
        match self {
            Self::ConfirmedExited => None,
            Self::TerminationFailed(d) | Self::ExitUnconfirmed(d) => Some(d.as_str()),
        }
    }
}

/// 同步子进程受监管执行结果（显式区分是否已实际启动子进程、根进程退出状态、整树退出确认/清理状态及 stdout 截断与完整性状态）
pub(super) struct SyncGitExecOutcome {
    pub(super) output: CommandOutput,
    pub(super) spawned: bool,
    pub(super) root_succeeded: bool,
    pub(super) cleanup_outcome: SyncProcessCleanupOutcome,
    pub(super) stdout_truncated: bool,
    pub(super) stdout_stream_incomplete: bool,
}
