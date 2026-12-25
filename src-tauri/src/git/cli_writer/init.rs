//! 仓库初始化执行：目标校验、目录创建/回滚与 `git init` 状态读取。

use super::clone_crypto::run_blocking_hook_propagating_panic;
use super::clone_registry::{
    ensure_no_bare_repo_or_git_metadata_in_ancestors, normalize_canonical_path_string,
    TargetPathMutexGuard,
};
use super::clone_staging::ClonePathHook;
use super::init_target::{
    inspect_target_path_entry, resolve_and_validate_repo_target_path, validate_default_branch_name,
};
use super::write_support::path_for_git_env;
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::ipc::{sanitize_diagnostic, AppError, InitRepoRequest, InitRepoResponse};
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode};
use crate::repo_manager::RepoManager;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Init 失败时对本次新建目录的安全回收结果（严禁无条件 `remove_dir_all`）
#[derive(Debug, Clone, PartialEq, Eq)]
enum InitCleanupResult {
    Removed,
    AlreadyGone,
    Retained { reason: &'static str, path: String },
}

/// 仅对节点身份与本次新建一致且确认仍为空的目录执行非递归 `fs::remove_dir`；
/// 若目录已被替换、变为符号链接或包含半成品/外来文件，完整保留现场并明确回报残留路径。
fn recover_init_created_dir_sync(
    target: &Path,
    expected_identity: platform::FileIdentity,
) -> InitCleanupResult {
    let retained_path = sanitize_diagnostic(&normalize_canonical_path_string(target));
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return InitCleanupResult::AlreadyGone,
        Err(_) => {
            return InitCleanupResult::Retained {
                reason: "failed to inspect created target directory",
                path: retained_path,
            };
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return InitCleanupResult::Retained {
            reason: "target path is no longer a regular directory",
            path: retained_path,
        };
    }
    match platform::symlink_file_identity(target) {
        Ok(actual_id) if actual_id == expected_identity => {}
        Ok(_) => {
            return InitCleanupResult::Retained {
                reason: "target directory was replaced by a different directory",
                path: retained_path,
            };
        }
        Err(_) => {
            return InitCleanupResult::Retained {
                reason: "failed to verify target directory filesystem identity",
                path: retained_path,
            };
        }
    }
    match fs::read_dir(target) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return InitCleanupResult::Retained {
                    reason: "target directory is not empty (contains partial artifacts or foreign files)",
                    path: retained_path,
                };
            }
        }
        Err(_) => {
            return InitCleanupResult::Retained {
                reason: "failed reading target directory entries",
                path: retained_path,
            };
        }
    }
    match fs::remove_dir(target) {
        Ok(()) => InitCleanupResult::Removed,
        Err(err) if err.kind() == ErrorKind::NotFound => InitCleanupResult::AlreadyGone,
        Err(_) => InitCleanupResult::Retained {
            reason: "target directory could not be safely removed as an empty directory",
            path: retained_path,
        },
    }
}

#[derive(Default)]
pub(super) struct InitInternalOptions {
    pub(super) env_state: Option<EnvFixState>,
    pub(super) extra_init_args: Vec<OsString>,
    pub(super) before_fail_cleanup_hook: Option<ClonePathHook>,
}

/// 在目标路径初始化全新本地 Git 仓库并通过 `RepoManager` 打开登记，返回真实初始快照
pub async fn init_repo(
    manager: &RepoManager,
    request: InitRepoRequest,
) -> Result<InitRepoResponse, AppError> {
    init_repo_internal(manager, request, InitInternalOptions::default()).await
}

pub(super) async fn init_repo_internal(
    manager: &RepoManager,
    request: InitRepoRequest,
    mut options: InitInternalOptions,
) -> Result<InitRepoResponse, AppError> {
    if request.operation_id.trim().is_empty() || request.operation_id.chars().any(char::is_control)
    {
        return Err(AppError::invalid_input(
            "Init operation_id must be non-empty without control characters",
        ));
    }
    let operation_id = request.operation_id.trim().to_string();
    let env_state = options
        .env_state
        .take()
        .unwrap_or_else(|| manager.env_state().clone());
    let init_extra_envs = manager.git_env_overrides();

    let requested_branch = match request.default_branch.as_deref() {
        Some(branch) => {
            Some(validate_default_branch_name(&env_state, &init_extra_envs, branch).await?)
        }
        None => None,
    };

    let raw_target = request.target_path.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        resolve_and_validate_repo_target_path(&raw_target, true)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining init_repo target path validation: {err}"
        ))
    })??;

    let _target_guard = TargetPathMutexGuard::try_acquire(
        resolved.mutex_key.clone(),
        &operation_id,
        &resolved.target_path,
    )?;

    // 在持有目标路径互斥锁的前提下准备目标目录并记录本次新建目录的底层节点身份，绝不删除已有目录、绝不跟随符号链接
    let target_for_prepare = resolved.target_path.clone();
    let parent_for_prepare = resolved.canonical_parent.clone();
    let ancestor_for_prepare = resolved.canonical_existing_ancestor.clone();
    let parent_exists = resolved.parent_exists;
    let created_target_identity = tokio::task::spawn_blocking(
        move || -> Result<Option<platform::FileIdentity>, AppError> {
            ensure_no_bare_repo_or_git_metadata_in_ancestors(&ancestor_for_prepare)?;
            if !parent_exists {
                fs::create_dir_all(&parent_for_prepare).map_err(|err| {
                    AppError::io_error(format!(
                        "Failed creating parent directory '{}': {err}",
                        parent_for_prepare.display()
                    ))
                })?;
            }
            inspect_target_path_entry(&target_for_prepare, true)?;
            let created_id = match fs::symlink_metadata(&target_for_prepare) {
                Ok(_) => None,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    fs::create_dir(&target_for_prepare).map_err(|err| {
                        AppError::io_error(format!(
                            "Failed creating target directory '{}': {err}",
                            target_for_prepare.display()
                        ))
                    })?;
                    let identity =
                        platform::symlink_file_identity(&target_for_prepare).map_err(|err| {
                            AppError::io_error(format!(
                                "Failed querying created target directory identity '{}': {err}",
                                target_for_prepare.display()
                            ))
                        })?;
                    Some(identity)
                }
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed inspecting target directory '{}': {err}",
                        target_for_prepare.display()
                    )));
                }
            };
            Ok(created_id)
        },
    )
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining init_repo directory setup: {err}"))
    })??;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(manager.git_env_overrides());
    let mut init_args = vec![
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("init"),
    ];
    if let Some(ref branch) = requested_branch {
        init_args.push(OsString::from("-b"));
        init_args.push(OsString::from(branch));
    }
    for extra in &options.extra_init_args {
        init_args.push(extra.clone());
    }
    init_args.push(OsString::from("--"));
    init_args.push(path_for_git_env(&resolved.target_path));

    let init_arg_refs: Vec<&OsStr> = init_args.iter().map(OsString::as_os_str).collect();
    let mut init_cmd = runner.build_git_std_command(
        None,
        &init_arg_refs,
        Some(&resolved.canonical_parent),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    init_cmd.env("LC_ALL", "C").env("LANG", "C");

    let mut init_out = runner
        .run_command(init_cmd, None, Some(WRITE_GIT_TIMEOUT))
        .await?;

    // 兼容不支持 `git init -b` 的极旧 Git 版本：降级为 `git init` + `symbolic-ref HEAD`
    if !init_out.success && requested_branch.is_some() && options.extra_init_args.is_empty() {
        let stderr_lower = init_out.stderr_lossy().to_ascii_lowercase();
        let unsupported_b_flag = stderr_lower.contains("unknown switch")
            || stderr_lower.contains("unknown option")
            || stderr_lower.contains("usage: git init");
        if unsupported_b_flag {
            let fallback_args = [
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("init"),
                OsString::from("--"),
                path_for_git_env(&resolved.target_path),
            ];
            let fb_refs: Vec<&OsStr> = fallback_args.iter().map(OsString::as_os_str).collect();
            let mut fb_cmd = runner.build_git_std_command(
                None,
                &fb_refs,
                Some(&resolved.canonical_parent),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            fb_cmd.env("LC_ALL", "C").env("LANG", "C");
            init_out = runner
                .run_command(fb_cmd, None, Some(WRITE_GIT_TIMEOUT))
                .await?;
            if init_out.success {
                if let Some(ref branch) = requested_branch {
                    let sym_ref = format!("refs/heads/{branch}");
                    let sym_args = [
                        OsString::from("-C"),
                        path_for_git_env(&resolved.target_path),
                        OsString::from("symbolic-ref"),
                        OsString::from("HEAD"),
                        OsString::from(sym_ref),
                    ];
                    let sym_refs: Vec<&OsStr> = sym_args.iter().map(OsString::as_os_str).collect();
                    let mut sym_cmd = runner.build_git_std_command(
                        None,
                        &sym_refs,
                        Some(&resolved.canonical_parent),
                        AuthMode::BackgroundNonInteractive,
                        PathResolutionMode::BuiltinFastPaths,
                    );
                    sym_cmd.env("LC_ALL", "C").env("LANG", "C");
                    init_out = runner
                        .run_command(sym_cmd, None, Some(WRITE_GIT_TIMEOUT))
                        .await?;
                }
            }
        }
    }

    if !init_out.success {
        if let Some(hook) = options.before_fail_cleanup_hook.take() {
            let target_for_hook = resolved.target_path.clone();
            run_blocking_hook_propagating_panic(
                move || hook(&target_for_hook),
                "init before_fail_cleanup_hook",
            )
            .await?;
        }
        let mut err = init_out.to_git_error("git init failed", Some(operation_id));
        // 仅对本次新建且底层身份未变、确认仍为空的目录执行非递归 `fs::remove_dir`；
        // 目录已被替换或存在半成品/外来文件时保留现场并明确报告残留路径
        if let Some(expected_identity) = created_target_identity {
            let cleanup_target = resolved.target_path.clone();
            let cleanup_res = tokio::task::spawn_blocking(move || {
                recover_init_created_dir_sync(&cleanup_target, expected_identity)
            })
            .await
            .unwrap_or_else(|_| InitCleanupResult::Retained {
                reason: "failed joining init cleanup task",
                path: sanitize_diagnostic(&normalize_canonical_path_string(&resolved.target_path)),
            });
            match cleanup_res {
                InitCleanupResult::Removed | InitCleanupResult::AlreadyGone => {}
                InitCleanupResult::Retained { reason, path } => {
                    err.message = format!(
                        "{}; retained directory at '{}' ({reason})",
                        err.message, path
                    );
                    err = err.with_sanitized_details(serde_json::json!({
                        "retainedPath": path,
                        "cleanupReason": reason,
                    }));
                }
            }
        }
        return Err(err);
    }

    let verify_target = resolved.target_path.clone();
    let canonical_target = tokio::task::spawn_blocking(move || -> Result<PathBuf, AppError> {
        let meta = fs::symlink_metadata(&verify_target).map_err(|err| {
            AppError::io_error(format!(
                "Failed verifying initialized repository '{}': {err}",
                verify_target.display()
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(AppError::io_error(format!(
                "Initialized repository path '{}' is not a regular directory",
                verify_target.display()
            )));
        }
        let dot_git = verify_target.join(".git");
        let git_meta = fs::symlink_metadata(&dot_git).map_err(|err| {
            AppError::io_error(format!(
                "Initialized repository missing .git directory at '{}': {err}",
                dot_git.display()
            ))
        })?;
        if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
            return Err(AppError::io_error(format!(
                "Initialized repository .git entry at '{}' is not a regular directory",
                dot_git.display()
            )));
        }
        fs::canonicalize(&verify_target).map_err(|err| {
            AppError::io_error(format!(
                "Failed canonicalizing initialized repository '{}': {err}",
                verify_target.display()
            ))
        })
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining post-init repository verification: {err}"
        ))
    })??;

    let (handle, snapshot) = manager.open_repo_handle(&canonical_target, None).await?;
    let default_branch = snapshot
        .head_branch
        .clone()
        .or(requested_branch)
        .unwrap_or_else(|| "main".to_string());

    Ok(InitRepoResponse {
        repo_id: handle.repo_id().to_string(),
        worktree_path: snapshot.worktree_path.clone(),
        git_dir_path: snapshot.git_dir_path.clone(),
        default_branch,
        snapshot,
    })
}
