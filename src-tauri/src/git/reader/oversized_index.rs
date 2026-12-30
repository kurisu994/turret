//! 超大未跟踪文本文件流式索引与分片读取。

use super::{
    floor_utf8_char_boundary, OversizedChunkSpan, Sha256, UntrackedDirectOutcome, NO_NEWLINE_TEXT,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use crate::ipc::DiffChunkSlice;
use crate::thresholds::count_line_chars;
use crate::thresholds::evaluate_chunk_limits;
use crate::thresholds::DIFF_CHUNK_MAX_BYTES;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;

/// 超大未跟踪纯文本按需流式建索引与单分片寻址上限（64 MiB；超过该体积仍返回有界摘要而非报错）
pub(super) const MAX_OVERSIZED_UNTRACKED_INDEX_BYTES: u64 = 64 * 1024 * 1024;

/// 超大未跟踪文本流式分片索引构造器（单分片严格满足 `<= 500 行` 与 `<= 128 KiB`）
pub(super) struct OversizedChunkBuilder {
    spans: Vec<OversizedChunkSpan>,
    active_whole: Option<(u64, u64, u32, usize, usize)>,
    running_offset_lines: usize,
    running_offset_bytes: usize,
}

impl OversizedChunkBuilder {
    pub(super) fn new() -> Self {
        Self {
            spans: Vec::new(),
            active_whole: None,
            running_offset_lines: 0,
            running_offset_bytes: 0,
        }
    }

    fn flush_active_whole(&mut self) {
        if let Some((file_start, file_end, start_line_no, line_count, byte_size)) =
            self.active_whole.take()
        {
            self.spans.push(OversizedChunkSpan {
                slice: DiffChunkSlice {
                    hunk_id: "hunk-0".to_string(),
                    hunk_index: 0,
                    chunk_index: 0,
                    total_chunks: 0,
                    offset_lines: self.running_offset_lines,
                    offset_bytes: self.running_offset_bytes,
                    line_count,
                    byte_size,
                },
                file_start,
                file_end,
                start_line_no,
                is_continuation_fragment: false,
                append_no_newline: false,
            });
            self.running_offset_lines = self.running_offset_lines.saturating_add(line_count);
            self.running_offset_bytes = self.running_offset_bytes.saturating_add(byte_size);
        }
    }

    fn push_whole_line(
        &mut self,
        line_file_start: u64,
        line_file_end: u64,
        line_no: u32,
        lossy_bytes: usize,
    ) {
        let appended =
            if let Some((_, cur_end, _, cur_lines, cur_bytes)) = self.active_whole.as_mut() {
                let candidate_lines = *cur_lines + 1;
                let candidate_bytes = cur_bytes.saturating_add(lossy_bytes);
                if *cur_end == line_file_start
                    && !evaluate_chunk_limits(candidate_lines, candidate_bytes)
                {
                    *cur_end = line_file_end;
                    *cur_lines = candidate_lines;
                    *cur_bytes = candidate_bytes;
                    true
                } else {
                    false
                }
            } else {
                false
            };
        if appended {
            return;
        }
        self.flush_active_whole();
        self.active_whole = Some((line_file_start, line_file_end, line_no, 1, lossy_bytes));
    }

    fn push_continuation_fragment(
        &mut self,
        frag_file_start: u64,
        frag_file_end: u64,
        line_no: u32,
        lossy_bytes: usize,
    ) {
        self.flush_active_whole();
        self.spans.push(OversizedChunkSpan {
            slice: DiffChunkSlice {
                hunk_id: "hunk-0".to_string(),
                hunk_index: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: self.running_offset_lines,
                offset_bytes: self.running_offset_bytes,
                line_count: 1,
                byte_size: lossy_bytes,
            },
            file_start: frag_file_start,
            file_end: frag_file_end,
            start_line_no: line_no,
            is_continuation_fragment: true,
            append_no_newline: false,
        });
        self.running_offset_lines = self.running_offset_lines.saturating_add(1);
        self.running_offset_bytes = self.running_offset_bytes.saturating_add(lossy_bytes);
    }

    fn push_no_newline(&mut self) {
        let nn_bytes = NO_NEWLINE_TEXT.len();
        if let Some((file_start, file_end, start_line_no, line_count, byte_size)) =
            self.active_whole.take()
        {
            if !evaluate_chunk_limits(line_count + 1, byte_size.saturating_add(nn_bytes)) {
                self.spans.push(OversizedChunkSpan {
                    slice: DiffChunkSlice {
                        hunk_id: "hunk-0".to_string(),
                        hunk_index: 0,
                        chunk_index: 0,
                        total_chunks: 0,
                        offset_lines: self.running_offset_lines,
                        offset_bytes: self.running_offset_bytes,
                        line_count: line_count + 1,
                        byte_size: byte_size.saturating_add(nn_bytes),
                    },
                    file_start,
                    file_end,
                    start_line_no,
                    is_continuation_fragment: false,
                    append_no_newline: true,
                });
                self.running_offset_lines =
                    self.running_offset_lines.saturating_add(line_count + 1);
                self.running_offset_bytes = self
                    .running_offset_bytes
                    .saturating_add(byte_size.saturating_add(nn_bytes));
                return;
            }
            self.active_whole = Some((file_start, file_end, start_line_no, line_count, byte_size));
            self.flush_active_whole();
        }
        self.spans.push(OversizedChunkSpan {
            slice: DiffChunkSlice {
                hunk_id: "hunk-0".to_string(),
                hunk_index: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: self.running_offset_lines,
                offset_bytes: self.running_offset_bytes,
                line_count: 1,
                byte_size: nn_bytes,
            },
            file_start: 0,
            file_end: 0,
            start_line_no: 0,
            is_continuation_fragment: true,
            append_no_newline: true,
        });
        self.running_offset_lines = self.running_offset_lines.saturating_add(1);
        self.running_offset_bytes = self.running_offset_bytes.saturating_add(nn_bytes);
    }

    pub(super) fn finalize(mut self) -> Vec<OversizedChunkSpan> {
        self.flush_active_whole();
        let total_chunks = u32::try_from(self.spans.len()).unwrap_or(u32::MAX);
        for (idx, span) in self.spans.iter_mut().enumerate() {
            span.slice.chunk_index = u32::try_from(idx).unwrap_or(u32::MAX);
            span.slice.total_chunks = total_chunks;
        }
        self.spans
    }
}

/// 在原始字节前缀中查找最大合法切片，使其经 `String::from_utf8_lossy` 后的字节长度严格 `<= max_lossy_bytes` 且绝不切裂 UTF-8 字符
pub(super) fn safe_raw_prefix_within_lossy_limit(
    raw: &[u8],
    max_lossy_bytes: usize,
) -> (usize, usize) {
    let mut raw_pos = 0usize;
    let mut lossy_len = 0usize;
    while raw_pos < raw.len() {
        match std::str::from_utf8(&raw[raw_pos..]) {
            Ok(valid) => {
                let rem_budget = max_lossy_bytes.saturating_sub(lossy_len);
                let take = floor_utf8_char_boundary(valid, rem_budget);
                raw_pos += take;
                lossy_len += take;
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    let valid = std::str::from_utf8(&raw[raw_pos..raw_pos + valid_len])
                        .expect("valid_up_to prefix must be valid UTF-8");
                    let rem_budget = max_lossy_bytes.saturating_sub(lossy_len);
                    if valid.len() > rem_budget {
                        let take = floor_utf8_char_boundary(valid, rem_budget);
                        raw_pos += take;
                        lossy_len += take;
                        break;
                    }
                    raw_pos += valid_len;
                    lossy_len += valid_len;
                }
                match err.error_len() {
                    Some(invalid_len) => {
                        if lossy_len + 3 > max_lossy_bytes {
                            break;
                        }
                        raw_pos += invalid_len;
                        lossy_len += 3;
                    }
                    None => break,
                }
            }
        }
    }
    (raw_pos, lossy_len)
}

pub(super) struct OversizedLineCounters {
    current_line_chars: usize,
    total_lines: usize,
    total_bytes: usize,
    max_line_chars: usize,
}

pub(super) fn flush_oversized_completed_line(
    line_buf: &mut Vec<u8>,
    line_buf_file_start: u64,
    line_record_file_end: u64,
    line_no: u32,
    already_split: bool,
    counters: &mut OversizedLineCounters,
    builder: &mut OversizedChunkBuilder,
) {
    if line_buf.last() == Some(&b'\r') {
        line_buf.pop();
    }

    if !already_split {
        let lossy = String::from_utf8_lossy(line_buf);
        if lossy.len() <= DIFF_CHUNK_MAX_BYTES {
            let line_chars = count_line_chars(&lossy);
            counters.total_lines = counters.total_lines.saturating_add(1);
            counters.total_bytes = counters.total_bytes.saturating_add(lossy.len());
            counters.max_line_chars = counters.max_line_chars.max(line_chars);
            builder.push_whole_line(
                line_buf_file_start,
                line_record_file_end,
                line_no,
                lossy.len(),
            );
            return;
        }
    }

    let mut offset = 0usize;
    while offset < line_buf.len() {
        let rem = &line_buf[offset..];
        let (mut take_raw, mut lossy_len) =
            safe_raw_prefix_within_lossy_limit(rem, DIFF_CHUNK_MAX_BYTES);
        if take_raw == 0 {
            take_raw = rem.len();
            lossy_len = String::from_utf8_lossy(rem).len();
        }
        let frag = &rem[..take_raw];
        let frag_chars = count_line_chars(&String::from_utf8_lossy(frag));
        counters.current_line_chars = counters.current_line_chars.saturating_add(frag_chars);
        counters.total_bytes = counters.total_bytes.saturating_add(lossy_len);
        let frag_start = line_buf_file_start + offset as u64;
        let frag_end = frag_start + take_raw as u64;
        builder.push_continuation_fragment(frag_start, frag_end, line_no, lossy_len);
        offset += take_raw;
    }

    counters.total_lines = counters.total_lines.saturating_add(1);
    counters.max_line_chars = counters.max_line_chars.max(counters.current_line_chars);
}

/// 流式恒定内存扫描超大未跟踪文件（16 MiB ~ 64 MiB）：产出精确 `OversizedChunkSpan` 索引或二进制摘要（块间检查取消，P1-R3-06）
pub(super) fn index_oversized_untracked_file(
    canonical_file: &Path,
    mode: u32,
    expected_max_bytes: u64,
    cancel: Option<&CancellationToken>,
) -> Result<UntrackedDirectOutcome, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!(
                "流式索引超大未跟踪文件 '{}' 已取消",
                canonical_file.display()
            ),
            None,
            None,
        ));
    }
    let mut file = fs::File::open(canonical_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to open oversized untracked file {}: {err}",
            canonical_file.display()
        ))
    })?;
    let mut read_buf = vec![0u8; 64 * 1024];
    let mut hasher = Sha256::new();
    let mut file_offset: u64 = 0;
    let mut line_buf: Vec<u8> = Vec::with_capacity(4 * 1024);
    let mut line_buf_file_start: u64 = 0;
    let mut current_line_split = false;
    let mut current_line_no: u32 = 1;
    let mut last_byte_was_newline = false;
    let mut found_nul = false;
    let mut counters = OversizedLineCounters {
        current_line_chars: 0,
        total_lines: 0,
        total_bytes: 0,
        max_line_chars: 0,
    };
    let mut builder = OversizedChunkBuilder::new();
    let hard_cap = expected_max_bytes.max(MAX_OVERSIZED_UNTRACKED_INDEX_BYTES);

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!(
                    "流式索引超大未跟踪文件 '{}' 在读取中途已取消",
                    canonical_file.display()
                ),
                None,
                None,
            ));
        }
        let n = match file.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to stream oversized untracked file {}: {err}",
                    canonical_file.display()
                )));
            }
        };

        let chunk = &read_buf[..n];
        hasher.update(chunk);

        if file_offset.saturating_add(n as u64) > hard_cap {
            let grown_len = file_offset.saturating_add(n as u64);
            let content_hash = hasher.finalize_hex();
            if found_nul || chunk.contains(&0) {
                return Ok(UntrackedDirectOutcome::Binary {
                    mode,
                    byte_len: usize::try_from(grown_len).unwrap_or(usize::MAX),
                    content_hash,
                });
            }
            return Ok(UntrackedDirectOutcome::GiantTextSummary {
                mode,
                byte_len: grown_len,
                content_hash,
            });
        }

        if found_nul {
            file_offset = file_offset.saturating_add(n as u64);
            continue;
        }

        if chunk.contains(&0) {
            found_nul = true;
            line_buf.clear();
            line_buf.shrink_to_fit();
            builder = OversizedChunkBuilder::new();
            file_offset = file_offset.saturating_add(n as u64);
            continue;
        }

        let mut pos = 0usize;
        while pos < n {
            let rest = &chunk[pos..n];
            if let Some(rel_nl) = rest.iter().position(|&b| b == b'\n') {
                let seg = &rest[..rel_nl];
                let seg_file_start = file_offset + pos as u64;
                let nl_file_end = seg_file_start + rel_nl as u64 + 1;

                if line_buf.is_empty() && !current_line_split {
                    line_buf_file_start = seg_file_start;
                }
                line_buf.extend_from_slice(seg);
                flush_oversized_completed_line(
                    &mut line_buf,
                    line_buf_file_start,
                    nl_file_end,
                    current_line_no,
                    current_line_split,
                    &mut counters,
                    &mut builder,
                );
                line_buf.clear();
                line_buf_file_start = nl_file_end;
                current_line_split = false;
                counters.current_line_chars = 0;
                current_line_no = current_line_no.saturating_add(1);
                last_byte_was_newline = true;
                pos += rel_nl + 1;
            } else {
                let seg_file_start = file_offset + pos as u64;
                if line_buf.is_empty() && !current_line_split {
                    line_buf_file_start = seg_file_start;
                }
                line_buf.extend_from_slice(rest);
                last_byte_was_newline = false;
                // 留出 4 字节尾缓冲以防切裂行尾 `\r` 或多字节 UTF-8 字符
                while line_buf.len() >= DIFF_CHUNK_MAX_BYTES + 4 {
                    let safe_window = line_buf.len() - 4;
                    let (take_raw, lossy_len) = safe_raw_prefix_within_lossy_limit(
                        &line_buf[..safe_window],
                        DIFF_CHUNK_MAX_BYTES,
                    );
                    if take_raw == 0 {
                        break;
                    }
                    let frag_chars =
                        count_line_chars(&String::from_utf8_lossy(&line_buf[..take_raw]));
                    counters.current_line_chars =
                        counters.current_line_chars.saturating_add(frag_chars);
                    counters.total_bytes = counters.total_bytes.saturating_add(lossy_len);
                    let frag_end = line_buf_file_start + take_raw as u64;
                    builder.push_continuation_fragment(
                        line_buf_file_start,
                        frag_end,
                        current_line_no,
                        lossy_len,
                    );
                    line_buf.drain(..take_raw);
                    line_buf_file_start = frag_end;
                    current_line_split = true;
                }
                break;
            }
        }
        file_offset = file_offset.saturating_add(n as u64);
    }

    let content_hash = hasher.finalize_hex();
    if found_nul {
        return Ok(UntrackedDirectOutcome::Binary {
            mode,
            byte_len: usize::try_from(file_offset).unwrap_or(usize::MAX),
            content_hash,
        });
    }

    if !line_buf.is_empty() || current_line_split {
        flush_oversized_completed_line(
            &mut line_buf,
            line_buf_file_start,
            file_offset,
            current_line_no,
            current_line_split,
            &mut counters,
            &mut builder,
        );
    }

    if file_offset > 0 && !last_byte_was_newline {
        counters.total_lines = counters.total_lines.saturating_add(1);
        counters.total_bytes = counters.total_bytes.saturating_add(NO_NEWLINE_TEXT.len());
        counters.max_line_chars = counters
            .max_line_chars
            .max(count_line_chars(NO_NEWLINE_TEXT));
        builder.push_no_newline();
    }

    let spans = builder.finalize();
    Ok(UntrackedDirectOutcome::OversizedText {
        mode,
        canonical_file: canonical_file.to_path_buf(),
        byte_len: file_offset,
        content_hash,
        total_lines: counters.total_lines,
        total_bytes: counters.total_bytes,
        max_line_chars: counters.max_line_chars,
        spans,
    })
}
