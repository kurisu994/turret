//! 解析结果与未跟踪内容到缓存负载的构建。

use super::{
    build_untracked_text_parsed_diff, compute_diff_source_fingerprint, format_binary_summary_text,
    slice_hunk_into_chunks, BuiltHunkChunks, CachedFileDiff, CachedFileDiffPayload,
    DiffFingerprintMeta, DiffFingerprintPayload, LiveDiffSourceAnchor, ParsedUnifiedDiff,
    UntrackedDirectOutcome, MAX_OVERSIZED_UNTRACKED_INDEX_BYTES,
};
use crate::ipc::DiffChunkSlice;
use crate::ipc::DiffKind;
use crate::ipc::DiffRequest;
use crate::ipc::DiffTruncatedReason;
use crate::ipc::RepoSnapshot;
use crate::thresholds::count_line_chars;
use crate::thresholds::evaluate_diff_limits;

/// 将已解析的 `ParsedUnifiedDiff` 构建为可缓存、可按片切片的 `CachedFileDiff`
#[allow(clippy::too_many_arguments)]
pub(super) fn build_cached_from_parsed(
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    canonical_repo_path: String,
    display_path: String,
    source_anchor: LiveDiffSourceAnchor,
    parsed: ParsedUnifiedDiff,
    known_binary_bytes: Option<usize>,
    fp_payload: DiffFingerprintPayload,
) -> CachedFileDiff {
    let fp_meta = DiffFingerprintMeta {
        kind: parsed.kind,
        old_mode: parsed.old_mode.as_deref(),
        new_mode: parsed.new_mode.as_deref(),
        old_path: parsed.old_path.as_deref(),
        new_path: parsed.new_path.as_deref(),
    };
    let source_fingerprint = compute_diff_source_fingerprint(
        snapshot,
        request,
        &canonical_repo_path,
        &fp_meta,
        &fp_payload,
    );

    if parsed.kind == DiffKind::Binary {
        let summary_text = format_binary_summary_text(
            &display_path,
            known_binary_bytes,
            parsed.binary_notice.as_deref(),
        );
        let approx_memory_bytes = summary_text.len().saturating_add(512);
        return CachedFileDiff {
            canonical_repo_path,
            display_path,
            source_anchor,
            source_fingerprint,
            kind: DiffKind::Binary,
            total_lines: 0,
            total_bytes: known_binary_bytes.unwrap_or(0),
            max_line_chars: 0,
            summary_only: true,
            truncated_reasons: Vec::new(),
            old_mode: parsed.old_mode,
            new_mode: parsed.new_mode,
            old_path: parsed.old_path,
            new_path: parsed.new_path,
            hunk_count: 0,
            approx_memory_bytes,
            payload: CachedFileDiffPayload::Binary { summary_text },
        };
    }

    let mut total_lines = 0usize;
    let mut total_bytes = 0usize;
    let mut max_line_chars = 0usize;
    for hunk in &parsed.hunks {
        for line in &hunk.lines {
            total_lines = total_lines.saturating_add(1);
            total_bytes = total_bytes.saturating_add(line.content.len());
            max_line_chars = max_line_chars.max(count_line_chars(&line.content));
        }
    }

    let limit_eval = evaluate_diff_limits(total_lines, total_bytes, max_line_chars);

    let mut hunks: Vec<BuiltHunkChunks> = Vec::with_capacity(parsed.hunks.len());
    let mut all_chunks: Vec<DiffChunkSlice> = Vec::new();
    let mut emitted_line_entries = 0usize;
    for hunk in &parsed.hunks {
        let built = slice_hunk_into_chunks(hunk.hunk_index, &hunk.hunk_id, &hunk.lines);
        for slice in &built.slices {
            emitted_line_entries = emitted_line_entries.saturating_add(slice.line_count);
            all_chunks.push(slice.clone());
        }
        hunks.push(built);
    }

    let hunk_count = u32::try_from(hunks.len()).unwrap_or(u32::MAX);
    let approx_memory_bytes = total_bytes
        .saturating_add(emitted_line_entries.saturating_mul(64))
        .saturating_add(all_chunks.len().saturating_mul(96))
        .saturating_add(512);

    CachedFileDiff {
        canonical_repo_path,
        display_path,
        source_anchor,
        source_fingerprint,
        kind: parsed.kind,
        total_lines,
        total_bytes,
        max_line_chars,
        summary_only: limit_eval.summary_only,
        truncated_reasons: limit_eval.reasons,
        old_mode: parsed.old_mode,
        new_mode: parsed.new_mode,
        old_path: parsed.old_path,
        new_path: parsed.new_path,
        hunk_count,
        approx_memory_bytes,
        payload: CachedFileDiffPayload::InMemoryText { hunks, all_chunks },
    }
}

/// 将未跟踪文件的直接只读结构化结果构造成 `CachedFileDiff`（P1-10 + P1-08）
pub(super) fn build_cached_from_untracked(
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    canonical_repo_path: String,
    display_path: String,
    target_git_path: &str,
    source_anchor: LiveDiffSourceAnchor,
    untracked: UntrackedDirectOutcome,
) -> CachedFileDiff {
    match untracked {
        UntrackedDirectOutcome::Missing => {
            let empty_parsed = ParsedUnifiedDiff {
                kind: DiffKind::Text,
                old_mode: None,
                new_mode: None,
                old_path: None,
                new_path: None,
                hunks: Vec::new(),
                binary_notice: None,
            };
            build_cached_from_parsed(
                snapshot,
                request,
                canonical_repo_path,
                display_path,
                source_anchor,
                empty_parsed,
                None,
                DiffFingerprintPayload::RawDiffBytes(Vec::new()),
            )
        }
        UntrackedDirectOutcome::Binary {
            mode,
            byte_len,
            content_hash,
        } => {
            let binary_parsed = ParsedUnifiedDiff {
                kind: DiffKind::Binary,
                old_mode: None,
                new_mode: Some(format!("{mode:06o}")),
                old_path: None,
                new_path: Some(target_git_path.to_string()),
                hunks: Vec::new(),
                binary_notice: Some(format!(
                    "Binary files /dev/null and b/{target_git_path} differ"
                )),
            };
            build_cached_from_parsed(
                snapshot,
                request,
                canonical_repo_path,
                display_path,
                source_anchor,
                binary_parsed,
                Some(byte_len),
                DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len: byte_len as u64,
                    sha256_hex: content_hash,
                },
            )
        }
        UntrackedDirectOutcome::Text {
            mode,
            bytes,
            content_hash,
        } => {
            let byte_len = bytes.len() as u64;
            let parsed = build_untracked_text_parsed_diff(target_git_path, mode, &bytes);
            build_cached_from_parsed(
                snapshot,
                request,
                canonical_repo_path,
                display_path,
                source_anchor,
                parsed,
                None,
                DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                },
            )
        }
        UntrackedDirectOutcome::OversizedText {
            mode,
            canonical_file,
            byte_len,
            content_hash,
            total_lines,
            total_bytes,
            max_line_chars,
            spans,
        } => {
            let new_mode = Some(format!("{mode:06o}"));
            let new_path = Some(target_git_path.to_string());
            let fp_meta = DiffFingerprintMeta {
                kind: DiffKind::Text,
                old_mode: None,
                new_mode: new_mode.as_deref(),
                old_path: None,
                new_path: new_path.as_deref(),
            };
            let source_fingerprint = compute_diff_source_fingerprint(
                snapshot,
                request,
                &canonical_repo_path,
                &fp_meta,
                &DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                },
            );
            let limit_eval = evaluate_diff_limits(total_lines, total_bytes, max_line_chars);
            let all_chunks: Vec<DiffChunkSlice> = spans.iter().map(|s| s.slice.clone()).collect();
            let hunk_count = u32::from(!spans.is_empty());
            let approx_memory_bytes = spans.len().saturating_mul(192).saturating_add(512);
            let truncated_reasons = if limit_eval.reasons.is_empty() {
                vec![DiffTruncatedReason::MaxBytes]
            } else {
                limit_eval.reasons
            };
            CachedFileDiff {
                canonical_repo_path,
                display_path,
                source_anchor,
                source_fingerprint,
                kind: DiffKind::Text,
                total_lines,
                total_bytes,
                max_line_chars,
                summary_only: true,
                truncated_reasons,
                old_mode: None,
                new_mode,
                old_path: None,
                new_path,
                hunk_count,
                approx_memory_bytes,
                payload: CachedFileDiffPayload::OversizedUntracked {
                    canonical_file,
                    spans,
                    all_chunks,
                },
            }
        }
        UntrackedDirectOutcome::GiantTextSummary {
            mode,
            byte_len,
            content_hash,
        } => {
            let new_mode = Some(format!("{mode:06o}"));
            let new_path = Some(target_git_path.to_string());
            let fp_meta = DiffFingerprintMeta {
                kind: DiffKind::Text,
                old_mode: None,
                new_mode: new_mode.as_deref(),
                old_path: None,
                new_path: new_path.as_deref(),
            };
            let source_fingerprint = compute_diff_source_fingerprint(
                snapshot,
                request,
                &canonical_repo_path,
                &fp_meta,
                &DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                },
            );
            let summary_text = format!(
                "Untracked text file '{display_path}' ({byte_len} bytes) exceeds on-demand chunk indexing limit ({MAX_OVERSIZED_UNTRACKED_INDEX_BYTES} bytes); full content is omitted"
            );
            let approx_memory_bytes = summary_text.len().saturating_add(512);
            CachedFileDiff {
                canonical_repo_path,
                display_path,
                source_anchor,
                source_fingerprint,
                kind: DiffKind::Text,
                total_lines: 0,
                total_bytes: usize::try_from(byte_len).unwrap_or(usize::MAX),
                max_line_chars: 0,
                summary_only: true,
                truncated_reasons: vec![DiffTruncatedReason::MaxBytes],
                old_mode: None,
                new_mode,
                old_path: None,
                new_path,
                hunk_count: 0,
                approx_memory_bytes,
                payload: CachedFileDiffPayload::GiantTextSummary { summary_text },
            }
        }
    }
}
