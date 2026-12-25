//! 仓库关键状态文件指纹采样与一致性复核。

use super::{
    is_safe_ref_name, parse_symbolic_ref_target_bytes, read_loose_ref_bytes_at, trim_ascii_bytes,
    RepoGitPaths, MAX_SYMBOLIC_REF_DEPTH,
};
use crate::ipc::AppError;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

/// 关键仓库状态文件元信息指纹（存在性、类型、字节长度与修改时间）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileStatFingerprint {
    exists: bool,
    is_file: bool,
    is_dir: bool,
    is_symlink: bool,
    len: Option<u64>,
    modified: Option<SystemTime>,
}

/// 探测前后用于一致性复核的仓库关键状态指纹
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RepoStateFingerprint {
    dot_git_stat: FileStatFingerprint,
    dot_git_bytes: Option<Vec<u8>>,
    commondir_stat: FileStatFingerprint,
    commondir_bytes: Option<Vec<u8>>,
    head_bytes: Option<Vec<u8>>,
    loose_ref_bytes: Vec<Option<Vec<u8>>>,
    index_stat: FileStatFingerprint,
    packed_refs_common_stat: FileStatFingerprint,
    packed_refs_local_stat: FileStatFingerprint,
    reftable_local_tables_stat: FileStatFingerprint,
    reftable_common_tables_stat: FileStatFingerprint,
    merge_head_stat: FileStatFingerprint,
    cherry_pick_head_stat: FileStatFingerprint,
    revert_head_stat: FileStatFingerprint,
    sequencer_todo_stat: FileStatFingerprint,
    sequencer_head_stat: FileStatFingerprint,
    rebase_merge_dir_stat: FileStatFingerprint,
    rebase_merge_msgnum_stat: FileStatFingerprint,
    rebase_merge_end_stat: FileStatFingerprint,
    rebase_apply_dir_stat: FileStatFingerprint,
    rebase_apply_applying_stat: FileStatFingerprint,
    rebase_apply_rebasing_stat: FileStatFingerprint,
    rebase_apply_next_stat: FileStatFingerprint,
    rebase_apply_last_stat: FileStatFingerprint,
}

pub(super) fn sample_file_stat(path: &Path) -> Result<FileStatFingerprint, AppError> {
    match fs::metadata(path) {
        Ok(meta) => Ok(FileStatFingerprint {
            exists: true,
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            is_symlink: false,
            len: Some(meta.len()),
            modified: meta.modified().ok(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(FileStatFingerprint {
            exists: false,
            is_file: false,
            is_dir: false,
            is_symlink: false,
            len: None,
            modified: None,
        }),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to stat repository metadata {}: {err}",
            path.display()
        ))),
    }
}

pub(super) fn sample_symlink_stat(path: &Path) -> Result<FileStatFingerprint, AppError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(FileStatFingerprint {
            exists: true,
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            len: Some(meta.len()),
            modified: meta.modified().ok(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(FileStatFingerprint {
            exists: false,
            is_file: false,
            is_dir: false,
            is_symlink: false,
            len: None,
            modified: None,
        }),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to symlink_stat repository metadata {}: {err}",
            path.display()
        ))),
    }
}

pub(super) fn read_optional_raw_bytes(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to read repository file {}: {err}",
            path.display()
        ))),
    }
}

pub(super) fn sample_repo_state_fingerprint(
    paths: &RepoGitPaths,
) -> Result<RepoStateFingerprint, AppError> {
    let dot_git_path = paths.worktree_root.join(".git");
    let dot_git_stat = sample_symlink_stat(&dot_git_path)?;
    let dot_git_bytes = if dot_git_stat.is_file {
        read_optional_raw_bytes(&dot_git_path)?
    } else {
        None
    };

    let commondir_path = paths.git_dir.join("commondir");
    let commondir_stat = sample_file_stat(&commondir_path)?;
    let commondir_bytes = if commondir_stat.is_file {
        read_optional_raw_bytes(&commondir_path)?
    } else {
        None
    };

    let head_bytes = read_optional_raw_bytes(&paths.git_dir.join("HEAD"))?;
    let mut loose_ref_bytes = Vec::new();
    if let Some(ref raw_head) = head_bytes {
        let mut current = parse_symbolic_ref_target_bytes(trim_ascii_bytes(raw_head))
            .and_then(|target| std::str::from_utf8(target).ok())
            .map(ToString::to_string);
        for _ in 0..MAX_SYMBOLIC_REF_DEPTH {
            let Some(ref target) = current else {
                break;
            };
            if !is_safe_ref_name(target) {
                break;
            }
            let local = read_loose_ref_bytes_at(&paths.git_dir, target)?;
            let common = if paths.common_dir != paths.git_dir {
                read_loose_ref_bytes_at(&paths.common_dir, target)?
            } else {
                None
            };
            let active = local.as_ref().or(common.as_ref()).cloned();
            loose_ref_bytes.push(local);
            loose_ref_bytes.push(common);
            current = active
                .as_deref()
                .and_then(|bytes| parse_symbolic_ref_target_bytes(trim_ascii_bytes(bytes)))
                .and_then(|next| std::str::from_utf8(next).ok())
                .map(ToString::to_string);
        }
    }

    let rebase_merge_dir = paths.git_dir.join("rebase-merge");
    let rebase_apply_dir = paths.git_dir.join("rebase-apply");
    let sequencer_dir = paths.git_dir.join("sequencer");

    Ok(RepoStateFingerprint {
        dot_git_stat,
        dot_git_bytes,
        commondir_stat,
        commondir_bytes,
        head_bytes,
        loose_ref_bytes,
        index_stat: sample_file_stat(&paths.git_dir.join("index"))?,
        packed_refs_common_stat: sample_file_stat(&paths.common_dir.join("packed-refs"))?,
        packed_refs_local_stat: sample_file_stat(&paths.git_dir.join("packed-refs"))?,
        reftable_local_tables_stat: sample_file_stat(
            &paths.git_dir.join("reftable").join("tables.list"),
        )?,
        reftable_common_tables_stat: sample_file_stat(
            &paths.common_dir.join("reftable").join("tables.list"),
        )?,
        merge_head_stat: sample_file_stat(&paths.git_dir.join("MERGE_HEAD"))?,
        cherry_pick_head_stat: sample_file_stat(&paths.git_dir.join("CHERRY_PICK_HEAD"))?,
        revert_head_stat: sample_file_stat(&paths.git_dir.join("REVERT_HEAD"))?,
        sequencer_todo_stat: sample_file_stat(&sequencer_dir.join("todo"))?,
        sequencer_head_stat: sample_file_stat(&sequencer_dir.join("head"))?,
        rebase_merge_dir_stat: sample_file_stat(&rebase_merge_dir)?,
        rebase_merge_msgnum_stat: sample_file_stat(&rebase_merge_dir.join("msgnum"))?,
        rebase_merge_end_stat: sample_file_stat(&rebase_merge_dir.join("end"))?,
        rebase_apply_dir_stat: sample_file_stat(&rebase_apply_dir)?,
        rebase_apply_applying_stat: sample_file_stat(&rebase_apply_dir.join("applying"))?,
        rebase_apply_rebasing_stat: sample_file_stat(&rebase_apply_dir.join("rebasing"))?,
        rebase_apply_next_stat: sample_file_stat(&rebase_apply_dir.join("next"))?,
        rebase_apply_last_stat: sample_file_stat(&rebase_apply_dir.join("last"))?,
    })
}

pub(super) fn canonicalize_repo_identity(
    paths: &RepoGitPaths,
) -> Result<(PathBuf, PathBuf, PathBuf), AppError> {
    let worktree = fs::canonicalize(&paths.worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree root {}: {err}",
            paths.worktree_root.display()
        ))
    })?;
    let git_dir = fs::canonicalize(&paths.git_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize git_dir {}: {err}",
            paths.git_dir.display()
        ))
    })?;
    let common_dir = fs::canonicalize(&paths.common_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize common_dir {}: {err}",
            paths.common_dir.display()
        ))
    })?;
    Ok((worktree, git_dir, common_dir))
}
