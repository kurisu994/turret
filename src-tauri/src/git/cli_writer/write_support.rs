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

pub(super) fn check_cancelled(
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

pub(super) fn ensure_no_external_index_lock(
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
        && baseline.head_oid == probe.head_oid
        && baseline.operation_kind == probe.operation_kind
        && baseline.conflict_count == probe.conflict_count
        && baseline.index_fingerprint.content_equals(index_fp)
}

/// 为 Git CLI 环境变量或参数准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
pub(super) fn path_for_git_env(path: &Path) -> OsString {
    if platform::current_platform() == PlatformTarget::Windows {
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
) -> std::process::Command {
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
) -> std::process::Command {
    build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        args,
        non_interactive_editor,
        auth_mode,
        &[],
    )
}

/// 构造绑定已验证仓库规范身份、可选隔离环境变量且可显式指定前后台认证/签名策略的写引擎 Git 命令（C-R1-P1-05 / P1-10）
pub(super) fn build_write_git_command_with_auth_and_envs(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
    auth_mode: AuthMode,
    extra_envs: &[(OsString, OsString)],
) -> std::process::Command {
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        auth_mode,
        PathResolutionMode::BuiltinFastPaths,
    );

    match auth_mode {
        AuthMode::ForegroundInteractive => {
            // `build_std_command_os` 先剥离了所有继承 `GIT_*`；用户主动前台操作显式恢复安全凭据/SSH 助手白名单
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

    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    }
    if non_interactive_editor {
        cmd.env("GIT_EDITOR", "true");
        cmd.env("EDITOR", "true");
    }
    cmd
}

/// 构造只读辅助 Git 子进程命令：强制带 `--no-optional-locks` 与 `GIT_OPTIONAL_LOCKS=0`，并透传隔离环境变量（P1-10）
pub(super) fn build_readonly_aux_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> std::process::Command {
    let mut full_args = Vec::with_capacity(args.len() + 1);
    if args.first().map(OsString::as_os_str) != Some(OsStr::new("--no-optional-locks")) {
        full_args.push(OsString::from("--no-optional-locks"));
    }
    full_args.extend(args.iter().cloned());
    let mut cmd = build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &full_args,
        false,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    );
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}
