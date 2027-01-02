//! 写命令通用支撑：仓库身份与写前预期版本校验、进程环境合并、只读/写 Git 命令构造与外部 index.lock 探测。

use super::commit::CommitPrecondition;
use super::commit_oid::sanitize_hook_diagnostic;
use super::sync_progress::{
    is_non_interactive_blocked_auth_env_key, FOREGROUND_AUTH_PRESERVED_GIT_ENVS,
};
use crate::env_fix::{CancellationToken, EnvFixState, ProcessRunner};
use crate::git::reader::IndexFingerprint;
use crate::git::state::RepoStateProbe;
use crate::git::{reader, state};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode, PlatformTarget};
use crate::repo_manager::{derive_repo_id, resolve_canonical_repo_paths, RepoHandle, WriteContext};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;

pub(super) fn verify_request_repo_id(
    handle: &RepoHandle,
    request_repo_id: &str,
) -> Result<(), AppError> {
    if request_repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write request repo_id must not be empty",
        ));
    }
    if request_repo_id != handle.repo_id() {
        return Err(AppError::invalid_input(format!(
            "Write request repo_id '{request_repo_id}' does not match target repository handle '{}'",
            handle.repo_id()
        )));
    }
    Ok(())
}

pub(super) async fn verify_write_context_identity_async(
    ctx: &WriteContext,
) -> Result<(), AppError> {
    let expected_worktree = ctx.worktree_root.clone();
    let expected_git_dir = ctx.git_dir.clone();
    let expected_common_dir = ctx.common_dir.clone();
    let expected_linked = ctx.is_linked_worktree;
    let expected_repo_id = ctx.repo_id.clone();
    let operation_id = ctx.operation_id.clone();
    let base_state = ctx.base_state_version;
    let base_index = ctx.base_index_version;

    tokio::task::spawn_blocking(move || {
        let actual = resolve_canonical_repo_paths(&expected_worktree).map_err(|err| {
            AppError::stale_state(
                format!(
                    "Repository identity drifted or became unavailable at '{}': {}",
                    expected_worktree.display(),
                    err.message
                ),
                Some(operation_id.clone()),
                Some(base_state),
                Some(base_index),
            )
        })?;

        if actual.worktree_root == expected_worktree
            && actual.git_dir == expected_git_dir
            && actual.common_dir == expected_common_dir
            && actual.is_linked_worktree == expected_linked
            && derive_repo_id(&actual.git_dir) == expected_repo_id
        {
            Ok(())
        } else {
            Err(AppError::stale_state(
                format!(
                    "Repository identity drifted before Git write for '{}': expected git_dir='{}', actual git_dir='{}'",
                    expected_repo_id,
                    expected_git_dir.display(),
                    actual.git_dir.display(),
                ),
                Some(operation_id),
                Some(base_state),
                Some(base_index),
            ))
        }
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining pre-command repository identity verification: {err}"
        ))
    })?
}

pub(crate) fn check_cancelled(
    cancel: Option<&CancellationToken>,
    operation_id: &str,
    message: &str,
) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            message,
            None,
            None,
        ));
    }
    Ok(())
}

pub(crate) fn ensure_no_external_index_lock(
    git_dir: &Path,
    operation_id: &str,
) -> Result<(), AppError> {
    let lock_path = git_dir.join("index.lock");
    if fs::symlink_metadata(&lock_path).is_ok() {
        let lock_str = sanitize_hook_diagnostic(&lock_path.to_string_lossy());
        let mut err = AppError::external_lock(
            format!("External Git index lock at '{lock_str}'; refusing to write or remove it"),
            Some(lock_str),
        );
        err.operation_id = Some(operation_id.to_string());
        return Err(err);
    }
    Ok(())
}

pub(super) async fn probe_state_async(
    worktree_root: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<RepoStateProbe, AppError> {
    let wt = worktree_root.to_path_buf();
    let env = env_state.clone();
    let envs = extra_envs.to_vec();
    tokio::task::spawn_blocking(move || {
        state::probe_repo_state_with_env_and_overrides(&wt, &env, &envs)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining repository state probe: {err}"))
    })?
}

/// 支持写前取消令牌的异步仓库状态探测（取消时优先返回带 `operation_id` 的 `Cancelled` 错误，绝不误报 `GitCliFailed`，P1-R5-07）
pub(crate) async fn probe_state_async_cancellable(
    worktree_root: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    operation_id: &str,
) -> Result<RepoStateProbe, AppError> {
    check_cancelled(cancel, operation_id, "探测仓库实时状态已取消")?;
    let wt = worktree_root.to_path_buf();
    let env = env_state.clone();
    let envs = extra_envs.to_vec();
    let cancel_owned = cancel.cloned();
    let op_id = operation_id.to_string();
    let res = tokio::task::spawn_blocking(move || {
        state::probe_repo_state_with_env_overrides_and_cancel(&wt, &env, &envs, cancel_owned.as_ref())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining repository state probe: {err}"))
    })?;
    // P1-R6-12：先处理底层结果，严禁把进程树退出未确认/终止失败的 IoError 覆盖为普通 Cancelled
    match res {
        Err(mut err) => {
            if err.operation_id.is_none() {
                err.operation_id = Some(op_id);
            }
            Err(err)
        }
        Ok(probe) => {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::cancelled(
                    Some(op_id),
                    "探测仓库实时状态已取消",
                    None,
                    None,
                ));
            }
            Ok(probe)
        }
    }
}

pub(super) async fn compute_index_fingerprint_async(
    git_dir: &Path,
) -> Result<IndexFingerprint, AppError> {
    let gd = git_dir.to_path_buf();
    tokio::task::spawn_blocking(move || reader::compute_index_fingerprint(&gd))
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining index fingerprint calculation: {err}"
            ))
        })?
}

pub(super) fn commit_precondition_matches(
    baseline: &CommitPrecondition,
    probe: &RepoStateProbe,
    index_fp: &IndexFingerprint,
) -> bool {
    baseline.head_kind == probe.head_kind
        && baseline.head_branch == probe.head_branch
        && baseline.head_oid == probe.head_oid
        && baseline.operation_kind == probe.operation_kind
        && baseline.conflict_count == probe.conflict_count
        && baseline.index_fingerprint.content_equals(index_fp)
}

/// 按指定目标平台为 Git CLI 环境变量或参数准备跨平台路径（在 Windows 下剥离 `\\?\` 与 `\\?\UNC\` 扩展前缀，避免 Git 路径匹配异常）
pub(super) fn path_for_git_env_for_target(target: PlatformTarget, path: &Path) -> OsString {
    if target == PlatformTarget::Windows {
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

/// 为 Git CLI 环境变量或参数准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
pub(crate) fn path_for_git_env(path: &Path) -> OsString {
    path_for_git_env_for_target(platform::current_platform(), path)
}

/// 判定环境变量名是否属于写引擎强制锁定的仓库规范身份键（禁止被外部或测试覆盖）
pub(super) fn is_protected_repo_identity_env_key(key: &OsStr) -> bool {
    let bytes = key.as_encoded_bytes();
    bytes.eq_ignore_ascii_case(b"GIT_DIR")
        || bytes.eq_ignore_ascii_case(b"GIT_WORK_TREE")
        || bytes.eq_ignore_ascii_case(b"GIT_COMMON_DIR")
}

/// 合并句柄级隔离环境变量与单次调用显式 `extra_envs`（显式覆盖优先，保持原有顺序）
pub(super) fn merge_git_env_overrides(
    base: Vec<(OsString, OsString)>,
    overlay: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    if overlay.is_empty() {
        return base;
    }
    if base.is_empty() {
        return overlay.to_vec();
    }
    let is_windows = platform::current_platform() == PlatformTarget::Windows;
    let mut merged = Vec::with_capacity(base.len() + overlay.len());
    for (k, v) in base {
        let overridden = overlay.iter().any(|(ok, _)| {
            if is_windows {
                ok.as_encoded_bytes()
                    .eq_ignore_ascii_case(k.as_encoded_bytes())
            } else {
                ok.as_encoded_bytes() == k.as_encoded_bytes()
            }
        });
        if !overridden {
            merged.push((k, v));
        }
    }
    merged.extend(overlay.iter().cloned());
    merged
}

/// 构造绑定已验证仓库规范身份（`GIT_DIR`、`GIT_WORK_TREE` 与适用时的 `GIT_COMMON_DIR`）的写引擎 Git 命令（后台非交互默认策略，供测试快捷调用）
#[cfg(test)]
pub(super) fn build_write_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
) -> Result<std::process::Command, AppError> {
    build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        args,
        non_interactive_editor,
        AuthMode::BackgroundNonInteractive,
        &[],
    )
}

/// 构造绑定已验证仓库规范身份且可显式指定前后台认证/签名策略的写引擎 Git 命令（供测试快捷调用）
#[cfg(test)]
pub(super) fn build_write_git_command_with_auth(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
    auth_mode: AuthMode,
) -> Result<std::process::Command, AppError> {
    build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        args,
        non_interactive_editor,
        auth_mode,
        &[],
    )
}

/// 为 D0 隔离模式解析安全受控的 `core.hooksPath` 路径（P1-08 / P0-R8-04）：
/// - 若样仓默认 `<common_dir>/hooks` 存在且为安全常规目录（非符号链接/重解析点、规范路径严格位于 `common_dir` 内、直接条目均非符号链接/重解析点），
///   则锁定到 `<common_dir>/hooks`（保留样仓内受控默认 Hook，同时覆盖仓库 `.git/config` 或 `[include]` 的外部 `core.hooksPath`）；
/// - 若 `<common_dir>/hooks` 不存在，或存在符号链接/重解析点/逃逸/读取异常风险，
///   严禁回退到未验证的 `<common_dir>/.turret-d0-disabled-hooks`，统一改用经独占创建并实时验证为空的隔离临时目录（创建或验证失败则 fail-closed 返回错误）。
pub(super) fn resolve_d0_safe_hooks_path(common_dir: &Path) -> Result<OsString, AppError> {
    let default_hooks = common_dir.join("hooks");
    let verified_default_canon = match fs::symlink_metadata(&default_hooks) {
        Ok(meta) => {
            let canon_hooks_opt = if !meta.file_type().is_symlink()
                && meta.is_dir()
                && platform::is_symlink_or_reparse_point(&default_hooks)
                    .is_ok_and(|is_link| !is_link)
            {
                fs::canonicalize(&default_hooks)
                    .ok()
                    .zip(fs::canonicalize(common_dir).ok())
                    .filter(|(canon_hooks, canon_common)| {
                        canon_hooks.is_absolute() && canon_hooks.starts_with(canon_common)
                    })
                    .map(|(canon_hooks, _)| canon_hooks)
            } else {
                None
            };
            if let Some(canon_hooks) = canon_hooks_opt {
                match fs::read_dir(&canon_hooks) {
                    Ok(entries) => {
                        let all_safe = entries.into_iter().all(|entry_res| {
                            entry_res.is_ok_and(|entry| {
                                let entry_path = entry.path();
                                fs::symlink_metadata(&entry_path)
                                    .is_ok_and(|m| !m.file_type().is_symlink())
                                    && platform::is_symlink_or_reparse_point(&entry_path)
                                        .is_ok_and(|is_link| !is_link)
                            })
                        });
                        if all_safe {
                            Some(canon_hooks)
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            } else {
                None
            }
        }
        Err(_) => None,
    };

    if let Some(canon_hooks) = verified_default_canon {
        Ok(path_for_git_env(&canon_hooks))
    } else {
        let empty_hooks_dir = platform::ensure_verified_empty_hooks_dir().map_err(|err| {
            AppError::io_error(format!(
                "创建或核验 D0 禁用外部 Hook 的隔离空目录失败（已按 fail-closed 拒绝启动 Git）: {err}"
            ))
        })?;
        Ok(path_for_git_env(&empty_hooks_dir))
    }
}

/// 为 D0 隔离模式下的 Git 命令前置受控 `-c` 配置覆盖（阻断仓库本地或 `[include]` 引入的外部 Hook、Askpass、凭据助手、fsmonitor 与 SSH 命令）
pub(super) fn prepend_d0_isolation_git_config_args(
    args: &[OsString],
    safe_hooks_path: OsString,
) -> Vec<OsString> {
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(safe_hooks_path);

    let mut prefixed = Vec::with_capacity(args.len() + 10);
    prefixed.push(OsString::from("-c"));
    prefixed.push(OsString::from("core.askPass="));
    prefixed.push(OsString::from("-c"));
    prefixed.push(OsString::from("credential.helper="));
    prefixed.push(OsString::from("-c"));
    prefixed.push(OsString::from("core.fsmonitor=false"));
    prefixed.push(OsString::from("-c"));
    prefixed.push(OsString::from("core.sshCommand=ssh -o BatchMode=yes"));
    prefixed.push(OsString::from("-c"));
    prefixed.push(hooks_kv);
    prefixed.extend(args.iter().cloned());
    prefixed
}

/// 为 D0 隔离模式下的 Git 子进程锁死非交互认证环境（禁止恢复宿主 Askpass/SSH/GPG 代理，绝不污染非隔离生产模式）
pub(super) fn apply_d0_isolation_auth_env_lockdown(cmd: &mut std::process::Command) {
    cmd.env_remove("SSH_AUTH_SOCK");
    cmd.env_remove("GPG_AGENT_INFO");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GCM_INTERACTIVE", "never");
    cmd.env("GIT_ASKPASS", "");
    cmd.env("SSH_ASKPASS", "");
    cmd.env("SSH_ASKPASS_REQUIRE", "never");
    cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
}

/// 构造绑定已验证仓库规范身份、可选隔离环境变量且可显式指定前后台认证/签名策略的写引擎 Git 命令（C-R1-P1-05 / P1-10 / D0 P1-08 / P0-R8-04 / P0-R8-05）
pub(crate) fn build_write_git_command_with_auth_and_envs(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
    auth_mode: AuthMode,
    extra_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    runner.ensure_git_isolation_ready_with_extra(extra_envs)?;
    let d0_isolated = runner.is_d0_isolated();
    let effective_auth = if d0_isolated {
        AuthMode::BackgroundNonInteractive
    } else {
        auth_mode
    };
    let effective_args_owned = if d0_isolated {
        Some(prepend_d0_isolation_git_config_args(
            args,
            resolve_d0_safe_hooks_path(&ctx.common_dir)?,
        ))
    } else {
        None
    };
    let effective_args = effective_args_owned.as_deref().unwrap_or(args);

    let arg_refs: Vec<&OsStr> = effective_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        effective_auth,
        PathResolutionMode::BuiltinFastPaths,
    );

    match effective_auth {
        AuthMode::ForegroundInteractive => {
            // `build_std_command_os` 先剥离了所有继承 `GIT_*`；非隔离生产模式的前台操作显式恢复安全凭据/SSH 助手白名单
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
        AuthMode::BackgroundNonInteractive => {
            for (k, v) in extra_envs {
                if !is_protected_repo_identity_env_key(k)
                    && !is_non_interactive_blocked_auth_env_key(k)
                {
                    cmd.env(k, v);
                }
            }
        }
    }

    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }

    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    }
    if non_interactive_editor {
        cmd.env("GIT_EDITOR", "true");
        cmd.env("EDITOR", "true");
    }
    Ok(cmd)
}

/// 构造绑定指定仓库路径的只读辅助 Git 命令（无论常规或 D0 隔离，一律禁用外部 Hook 与 fsmonitor，并遵循 `GIT_OPTIONAL_LOCKS=0`、`GIT_NO_LAZY_FETCH=1` 约束，P0-R8-04 / P0-R8-05）
pub(crate) fn build_readonly_aux_git_command_for_paths(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    runner.ensure_git_isolation_ready_with_extra(extra_envs)?;
    let empty_hooks_dir = platform::ensure_verified_empty_hooks_dir().map_err(|err| {
        AppError::io_error(format!(
            "创建或核验只读辅助 Git 命令禁用外部 Hook 的隔离空目录失败: {err}"
        ))
    })?;
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));

    let d0_isolated = runner.is_d0_isolated();
    let tail_args = if args.first().map(OsString::as_os_str) == Some(OsStr::new("--no-optional-locks")) {
        &args[1..]
    } else {
        args
    };

    // 保持 `--no-optional-locks` 位于第 0 位，紧接禁用外部 fsmonitor 与外部 Hook 的全局 `-c` 覆盖
    let mut full_args = Vec::with_capacity(tail_args.len() + 12);
    full_args.push(OsString::from("--no-optional-locks"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.fsmonitor=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(hooks_kv);
    if d0_isolated {
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.askPass="));
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("credential.helper="));
        full_args.push(OsString::from("-c"));
        full_args.push(OsString::from("core.sshCommand=ssh -o BatchMode=yes"));
    }
    full_args.extend(tail_args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    for (k, v) in extra_envs {
        if !is_protected_repo_identity_env_key(k) && !is_non_interactive_blocked_auth_env_key(k) {
            cmd.env(k, v);
        }
    }
    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }
    cmd.env("GIT_DIR", path_for_git_env(git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(worktree_root));
    if common_dir != git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(common_dir));
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    // P1-R4-09：禁用部分克隆（promisor remote）隐式懒加载，防止只读预览与辅助探针下载并写入对象库
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    Ok(cmd)
}

/// 构造只读辅助 Git 子进程命令：强制带 `--no-optional-locks`、`core.fsmonitor=false`、隔离空 `core.hooksPath` 与 `GIT_OPTIONAL_LOCKS=0`，并透传隔离环境变量（P1-10 / P0-R8-04）
pub(crate) fn build_readonly_aux_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    build_readonly_aux_git_command_for_paths(
        runner,
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
        args,
        extra_envs,
    )
}
