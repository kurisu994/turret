//! Git 状态与 Index 条目解析。

use super::{
    encode_repo_path_bytes, format_repo_and_display_path, is_non_conflict_staged_change,
    is_valid_oid_bytes, FixedIndexEntry,
};
use crate::ipc::AppError;
use crate::ipc::FileChangeStatus;
use crate::ipc::FileStatusEntry;
use std::collections::HashMap;

/// `git status --porcelain=v1 -z -uall` 解析后的完整文件与汇总信息
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct ParsedStatusEntries {
    pub(super) files: Vec<FileStatusEntry>,
    pub(super) conflicted_paths: Vec<String>,
    pub(super) has_staged_changes: bool,
    pub(super) has_unstaged_changes: bool,
}

/// 解析 `git status --porcelain=v1 -z -uall` 原始字节输出（保留无碰撞编码路径，并按原始字节路径合并同路径 `D ` + `??` 等记录）
pub(super) fn parse_porcelain_v1_z_entries(stdout: &[u8]) -> Result<ParsedStatusEntries, AppError> {
    let mut parsed = ParsedStatusEntries::default();
    let mut raw_conflicted: Vec<Vec<u8>> = Vec::new();
    let mut entry_index_by_raw_path: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut records = stdout.split(|&byte| byte == 0);

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(AppError::git_error(
                "Malformed git status --porcelain=v1 -z record",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let x = record[0];
        let y = record[1];
        let raw_path = &record[3..];

        // 在 `-z` 模式下，`R`/`C` 记录格式为 `XY <new_path>\0<old_path>\0`
        let raw_old_path = if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            match records.next() {
                Some(orig) if !orig.is_empty() => Some(orig),
                _ => {
                    return Err(AppError::git_error(
                        "Truncated rename/copy original path in git status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
            }
        } else {
            None
        };

        // 忽略条目（`!!`）不纳入工作区变更列表
        if x == b'!' && y == b'!' {
            continue;
        }

        let (repo_path, display_path) = format_repo_and_display_path(raw_path);
        let old_path = raw_old_path.map(encode_repo_path_bytes);

        let is_unmerged =
            x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D');

        let (index_status, worktree_status, is_conflicted) = if is_unmerged {
            raw_conflicted.push(raw_path.to_vec());
            (
                FileChangeStatus::Conflicted,
                FileChangeStatus::Conflicted,
                true,
            )
        } else if x == b'?' && y == b'?' {
            (
                FileChangeStatus::Untracked,
                FileChangeStatus::Untracked,
                false,
            )
        } else {
            (map_porcelain_code(x)?, map_porcelain_code(y)?, false)
        };

        // 同原始路径出现多条记录（典型场景：`git rm --cached file` 保留工作区文件产生 `D ` 与 `??`）时合并为单条
        if let Some(&existing_idx) = entry_index_by_raw_path.get(raw_path) {
            let existing = &mut parsed.files[existing_idx];
            if existing.is_conflicted || is_conflicted {
                existing.index_status = FileChangeStatus::Conflicted;
                existing.worktree_status = FileChangeStatus::Conflicted;
                existing.is_conflicted = true;
            } else {
                // 保留暂存区侧的有效变更（如 `Deleted`）与工作区侧的 `Untracked`/其他工作区变更
                if is_non_conflict_staged_change(index_status)
                    && !is_non_conflict_staged_change(existing.index_status)
                {
                    existing.index_status = index_status;
                }
                if worktree_status != FileChangeStatus::Unmodified
                    && (existing.worktree_status == FileChangeStatus::Unmodified
                        || existing.worktree_status == FileChangeStatus::Untracked)
                {
                    existing.worktree_status = worktree_status;
                }
                if existing.old_path.is_none() && old_path.is_some() {
                    existing.old_path = old_path;
                }
            }
        } else {
            let next_idx = parsed.files.len();
            entry_index_by_raw_path.insert(raw_path.to_vec(), next_idx);
            parsed.files.push(FileStatusEntry {
                repo_path,
                display_path,
                index_status,
                worktree_status,
                old_path,
                is_conflicted,
            });
        }
    }

    // 基于合并去重后的最终条目列表准确统计暂存区/工作区变更标志
    for entry in &parsed.files {
        if entry.is_conflicted {
            continue;
        }
        if is_non_conflict_staged_change(entry.index_status) {
            parsed.has_staged_changes = true;
        }
        if entry.worktree_status != FileChangeStatus::Unmodified {
            parsed.has_unstaged_changes = true;
        }
    }

    raw_conflicted.sort();
    raw_conflicted.dedup();
    parsed.conflicted_paths = raw_conflicted
        .into_iter()
        .map(|bytes| encode_repo_path_bytes(&bytes))
        .collect();

    Ok(parsed)
}

pub(super) fn map_porcelain_code(code: u8) -> Result<FileChangeStatus, AppError> {
    match code {
        b' ' => Ok(FileChangeStatus::Unmodified),
        b'?' => Ok(FileChangeStatus::Untracked),
        b'A' => Ok(FileChangeStatus::Added),
        b'M' => Ok(FileChangeStatus::Modified),
        b'D' => Ok(FileChangeStatus::Deleted),
        b'R' => Ok(FileChangeStatus::Renamed),
        b'C' => Ok(FileChangeStatus::Copied),
        b'T' => Ok(FileChangeStatus::TypeChanged),
        b'U' => Ok(FileChangeStatus::Conflicted),
        other => Err(AppError::git_error(
            format!("Unrecognized git status porcelain status byte: 0x{other:02x}"),
            None,
            None,
            None,
            None,
            None,
        )),
    }
}

/// 解析 `git ls-files -s -z` 输出为不可变 `FixedIndexEntry` 列表
pub(super) fn parse_ls_files_stage_z(stdout: &[u8]) -> Result<Vec<FixedIndexEntry>, AppError> {
    let mut entries = Vec::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-files -s -z record: missing tab separator",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_bytes = &record[..tab_pos];
        let raw_path = &record[tab_pos + 1..];
        if raw_path.is_empty() {
            return Err(AppError::git_error(
                "Malformed git ls-files -s -z record: empty path",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let meta_str = std::str::from_utf8(meta_bytes).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 metadata in git ls-files -s -z output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let mut parts = meta_str.split_ascii_whitespace();
        let (Some(mode_str), Some(oid_str), Some(stage_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AppError::git_error(
                format!("Malformed git ls-files -s -z metadata: '{meta_str}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        };

        let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
            AppError::git_error(
                format!("Invalid octal mode in git ls-files output: '{mode_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        if !is_valid_oid_bytes(oid_str.as_bytes()) {
            return Err(AppError::git_error(
                format!("Invalid object OID in git ls-files output: '{oid_str}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        }
        let stage = stage_str.parse::<u8>().map_err(|_| {
            AppError::git_error(
                format!("Invalid stage number in git ls-files output: '{stage_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        if stage > 3 {
            return Err(AppError::git_error(
                format!("Out-of-range stage number in git ls-files output: {stage}"),
                None,
                None,
                None,
                None,
                None,
            ));
        }

        entries.push(FixedIndexEntry {
            repo_path: encode_repo_path_bytes(raw_path),
            stage,
            mode,
            blob_oid: oid_str.to_ascii_lowercase(),
        });
    }
    Ok(entries)
}
