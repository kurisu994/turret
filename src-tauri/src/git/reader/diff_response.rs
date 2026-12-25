//! 缓存 Diff 到响应分片的转换。

use super::{read_oversized_untracked_chunk_span, CachedFileDiff, CachedFileDiffPayload};
use crate::ipc::AppError;
use crate::ipc::DiffKind;
use crate::ipc::DiffRequest;
use crate::ipc::DiffResponse;
use crate::ipc::ImageDiffMetadata;
use crate::ipc::RepoSnapshot;
use crate::repo_manager::RepoHandle;

/// 基于已构建的 `CachedFileDiff` 组装最终 `DiffResponse`（P1-06：摘要返回全文件目录，单片响应仅返回目标 Hunk 目录）
pub(super) async fn build_response_from_cached(
    cached: &CachedFileDiff,
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    handle: &RepoHandle,
) -> Result<DiffResponse, AppError> {
    match &cached.payload {
        CachedFileDiffPayload::Binary { summary_text } => {
            if request.hunk_index.is_some() {
                return Err(AppError::invalid_input(format!(
                    "Binary diff for '{}' has no hunks to slice",
                    request.repo_path
                )));
            }
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Binary,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: 0,
                total_bytes: cached.total_bytes,
                max_line_chars: 0,
                summary_only: true,
                truncated_reasons: Vec::new(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: Vec::new(),
                content_text: Some(summary_text.clone()),
                image_diff: None,
                commit_oid: None,
                parent_oid: None,
            })
        }
        CachedFileDiffPayload::Image {
            old_side,
            new_side,
            diagnostic_text,
        } => {
            if request.hunk_index.is_some() {
                return Err(AppError::invalid_input(format!(
                    "Image diff for '{}' has no text hunks to slice",
                    request.repo_path
                )));
            }
            let image_diff = ImageDiffMetadata {
                old_side: old_side.as_ref().map(|side| side.metadata.clone()),
                new_side: new_side.as_ref().map(|side| side.metadata.clone()),
            };
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Image,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: 0,
                total_bytes: cached.total_bytes,
                max_line_chars: 0,
                summary_only: cached.summary_only,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: 0,
                chunk_index: 0,
                total_chunks: 1,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: Vec::new(),
                content_text: diagnostic_text.clone(),
                image_diff: Some(image_diff),
                commit_oid: None,
                parent_oid: None,
            })
        }
        CachedFileDiffPayload::GiantTextSummary { summary_text } => {
            if let Some(hi) = request.hunk_index {
                return Err(AppError::invalid_input(format!(
                    "Requested hunk_index {hi} is out of bounds (hunk_count=0)"
                )));
            }
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Text,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: 0,
                total_bytes: cached.total_bytes,
                max_line_chars: 0,
                summary_only: true,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: Vec::new(),
                content_text: Some(summary_text.clone()),
                image_diff: None,
                commit_oid: None,
                parent_oid: None,
            })
        }
        CachedFileDiffPayload::InMemoryText { hunks, all_chunks } => {
            if let Some(hi) = request.hunk_index {
                let hi_usize = hi as usize;
                let Some(built_hunk) = hunks.get(hi_usize) else {
                    return Err(AppError::invalid_input(format!(
                        "Requested hunk_index {hi} is out of bounds (hunk_count={})",
                        cached.hunk_count
                    )));
                };
                let ci = request.chunk_index.unwrap_or(0);
                let ci_usize = ci as usize;
                let Some(target_slice) = built_hunk.slices.get(ci_usize) else {
                    return Err(AppError::invalid_input(format!(
                        "Requested chunk_index {ci} is out of bounds for hunk {hi} (total_chunks={})",
                        built_hunk.slices.len()
                    )));
                };
                let slice_lines = built_hunk.chunk_lines[ci_usize].clone();
                // P1-06：单片响应的 `chunks` 目录仅包含目标 Hunk `hi` 的目录项，严格对齐 `repoStore.applyDiffResponse`
                return Ok(DiffResponse {
                    repo_id: snapshot.repo_id.clone(),
                    repo_path: cached.canonical_repo_path.clone(),
                    display_path: cached.display_path.clone(),
                    basis: request.basis,
                    kind: cached.kind,
                    state_version: snapshot.state_version,
                    index_version: snapshot.index_version,
                    request_id: request.request_id.clone(),
                    ignore_whitespace: request.ignore_whitespace,
                    source_fingerprint: cached.source_fingerprint.clone(),
                    total_lines: cached.total_lines,
                    total_bytes: cached.total_bytes,
                    max_line_chars: cached.max_line_chars,
                    summary_only: false,
                    truncated_reasons: cached.truncated_reasons.clone(),
                    old_mode: cached.old_mode.clone(),
                    new_mode: cached.new_mode.clone(),
                    old_path: cached.old_path.clone(),
                    new_path: cached.new_path.clone(),
                    hunk_count: cached.hunk_count,
                    chunk_index: target_slice.chunk_index,
                    total_chunks: target_slice.total_chunks,
                    offset_lines: target_slice.offset_lines,
                    offset_bytes: target_slice.offset_bytes,
                    lines: slice_lines,
                    chunks: built_hunk.slices.clone(),
                    content_text: None,
                    image_diff: None,
                    commit_oid: None,
                    parent_oid: None,
                });
            }

            let all_chunks_count = u32::try_from(all_chunks.len()).unwrap_or(u32::MAX);
            if cached.summary_only {
                return Ok(DiffResponse {
                    repo_id: snapshot.repo_id.clone(),
                    repo_path: cached.canonical_repo_path.clone(),
                    display_path: cached.display_path.clone(),
                    basis: request.basis,
                    kind: cached.kind,
                    state_version: snapshot.state_version,
                    index_version: snapshot.index_version,
                    request_id: request.request_id.clone(),
                    ignore_whitespace: request.ignore_whitespace,
                    source_fingerprint: cached.source_fingerprint.clone(),
                    total_lines: cached.total_lines,
                    total_bytes: cached.total_bytes,
                    max_line_chars: cached.max_line_chars,
                    summary_only: true,
                    truncated_reasons: cached.truncated_reasons.clone(),
                    old_mode: cached.old_mode.clone(),
                    new_mode: cached.new_mode.clone(),
                    old_path: cached.old_path.clone(),
                    new_path: cached.new_path.clone(),
                    hunk_count: cached.hunk_count,
                    chunk_index: 0,
                    total_chunks: all_chunks_count,
                    offset_lines: 0,
                    offset_bytes: 0,
                    lines: Vec::new(),
                    chunks: all_chunks.clone(),
                    content_text: None,
                    image_diff: None,
                    commit_oid: None,
                    parent_oid: None,
                });
            }

            let mut all_lines = Vec::with_capacity(cached.total_lines);
            for built_hunk in hunks {
                for chunk in &built_hunk.chunk_lines {
                    all_lines.extend(chunk.iter().cloned());
                }
            }

            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: cached.kind,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: cached.total_lines,
                total_bytes: cached.total_bytes,
                max_line_chars: cached.max_line_chars,
                summary_only: false,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: cached.hunk_count,
                chunk_index: 0,
                total_chunks: all_chunks_count,
                offset_lines: 0,
                offset_bytes: 0,
                lines: all_lines,
                chunks: all_chunks.clone(),
                content_text: None,
                image_diff: None,
                commit_oid: None,
                parent_oid: None,
            })
        }
        CachedFileDiffPayload::OversizedUntracked {
            canonical_file,
            spans,
            all_chunks,
        } => {
            if let Some(hi) = request.hunk_index {
                if hi >= cached.hunk_count {
                    return Err(AppError::invalid_input(format!(
                        "Requested hunk_index {hi} is out of bounds (hunk_count={})",
                        cached.hunk_count
                    )));
                }
                let ci = request.chunk_index.unwrap_or(0);
                let ci_usize = ci as usize;
                let Some(span) = spans.get(ci_usize).cloned() else {
                    return Err(AppError::invalid_input(format!(
                        "Requested chunk_index {ci} is out of bounds for hunk {hi} (total_chunks={})",
                        spans.len()
                    )));
                };
                let file_owned = canonical_file.clone();
                let span_for_read = span.clone();
                let slice_lines = tokio::task::spawn_blocking(move || {
                    read_oversized_untracked_chunk_span(&file_owned, &span_for_read)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining oversized untracked chunk read: {err}"
                    ))
                })?
                .map_err(|err| {
                    let (latest_state, latest_index) = handle.current_versions();
                    err.with_latest_versions(Some(latest_state), Some(latest_index))
                })?;

                return Ok(DiffResponse {
                    repo_id: snapshot.repo_id.clone(),
                    repo_path: cached.canonical_repo_path.clone(),
                    display_path: cached.display_path.clone(),
                    basis: request.basis,
                    kind: DiffKind::Text,
                    state_version: snapshot.state_version,
                    index_version: snapshot.index_version,
                    request_id: request.request_id.clone(),
                    ignore_whitespace: request.ignore_whitespace,
                    source_fingerprint: cached.source_fingerprint.clone(),
                    total_lines: cached.total_lines,
                    total_bytes: cached.total_bytes,
                    max_line_chars: cached.max_line_chars,
                    summary_only: false,
                    truncated_reasons: cached.truncated_reasons.clone(),
                    old_mode: cached.old_mode.clone(),
                    new_mode: cached.new_mode.clone(),
                    old_path: cached.old_path.clone(),
                    new_path: cached.new_path.clone(),
                    hunk_count: cached.hunk_count,
                    chunk_index: span.slice.chunk_index,
                    total_chunks: span.slice.total_chunks,
                    offset_lines: span.slice.offset_lines,
                    offset_bytes: span.slice.offset_bytes,
                    lines: slice_lines,
                    chunks: all_chunks.clone(),
                    content_text: None,
                    image_diff: None,
                    commit_oid: None,
                    parent_oid: None,
                });
            }

            let all_chunks_count = u32::try_from(all_chunks.len()).unwrap_or(u32::MAX);
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Text,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: cached.total_lines,
                total_bytes: cached.total_bytes,
                max_line_chars: cached.max_line_chars,
                summary_only: true,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: cached.hunk_count,
                chunk_index: 0,
                total_chunks: all_chunks_count,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: all_chunks.clone(),
                content_text: None,
                image_diff: None,
                commit_oid: None,
                parent_oid: None,
            })
        }
    }
}

// ============================================================================
// 10E.4：六种图片纯 Rust 识别与尺寸解析、SVG 安全审计、双侧读取与有界预览句柄表
// ============================================================================
