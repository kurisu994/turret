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

/// Git Index `ce_flags` 关键位掩码（与 Git `read-cache-ll.h` 定义一致，P0-02 / P1-R3-02）
pub(crate) const CE_VALID_FLAG: u32 = 0x8000;
pub(crate) const CE_INTENT_TO_ADD_FLAG: u32 = 0x2000_0000;
pub(crate) const CE_SKIP_WORKTREE_FLAG: u32 = 0x4000_0000;
/// 影响 Index 条目语义的标志位集合（过滤掉 stat 缓存与 fsmonitor 位）
pub(crate) const CE_SEMANTIC_FLAGS_MASK: u32 =
    CE_VALID_FLAG | CE_INTENT_TO_ADD_FLAG | CE_SKIP_WORKTREE_FLAG;

/// `git ls-files --stage --debug -z` 解析后的单条权威 Index 条目（含原始路径字节与完整 `flags` 位掩码）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexDebugEntry {
    pub(crate) raw_path: Vec<u8>,
    pub(crate) repo_path: String,
    pub(crate) stage: u8,
    pub(crate) mode: u32,
    pub(crate) blob_oid: String,
    pub(crate) flags: u32,
}

impl IndexDebugEntry {
    pub(crate) fn is_intent_to_add(&self) -> bool {
        (self.flags & CE_INTENT_TO_ADD_FLAG) != 0
    }

    pub(crate) fn has_assume_unchanged_or_skip_worktree(&self) -> bool {
        (self.flags & (CE_VALID_FLAG | CE_SKIP_WORKTREE_FLAG)) != 0
    }
}

/// 解析单条 `<mode> <oid> <stage>\t<raw_path>` 头记录
fn parse_ls_files_stage_header(header: &[u8]) -> Result<(u32, String, u8, Vec<u8>), AppError> {
    let Some(tab_pos) = header.iter().position(|&b| b == b'\t') else {
        return Err(AppError::git_error(
            "解析 git ls-files --stage --debug -z 失败：缺少制表符分隔符",
            None,
            None,
            None,
            None,
            None,
        ));
    };
    let meta_bytes = &header[..tab_pos];
    let raw_path = &header[tab_pos + 1..];
    if raw_path.is_empty() {
        return Err(AppError::git_error(
            "解析 git ls-files --stage --debug -z 失败：条目路径为空",
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let meta_str = std::str::from_utf8(meta_bytes).map_err(|_| {
        AppError::git_error(
            "解析 git ls-files --stage --debug -z 失败：元信息非 UTF-8",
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
            format!("解析 git ls-files --stage --debug -z 失败：非法元信息 '{meta_str}'"),
            None,
            None,
            None,
            None,
            None,
        ));
    };
    let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
        AppError::git_error(
            format!("解析 git ls-files --stage --debug -z 失败：非法八进制模式 '{mode_str}'"),
            None,
            None,
            None,
            None,
            None,
        )
    })?;
    if !is_valid_oid_bytes(oid_str.as_bytes()) {
        return Err(AppError::git_error(
            format!("解析 git ls-files --stage --debug -z 失败：非法 OID '{oid_str}'"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let stage = stage_str.parse::<u8>().map_err(|_| {
        AppError::git_error(
            format!("解析 git ls-files --stage --debug -z 失败：非法 stage '{stage_str}'"),
            None,
            None,
            None,
            None,
            None,
        )
    })?;
    if stage > 3 {
        return Err(AppError::git_error(
            format!("解析 git ls-files --stage --debug -z 失败：stage 越界 {stage}"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    Ok((mode, oid_str.to_ascii_lowercase(), stage, raw_path.to_vec()))
}

/// 从 `git ls-files --stage --debug -z` 的紧随调试行块中提取 `flags: <hex>`，并返回剩余字节（下一条记录的头）；
/// 找不到或无法解析 `flags` 时按 fail-closed 报错（P0-02）。
fn consume_ls_files_debug_block(chunk: &[u8]) -> Result<(u32, &[u8]), AppError> {
    let mut offset = 0usize;
    let mut parsed_flags: Option<u32> = None;

    while offset < chunk.len() {
        let rest = &chunk[offset..];
        if !rest.starts_with(b"  ") {
            break;
        }
        let Some(nl_rel) = rest.iter().position(|&b| b == b'\n') else {
            return Err(AppError::git_error(
                "解析 git ls-files --stage --debug -z 失败：调试行被截断且缺少换行符",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let line = &rest[..nl_rel];
        offset += nl_rel + 1;

        if let Ok(line_str) = std::str::from_utf8(line) {
            if let Some(idx) = line_str.find("flags:") {
                let raw_hex = line_str[idx + "flags:".len()..]
                    .trim_start()
                    .split_ascii_whitespace()
                    .next()
                    .unwrap_or("");
                if raw_hex.is_empty() {
                    return Err(AppError::git_error(
                        "解析 git ls-files --stage --debug -z 失败：flags 值为空",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
                let val = u32::from_str_radix(raw_hex, 16).map_err(|_| {
                    AppError::git_error(
                        format!(
                            "解析 git ls-files --stage --debug -z 失败：无法解析十六进制 flags '{raw_hex}'"
                        ),
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                parsed_flags = Some(val);
            }
        }
    }

    let flags = parsed_flags.ok_or_else(|| {
        AppError::git_error(
            "解析 git ls-files --stage --debug -z 失败：条目缺少可信 flags 字段（fail-closed）",
            None,
            None,
            None,
            None,
            None,
        )
    })?;
    Ok((flags, &chunk[offset..]))
}

/// 无损解析 `git ls-files --stage --debug -z` 输出（支持文件名含换行/制表/非 UTF-8 字节，并严格提取 `flags` 掩码，P0-02 / P1-R3-02）
pub(crate) fn parse_ls_files_stage_debug_z(
    stdout: &[u8],
) -> Result<Vec<IndexDebugEntry>, AppError> {
    if stdout.is_empty() {
        return Ok(Vec::new());
    }
    let chunks: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    if chunks.len() < 2 {
        return Err(AppError::git_error(
            "解析 git ls-files --stage --debug -z 失败：输出缺少 NUL 路径终止符",
            None,
            None,
            None,
            None,
            None,
        ));
    }

    let mut entries = Vec::new();
    let mut header = chunks[0];
    let mut chunk_idx = 1usize;

    loop {
        if header.is_empty() {
            if chunk_idx >= chunks.len() {
                break;
            }
            return Err(AppError::git_error(
                "解析 git ls-files --stage --debug -z 失败：遇到意外的空记录头",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let (mode, blob_oid, stage, raw_path) = parse_ls_files_stage_header(header)?;
        let Some(&debug_and_next) = chunks.get(chunk_idx) else {
            return Err(AppError::git_error(
                "解析 git ls-files --stage --debug -z 失败：条目缺少紧随的调试元信息块",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        chunk_idx += 1;

        let (flags, next_header) = consume_ls_files_debug_block(debug_and_next)?;
        entries.push(IndexDebugEntry {
            repo_path: encode_repo_path_bytes(&raw_path),
            raw_path,
            stage,
            mode,
            blob_oid,
            flags,
        });

        header = next_header;
        if header.is_empty() && chunk_idx >= chunks.len() {
            break;
        }
    }

    Ok(entries)
}
