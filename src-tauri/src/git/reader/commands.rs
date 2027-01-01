//! 只读 Git 命令构造与执行。

use super::{FrozenRepoIdentity, RepoConsistencyAnchor};
use crate::env_fix::CancellationToken;
use crate::env_fix::CommandOutput;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform;
use crate::platform::AuthMode;
use crate::platform::PathResolutionMode;
use crate::repo_manager::RepoHandle;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

/// 全只读 Git 命令固定全局参数（严禁写可选锁、禁 Split Index 副作用、禁用隐式刷新 Index、强制字面量 pathspec、禁色、禁用 fsmonitor/C 转义/自动 GC、固定空白上下文行前导空格，P0-R6-03 / P2-N01）
pub(super) const READONLY_GIT_GLOBAL_ARGS: &[&str] = &[
    "--no-optional-locks",
    "--literal-pathspecs",
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.quotePath=false",
    "-c",
    "gc.auto=0",
    "-c",
    "diff.autoRefreshIndex=false",
    "-c",
    "diff.suppressBlankEmpty=false",
    "-c",
    "color.ui=false",
];

/// 已确认的规范仓库身份绑定（用于将只读 Git 子进程显式锁定至 `GIT_DIR` / `GIT_WORK_TREE` / `GIT_COMMON_DIR`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitRepoBinding {
    pub(crate) worktree_root: PathBuf,
    pub(crate) git_dir: PathBuf,
    pub(crate) common_dir: PathBuf,
    pub(crate) is_linked_worktree: bool,
}

impl GitRepoBinding {
    pub(crate) fn from_handle(handle: &RepoHandle) -> Self {
        Self {
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: handle.is_linked_worktree(),
        }
    }

    pub(crate) fn from_write_context(ctx: &crate::repo_manager::WriteContext) -> Self {
        Self {
            worktree_root: ctx.worktree_root.clone(),
            git_dir: ctx.git_dir.clone(),
            common_dir: ctx.common_dir.clone(),
            is_linked_worktree: ctx.is_linked_worktree,
        }
    }

    pub(super) fn from_anchor(anchor: &RepoConsistencyAnchor) -> Self {
        Self {
            worktree_root: anchor.canonical_worktree_root.clone(),
            git_dir: anchor.canonical_git_dir.clone(),
            common_dir: anchor.canonical_common_dir.clone(),
            is_linked_worktree: anchor.is_linked_worktree,
        }
    }

    pub(super) fn from_frozen(frozen: &FrozenRepoIdentity) -> Self {
        Self {
            worktree_root: frozen.worktree_root.clone(),
            git_dir: frozen.git_dir.clone(),
            common_dir: frozen.common_dir.clone(),
            is_linked_worktree: frozen.is_linked_worktree,
        }
    }
}

/// 为 Git CLI 环境变量准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
pub(super) fn path_for_git_env(path: &Path) -> OsString {
    if platform::current_platform() == platform::PlatformTarget::Windows {
        if let Some(text) = path.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                return OsString::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = text.strip_prefix(r"\\?\") {
                let bytes = rest.as_bytes();
                if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    return OsString::from(rest);
                }
            }
        }
    }
    path.as_os_str().to_os_string()
}

/// 构造显式绑定仓库规范身份（`GIT_DIR` / `GIT_WORK_TREE` / 适用时 `GIT_COMMON_DIR`）并清理外部干扰 `GIT_*` 的只读 Git 命令（P0-R8-04 / P0-R8-05）
pub(super) fn build_readonly_git_command(
    runner: &ProcessRunner,
    cwd: &Path,
    binding: Option<&GitRepoBinding>,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
) -> Result<std::process::Command, AppError> {
    runner.ensure_git_isolation_ready()?;
    let empty_hooks_dir = platform::ensure_verified_empty_hooks_dir().map_err(|err| {
        AppError::io_error(format!(
            "创建或核验只读 Git 命令禁用外部 Hook 的隔离空目录失败: {err}"
        ))
    })?;
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));

    let mut full_args: Vec<OsString> = Vec::with_capacity(
        READONLY_GIT_GLOBAL_ARGS.len() + extra_global_args.len() + subcommand_args.len() + 10,
    );
    for arg in READONLY_GIT_GLOBAL_ARGS {
        full_args.push(OsString::from(arg));
    }
    // P0-R8-04：无论常规还是 D0 隔离，只读 Git 命令一律指向经独占创建并验证为空的隔离 Hook 目录
    full_args.push(OsString::from("-c"));
    full_args.push(hooks_kv);
    if runner.is_d0_isolated() {
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.askPass="));
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("credential.helper="));
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.sshCommand=ssh -o BatchMode=yes"));
    }
    full_args.extend(extra_global_args.iter().cloned());
    full_args.extend(subcommand_args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(cwd),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    // P1-R4-09：只读读取同样禁用 promisor 隐式对象下载与对象库写入
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    if let Some(repo_binding) = binding {
        cmd.env("GIT_DIR", path_for_git_env(&repo_binding.git_dir));
        cmd.env(
            "GIT_WORK_TREE",
            path_for_git_env(&repo_binding.worktree_root),
        );
        if repo_binding.common_dir != repo_binding.git_dir {
            cmd.env("GIT_COMMON_DIR", path_for_git_env(&repo_binding.common_dir));
        } else {
            cmd.env_remove("GIT_COMMON_DIR");
        }
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    Ok(cmd)
}

/// 组装显式绑定仓库规范身份并带全套防写入与防颜色污染参数的只读 Git 子进程并异步执行
pub(super) async fn run_readonly_git(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        extra_global_args,
        subcommand_args,
    )?;
    runner.run_command(cmd, cancel, Some(timeout)).await
}

/// 统一执行只读 Git 命令并优先将取消结果映射为 `AppErrorCode::Cancelled`（防止上层误报为 GitCliFailed/InvalidInput/StaleState，P1-R4-08）
pub(super) async fn run_readonly_git_checked(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
    cancel_message: &str,
) -> Result<CommandOutput, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(None, cancel_message, None, None));
    }
    let output = run_readonly_git(
        runner,
        binding,
        extra_global_args,
        subcommand_args,
        cancel,
        timeout,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(None, cancel_message, None, None));
    }
    Ok(output)
}

/// 在排他临时目录内执行无仓库上下文的只读 Git 命令（仅供 `git diff --no-index` 使用，不绑定仓库 `GIT_DIR`）
pub(super) async fn run_readonly_git_no_repo(
    runner: &ProcessRunner,
    cwd: &Path,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let cmd = build_readonly_git_command(runner, cwd, None, extra_global_args, subcommand_args)?;
    runner.run_command(cmd, cancel, Some(timeout)).await
}

/// 强制 `LC_ALL=C` / `LANG=C` 运行绑定仓库规范身份的只读 Git 子进程（保证 `%(upstream:track)` 等格式输出不受宿主语言影响）
pub(super) async fn run_readonly_git_c_locale(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let mut cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        extra_global_args,
        subcommand_args,
    )?;
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    runner.run_command(cmd, cancel, Some(timeout)).await
}
