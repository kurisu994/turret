//! Diff 路径反转义、Hunk 行展开与阈值分块。

use super::BuiltHunkChunks;
use crate::ipc::DiffChunkSlice;
use crate::ipc::DiffLine;
use crate::thresholds::evaluate_chunk_limits;
use crate::thresholds::DIFF_CHUNK_MAX_BYTES;

/// 反解 Git 在路径含引号、反斜杠或控制字符时输出的 C 风格双引号路径
pub(super) fn unquote_git_diff_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return raw.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0usize;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            i += 1;
            match inner[i] {
                b'\\' => {
                    out.push(b'\\');
                    i += 1;
                }
                b'"' => {
                    out.push(b'"');
                    i += 1;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 1;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 1;
                }
                b't' => {
                    out.push(b'\t');
                    i += 1;
                }
                b'a' => {
                    out.push(0x07);
                    i += 1;
                }
                b'b' => {
                    out.push(0x08);
                    i += 1;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 1;
                }
                b'v' => {
                    out.push(0x0b);
                    i += 1;
                }
                b'0'..=b'3'
                    if i + 2 < inner.len()
                        && (b'0'..=b'7').contains(&inner[i + 1])
                        && (b'0'..=b'7').contains(&inner[i + 2]) =>
                {
                    let val = ((inner[i] - b'0') << 6)
                        | ((inner[i + 1] - b'0') << 3)
                        | (inner[i + 2] - b'0');
                    out.push(val);
                    i += 3;
                }
                other => {
                    out.push(other);
                    i += 1;
                }
            }
        } else {
            out.push(inner[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 在不超过 `max_bytes` 的前提下寻找最大合法 UTF-8 字符边界字节偏移
pub(super) fn floor_utf8_char_boundary(text: &str, max_bytes: usize) -> usize {
    if max_bytes >= text.len() {
        return text.len();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// P1-07：将单个 Hunk 的逻辑行展开为每条字节数严格 `<= DIFF_CHUNK_MAX_BYTES` 的 UTF-8 字符边界安全片段序列；
/// 超过 128 KiB 的单行拆分为多条共享同一 `(kind, hunk_id, old_line_number, new_line_number)` 的连续行内续片
pub(super) fn expand_hunk_lines_utf8_safe(lines: &[DiffLine]) -> Vec<DiffLine> {
    let mut expanded = Vec::with_capacity(lines.len());
    for line in lines {
        if line.content.len() <= DIFF_CHUNK_MAX_BYTES {
            expanded.push(line.clone());
            continue;
        }

        let mut remaining = line.content.as_str();
        while !remaining.is_empty() {
            let split_at = floor_utf8_char_boundary(remaining, DIFF_CHUNK_MAX_BYTES);
            let take = if split_at == 0 {
                remaining
                    .chars()
                    .next()
                    .map_or(remaining.len(), char::len_utf8)
            } else {
                split_at
            };
            let (head, tail) = remaining.split_at(take);
            expanded.push(DiffLine {
                kind: line.kind,
                hunk_id: line.hunk_id.clone(),
                old_line_number: line.old_line_number,
                new_line_number: line.new_line_number,
                content: head.to_string(),
            });
            remaining = tail;
        }
    }
    expanded
}

/// 将单个 Hunk 按分片硬上限（`evaluate_chunk_limits`：500 行 / 128 KiB）切分为连续无重无漏的 `BuiltHunkChunks`
/// （严格遵守 128 KiB 硬上限，不豁免任何超长单行）
pub(super) fn slice_hunk_into_chunks(
    hunk_index: u32,
    hunk_id: &str,
    logical_lines: &[DiffLine],
) -> BuiltHunkChunks {
    let bounded_lines = expand_hunk_lines_utf8_safe(logical_lines);
    if bounded_lines.is_empty() {
        return BuiltHunkChunks {
            slices: vec![DiffChunkSlice {
                hunk_id: hunk_id.to_string(),
                hunk_index,
                chunk_index: 0,
                total_chunks: 1,
                offset_lines: 0,
                offset_bytes: 0,
                line_count: 0,
                byte_size: 0,
            }],
            chunk_lines: vec![Vec::new()],
        };
    }

    let mut chunk_lines: Vec<Vec<DiffLine>> = Vec::new();
    let mut ranges: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut cursor = 0usize;
    let mut offset_bytes = 0usize;

    while cursor < bounded_lines.len() {
        let range_start = cursor;
        let mut count_lines = 0usize;
        let mut count_bytes = 0usize;

        while cursor < bounded_lines.len() {
            let line_bytes = bounded_lines[cursor].content.len();
            let candidate_lines = count_lines + 1;
            let candidate_bytes = count_bytes.saturating_add(line_bytes);

            // 每条展开片段已保证 <= DIFF_CHUNK_MAX_BYTES，严格执行分片硬上限，不再豁免单行越界
            if evaluate_chunk_limits(candidate_lines, candidate_bytes) {
                break;
            }

            count_lines = candidate_lines;
            count_bytes = candidate_bytes;
            cursor += 1;
        }

        debug_assert!(cursor > range_start);
        debug_assert!(!evaluate_chunk_limits(count_lines, count_bytes));

        chunk_lines.push(bounded_lines[range_start..cursor].to_vec());
        ranges.push((range_start, count_lines, offset_bytes, count_bytes));
        offset_bytes = offset_bytes.saturating_add(count_bytes);
    }

    let total_chunks = u32::try_from(ranges.len()).unwrap_or(u32::MAX);
    let slices = ranges
        .into_iter()
        .enumerate()
        .map(
            |(idx, (offset_lines, line_count, chunk_offset_bytes, byte_size))| DiffChunkSlice {
                hunk_id: hunk_id.to_string(),
                hunk_index,
                chunk_index: u32::try_from(idx).unwrap_or(u32::MAX),
                total_chunks,
                offset_lines,
                offset_bytes: chunk_offset_bytes,
                line_count,
                byte_size,
            },
        )
        .collect();

    BuiltHunkChunks {
        slices,
        chunk_lines,
    }
}
