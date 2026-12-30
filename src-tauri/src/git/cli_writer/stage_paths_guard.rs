//! 写路径安全守卫：拒绝符号链接父级穿越、校验仓库内路径并写入 NUL 分隔路径文件。

use super::process_stdin::run_command_with_stdin_file;
use super::stage_state::{NulPathFileGuard, ValidatedWritePath};
use super::write_errors::classify_git_write_error;
use super::write_support::build_write_git_command_with_auth_and_envs;
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader;
use crate::ipc::AppError;
use crate::platform;
use crate::platform::{AuthMode, ExclusiveTempDir};
use crate::repo_manager::WriteContext;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path};

pub(super) async fn write_nul_paths_temp_file_async(
    prefix: &'static str,
    paths: Vec<Vec<u8>>,
) -> Result<NulPathFileGuard, AppError> {
    tokio::task::spawn_blocking(move || -> Result<NulPathFileGuard, AppError> {
        let dir = ExclusiveTempDir::new(prefix).map_err(|err| {
            AppError::io_error(format!(
                "Failed creating temporary pathspec directory: {err}"
            ))
        })?;
        let file_path = dir.path().join("paths.nul");
        let total_len: usize = paths.iter().map(|p| p.len().saturating_add(1)).sum();
        let mut payload = Vec::with_capacity(total_len);
        for p in paths {
            payload.extend_from_slice(&p);
            payload.push(0);
        }
        fs::write(&file_path, &payload).map_err(|err| {
            AppError::io_error(format!("Failed writing temporary pathspec file: {err}"))
        })?;
        Ok(NulPathFileGuard {
            _dir: dir,
            file_path,
        })
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining temporary pathspec file setup: {err}"
        ))
    })?
}

pub(super) async fn run_update_index_force_remove(
    ctx: &WriteContext,
    paths: Vec<Vec<u8>>,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let nul_guard = write_nul_paths_temp_file_async("turret-update-index", paths).await?;
    let open_path = nul_guard.file_path().to_path_buf();
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&open_path))
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining temporary stdin file open: {err}"))
        })?
        .map_err(|err| {
            AppError::io_error(format!(
                "Failed opening temporary update-index stdin: {err}"
            ))
        })?;

    let runner =
        ProcessRunner::new(ctx.env_state.clone()).with_extra_envs(ctx.git_env_overrides.clone());
    let args = [
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("update-index"),
        OsString::from("--force-remove"),
        OsString::from("-z"),
        OsString::from("--stdin"),
    ];
    let cmd = build_write_git_command_with_auth_and_envs(
        &runner,
        ctx,
        &args,
        false,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    )?;
    let output = run_command_with_stdin_file(
        &ctx.env_state,
        cmd,
        stdin_file,
        ctx.cancel.as_ref(),
        Some(WRITE_GIT_TIMEOUT),
    )
    .await?;
    drop(nul_guard);

    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("{op_label} cancelled"),
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            op_label,
        ));
    }

    Ok(())
}

/// 批量校验并解码仓内相对路径列表（非空、去重、防穿越、拒 `.git` 元数据路径与 NUL 字节）
pub(super) async fn validate_write_repo_paths_async(
    canonical_worktree_root: &Path,
    paths: &[String],
) -> Result<Vec<ValidatedWritePath>, AppError> {
    if paths.is_empty() {
        return Err(AppError::invalid_input(
            "Repository paths list must not be empty",
        ));
    }

    let wt = canonical_worktree_root.to_path_buf();
    let owned_paths = paths.to_vec();
    tokio::task::spawn_blocking(move || validate_write_repo_paths_sync(&wt, &owned_paths))
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining write path validation task: {err}"))
        })?
}

pub(super) fn validate_write_repo_paths_sync(
    canonical_worktree_root: &Path,
    paths: &[String],
) -> Result<Vec<ValidatedWritePath>, AppError> {
    if paths.is_empty() {
        return Err(AppError::invalid_input(
            "Repository paths list must not be empty",
        ));
    }

    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(paths.len());
    let mut validated: Vec<ValidatedWritePath> = Vec::with_capacity(paths.len());

    for encoded in paths {
        let item = validate_single_write_path(canonical_worktree_root, encoded)?;
        if seen.insert(item.raw_bytes.clone()) {
            validated.push(item);
        }
    }

    Ok(validated)
}

/// 校验单个写操作相对路径：解码 `gitraw:` / UTF-8 原始字节，拒绝绝对路径、`..` 穿越、`.git` 段、NUL 与符号链接目录穿越
pub(super) fn validate_single_write_path(
    canonical_worktree_root: &Path,
    encoded_repo_path: &str,
) -> Result<ValidatedWritePath, AppError> {
    if encoded_repo_path.is_empty() {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    let raw_bytes = reader::decode_repo_path_bytes(encoded_repo_path)?;
    if raw_bytes.is_empty() {
        return Err(AppError::invalid_input(
            "Decoded repository path cannot be empty",
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "Repository path cannot contain NUL bytes",
        ));
    }
    let is_windows = platform::current_platform() == platform::PlatformTarget::Windows;
    if raw_bytes[0] == b'/' || (is_windows && raw_bytes[0] == b'\\') {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }
    if is_windows && raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return Err(AppError::invalid_input(
            "Repository path cannot contain a drive letter prefix",
        ));
    }

    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(AppError::invalid_input(
                "Repository path contains invalid or parent-traversal segment",
            ));
        }
        if seg.eq_ignore_ascii_case(b".git") {
            return Err(AppError::invalid_input(
                "Repository path cannot target .git metadata directory",
            ));
        }
    }

    // P1-R5-05：仅 Windows 将 `\` 视为路径分隔符并拦截反斜杠穿越与 `.git` 段；POSIX 保留 `\draft.txt`、`cache\..\empty` 等合法文件名
    if is_windows {
        for seg in raw_bytes.split(|&b| b == b'/' || b == b'\\') {
            if seg.is_empty() || seg == b"." || seg == b".." {
                return Err(AppError::invalid_input(
                    "Repository path cannot contain parent-directory traversal segment",
                ));
            }
            if seg.eq_ignore_ascii_case(b".git") {
                return Err(AppError::invalid_input(
                    "Repository path cannot target .git metadata directory",
                ));
            }
        }
    }

    let rel_path = platform::path_buf_from_raw_bytes(&raw_bytes).map_err(|err| {
        AppError::invalid_input(format!("Invalid repository path encoding: {err}"))
    })?;
    if rel_path.is_absolute() {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }

    let mut comp_count = 0usize;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                    return Err(AppError::invalid_input(
                        "Repository path cannot target .git metadata directory",
                    ));
                }
                comp_count += 1;
            }
            Component::ParentDir
            | Component::CurDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(AppError::invalid_input(
                    "Repository path must contain only normal relative path segments",
                ));
            }
        }
    }
    if comp_count == 0 {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    ensure_no_symlink_parent_traversal(canonical_worktree_root, &rel_path)?;

    Ok(ValidatedWritePath {
        raw_bytes,
        rel_path,
    })
}

fn ensure_no_symlink_parent_traversal(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<(), AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.len() <= 1 {
        return Ok(());
    }

    let mut cursor = canonical_worktree_root.to_path_buf();
    for seg in &components[..components.len() - 1] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let is_reparse = platform::is_symlink_or_reparse_point(&cursor).map_err(|err| {
                    AppError::io_error(format!(
                        "检查父目录 '{}' 符号链接/重解析点属性失败: {err}",
                        cursor.display()
                    ))
                })?;
                if meta.file_type().is_symlink() || is_reparse {
                    return Err(AppError::invalid_input(
                        "Repository path traverses a symbolic link directory",
                    ));
                }
                if meta.is_dir() {
                    let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
                        AppError::io_error(format!(
                            "规范化父目录 '{}' 路径失败: {err}",
                            cursor.display()
                        ))
                    })?;
                    if !canon_dir.starts_with(canonical_worktree_root) {
                        return Err(AppError::invalid_input(
                            "Repository path escapes worktree root",
                        ));
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => break,
            Err(err) if err.kind() == ErrorKind::NotADirectory => break,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "检查父目录 '{}' 状态失败: {err}",
                    cursor.display()
                )));
            }
        }
    }
    Ok(())
}
