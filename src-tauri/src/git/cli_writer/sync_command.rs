//! 同步 Git 命令构造、认证与非交互环境参数装配及清理结果类型。

use super::sync_progress::{
    is_non_interactive_blocked_auth_env_key, FOREGROUND_AUTH_PRESERVED_GIT_ENVS,
};
use super::write_support::{is_protected_repo_identity_env_key, path_for_git_env};
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::ipc::SyncAuthMode;
use crate::platform::{AuthMode, PathResolutionMode};
use crate::repo_manager::WriteContext;
use std::ffi::{OsStr, OsString};

/// 构造远程同步（Fetch / Pull / Push）Git 子进程命令：
/// - 绑定经校验的仓库规范身份（`GIT_DIR` / `GIT_WORK_TREE` / 可选 `GIT_COMMON_DIR`）与 `LC_ALL=C`；
/// - `ForegroundInteractive`：保留系统 `SSH_AUTH_SOCK`、`GIT_ASKPASS`、`SSH_ASKPASS`、`GCM_*` 等凭据助手，严禁强塞 `GIT_TERMINAL_PROMPT=0`；
/// - `NonInteractive`：强制注入 `-c core.askPass=`、`GIT_TERMINAL_PROMPT=0`、`GCM_INTERACTIVE=never`、`GIT_ASKPASS=""`、`SSH_ASKPASS=""` 与 SSH `BatchMode=yes`（仅作用于本次子进程，绝不污染用户 gitconfig）。
pub(super) fn build_sync_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    auth_mode: SyncAuthMode,
    non_interactive_editor: bool,
    extra_envs: &[(OsString, OsString)],
) -> std::process::Command {
    let platform_auth = match auth_mode {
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
    if auth_mode == SyncAuthMode::NonInteractive {
        // 仅作用于本次子进程，阻断仓库/全局 core.askPass 弹出交互提示，绝不修改任何 gitconfig 文件
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.askPass="));
    }
    full_args.extend(args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        platform_auth,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    }
    cmd.env("LC_ALL", "C").env("LANG", "C");
    if non_interactive_editor {
        cmd.env("GIT_EDITOR", "true");
        cmd.env("EDITOR", "true");
    }

    match auth_mode {
        SyncAuthMode::ForegroundInteractive => {
            // `build_std_command_os` 先统一剥离了所有继承 `GIT_*` 变量；前台模式显式恢复安全凭据/SSH 助手白名单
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
                if k.as_encoded_bytes()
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

    cmd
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

/// 同步子进程受监管执行结果（显式区分根进程退出状态与整树退出确认/清理状态）
pub(super) struct SyncGitExecOutcome {
    pub(super) output: CommandOutput,
    pub(super) root_succeeded: bool,
    pub(super) cleanup_outcome: SyncProcessCleanupOutcome,
}
