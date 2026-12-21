//! Diff 体积保护阈值、字符统计口径与分块边界判定模块

use crate::ipc::{DiffThresholds, DiffTruncatedReason};

/// 单文件 Diff 最大直出总行数
pub const MAX_DIFF_LINES: usize = 3_000;
/// 单文件 Diff 最大直出总字节数（512 KiB）
pub const MAX_DIFF_BYTES: usize = 512 * 1024;
/// 单行 Diff 最大直出字符数（按 Unicode 标量值统计，防压缩/混淆文件卡死渲染）
pub const MAX_DIFF_LINE_CHARS: usize = 2_000;
/// 单个 Hunk 分片最大行数
pub const DIFF_CHUNK_MAX_LINES: usize = 500;
/// 单个 Hunk 分片最大字节数（128 KiB）
pub const DIFF_CHUNK_MAX_BYTES: usize = 128 * 1024;

/// Diff 阈值评估结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLimitEvaluation {
    pub summary_only: bool,
    pub reasons: Vec<DiffTruncatedReason>,
}

/// 按 Unicode 标量值（`chars().count()`）统计单行字符数，与共享阈值契约保持一致
pub fn count_line_chars(line: &str) -> usize {
    line.chars().count()
}

/// 判断单行或分块是否超出单个分片上限（严格大于 500 行或 128 KiB 时触发分块切片）
pub fn evaluate_chunk_limits(lines: usize, bytes: usize) -> bool {
    lines > DIFF_CHUNK_MAX_LINES || bytes > DIFF_CHUNK_MAX_BYTES
}

/// 根据行数、字节数与单行最大字符数判断是否必须退回摘要模式（严格大于阈值时触发）
pub fn evaluate_diff_limits(
    lines: usize,
    bytes: usize,
    max_line_chars: usize,
) -> DiffLimitEvaluation {
    let mut reasons = Vec::new();
    if lines > MAX_DIFF_LINES {
        reasons.push(DiffTruncatedReason::MaxLines);
    }
    if bytes > MAX_DIFF_BYTES {
        reasons.push(DiffTruncatedReason::MaxBytes);
    }
    if max_line_chars > MAX_DIFF_LINE_CHARS {
        reasons.push(DiffTruncatedReason::MaxLineChars);
    }

    DiffLimitEvaluation {
        summary_only: !reasons.is_empty(),
        reasons,
    }
}

/// 返回当前生效的冻结 Diff 阈值配置
pub fn current_diff_thresholds() -> DiffThresholds {
    DiffThresholds {
        max_diff_lines: MAX_DIFF_LINES,
        max_diff_bytes: MAX_DIFF_BYTES,
        max_diff_line_chars: MAX_DIFF_LINE_CHARS,
        diff_chunk_max_lines: DIFF_CHUNK_MAX_LINES,
        diff_chunk_max_bytes: DIFF_CHUNK_MAX_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_and_exact_thresholds_do_not_trigger_summary_mode() {
        let below = evaluate_diff_limits(
            MAX_DIFF_LINES - 1,
            MAX_DIFF_BYTES - 1,
            MAX_DIFF_LINE_CHARS - 1,
        );
        assert!(!below.summary_only);
        assert!(below.reasons.is_empty());

        let exact = evaluate_diff_limits(MAX_DIFF_LINES, MAX_DIFF_BYTES, MAX_DIFF_LINE_CHARS);
        assert!(!exact.summary_only);
        assert!(exact.reasons.is_empty());
    }

    #[test]
    fn exceeding_any_single_threshold_triggers_summary_mode_with_exact_reason() {
        let over_lines = evaluate_diff_limits(MAX_DIFF_LINES + 1, 1024, 80);
        assert!(over_lines.summary_only);
        assert_eq!(over_lines.reasons, vec![DiffTruncatedReason::MaxLines]);

        let over_bytes = evaluate_diff_limits(10, MAX_DIFF_BYTES + 1, 80);
        assert!(over_bytes.summary_only);
        assert_eq!(over_bytes.reasons, vec![DiffTruncatedReason::MaxBytes]);

        let over_chars = evaluate_diff_limits(10, 1024, MAX_DIFF_LINE_CHARS + 1);
        assert!(over_chars.summary_only);
        assert_eq!(over_chars.reasons, vec![DiffTruncatedReason::MaxLineChars]);
    }

    #[test]
    fn chunk_boundaries_and_scalar_counting_match_contract() {
        assert!(!evaluate_chunk_limits(DIFF_CHUNK_MAX_LINES - 1, 1024));
        assert!(!evaluate_chunk_limits(DIFF_CHUNK_MAX_LINES, 1024));
        assert!(evaluate_chunk_limits(DIFF_CHUNK_MAX_LINES + 1, 1024));

        assert!(!evaluate_chunk_limits(10, DIFF_CHUNK_MAX_BYTES - 1));
        assert!(!evaluate_chunk_limits(10, DIFF_CHUNK_MAX_BYTES));
        assert!(evaluate_chunk_limits(10, DIFF_CHUNK_MAX_BYTES + 1));

        assert_eq!(count_line_chars("a🚀b"), 3);
    }

    #[test]
    fn exceeding_multiple_thresholds_collects_all_reasons_and_matches_dto() {
        let multi = evaluate_diff_limits(
            MAX_DIFF_LINES + 10,
            MAX_DIFF_BYTES + 10,
            MAX_DIFF_LINE_CHARS + 10,
        );
        assert!(multi.summary_only);
        assert_eq!(
            multi.reasons,
            vec![
                DiffTruncatedReason::MaxLines,
                DiffTruncatedReason::MaxBytes,
                DiffTruncatedReason::MaxLineChars,
            ]
        );

        let thresholds = current_diff_thresholds();
        assert_eq!(thresholds.max_diff_lines, MAX_DIFF_LINES);
        assert_eq!(thresholds.max_diff_bytes, MAX_DIFF_BYTES);
        assert_eq!(thresholds.max_diff_line_chars, MAX_DIFF_LINE_CHARS);
        assert_eq!(thresholds.diff_chunk_max_lines, DIFF_CHUNK_MAX_LINES);
        assert_eq!(thresholds.diff_chunk_max_bytes, DIFF_CHUNK_MAX_BYTES);
    }
}
