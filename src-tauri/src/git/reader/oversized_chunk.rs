//! 超大未跟踪文件分片与二进制体积探测。

use super::{
    read_git_object_size, read_git_object_size_os, read_up_to, split_raw_lines, FixedIndexSnapshot,
    GitRepoBinding, OversizedChunkSpan, ParsedDiffHunk, ParsedUnifiedDiff, RawDiffBasis,
    ValidatedRepoPath, NO_NEWLINE_TEXT,
};
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::DiffKind;
use crate::ipc::DiffLine;
use crate::ipc::DiffLineKind;
use crate::ipc::HeadKind;
use crate::ipc::RepoSnapshot;
use crate::platform;
use std::fs;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;

/// 按磁盘字节区间按需读取超大未跟踪文本文件的单个分片（单次仅读取 `<= 128 KiB` 级别字节）
pub(super) fn read_oversized_untracked_chunk_span(
    canonical_file: &Path,
    span: &OversizedChunkSpan,
) -> Result<Vec<DiffLine>, AppError> {
    let raw_len = span.file_end.saturating_sub(span.file_start);
    let raw_len_usize = usize::try_from(raw_len)
        .map_err(|_| AppError::internal_error("Oversized chunk byte span overflows usize"))?;
    let mut buf = vec![0u8; raw_len_usize];
    if raw_len_usize > 0 {
        let mut file = fs::File::open(canonical_file).map_err(|err| {
            AppError::io_error(format!(
                "Failed to open untracked file chunk {}: {err}",
                canonical_file.display()
            ))
        })?;
        file.seek(SeekFrom::Start(span.file_start)).map_err(|err| {
            AppError::io_error(format!(
                "Failed to seek untracked file chunk {}: {err}",
                canonical_file.display()
            ))
        })?;
        let read_n = read_up_to(&mut file, &mut buf).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read untracked file chunk {}: {err}",
                canonical_file.display()
            ))
        })?;
        if read_n != raw_len_usize {
            return Err(AppError::stale_state(
                format!(
                    "Untracked file truncated while reading diff chunk {} (expected {} bytes, read {} bytes)",
                    span.slice.chunk_index, raw_len_usize, read_n
                ),
                None,
                None,
                None,
            ));
        }
    }

    let hunk_id = span.slice.hunk_id.clone();
    let mut lines = Vec::with_capacity(span.slice.line_count);
    if span.is_continuation_fragment {
        if !buf.is_empty() {
            lines.push(DiffLine {
                kind: DiffLineKind::Addition,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: Some(span.start_line_no),
                content: String::from_utf8_lossy(&buf).into_owned(),
            });
        }
    } else {
        for (idx, line_bytes) in split_raw_lines(&buf).into_iter().enumerate() {
            lines.push(DiffLine {
                kind: DiffLineKind::Addition,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: Some(
                    span.start_line_no
                        .saturating_add(u32::try_from(idx).unwrap_or(u32::MAX)),
                ),
                content: String::from_utf8_lossy(line_bytes).into_owned(),
            });
        }
    }
    if span.append_no_newline {
        lines.push(DiffLine {
            kind: DiffLineKind::NoNewline,
            hunk_id,
            old_line_number: None,
            new_line_number: None,
            content: NO_NEWLINE_TEXT.to_string(),
        });
    }
    Ok(lines)
}

/// 直接按行构造未跟踪纯文本文件的结构化 `ParsedUnifiedDiff`（P1-10：绝不拼接未转义假补丁头二次解析）
pub(super) fn build_untracked_text_parsed_diff(
    target_git_path: &str,
    mode: u32,
    bytes: &[u8],
) -> ParsedUnifiedDiff {
    let mut hunks = Vec::new();
    if !bytes.is_empty() {
        let raw_lines = split_raw_lines(bytes);
        let has_trailing_newline = bytes.ends_with(b"\n");
        let mut lines = Vec::with_capacity(raw_lines.len() + usize::from(!has_trailing_newline));
        let hunk_id = "hunk-0".to_string();
        for (idx, line_bytes) in raw_lines.into_iter().enumerate() {
            lines.push(DiffLine {
                kind: DiffLineKind::Addition,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: Some(u32::try_from(idx + 1).unwrap_or(u32::MAX)),
                content: String::from_utf8_lossy(line_bytes).into_owned(),
            });
        }
        if !has_trailing_newline {
            lines.push(DiffLine {
                kind: DiffLineKind::NoNewline,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: None,
                content: NO_NEWLINE_TEXT.to_string(),
            });
        }
        hunks.push(ParsedDiffHunk {
            hunk_id,
            hunk_index: 0,
            lines,
        });
    }

    ParsedUnifiedDiff {
        kind: DiffKind::Text,
        old_mode: None,
        new_mode: Some(format!("{mode:06o}")),
        old_path: None,
        new_path: Some(target_git_path.to_string()),
        hunks,
        binary_notice: None,
    }
}

/// 纯只读探测已跟踪二进制文件的字节大小用于摘要提示（P2-01：暂存删除二进制文件通过 `git cat-file -s HEAD:<path>` 读取旧 blob 实际字节数）
pub(super) async fn probe_binary_byte_size_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    validated: &ValidatedRepoPath,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
) -> Option<usize> {
    if basis == RawDiffBasis::Unstaged {
        let wt_owned = binding.worktree_root.clone();
        let rel_owned = validated.rel_path.clone();
        let wt_size = tokio::task::spawn_blocking(move || {
            let candidate = wt_owned.join(rel_owned);
            let meta = fs::symlink_metadata(&candidate).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            Some(usize::try_from(meta.len()).unwrap_or(usize::MAX))
        })
        .await
        .ok()
        .flatten();
        if wt_size.is_some() {
            return wt_size;
        }
    }

    if let Some(entry) = fixed
        .entries
        .iter()
        .find(|item| item.stage == 0 && item.repo_path == canonical_repo_path)
    {
        if entry.mode != 0o160000 && entry.mode != 0o120000 {
            if let Ok(Some(size)) =
                read_git_object_size(runner, binding, &entry.blob_oid, None).await
            {
                return Some(usize::try_from(size).unwrap_or(usize::MAX));
            }
        }
    }

    if basis == RawDiffBasis::Staged && snapshot.head_kind != HeadKind::Unborn {
        let mut head_spec_bytes = Vec::with_capacity(5 + validated.raw_bytes.len());
        head_spec_bytes.extend_from_slice(b"HEAD:");
        head_spec_bytes.extend_from_slice(&validated.raw_bytes);
        if let Ok(head_spec_path) = platform::path_buf_from_raw_bytes(&head_spec_bytes) {
            let head_spec_os = head_spec_path.into_os_string();
            if let Ok(Some(size)) =
                read_git_object_size_os(runner, binding, &head_spec_os, None).await
            {
                return Some(usize::try_from(size).unwrap_or(usize::MAX));
            }
        }
    }

    None
}
