//! Tags 远端推送与远端删除的 O(N) 流式逐行 Porcelain 解析与严格集合对账（W4A-R1-P1-09）
//!
//! 严格安全不变量：
//! - 直接在 `on_stdout_chunk` 中逐行解析，消除 4 MiB 原始 stdout 截断静默丢弃；
//! - 显式跟踪超长行截断、非 UTF-8、NUL 字节、残缺尾行、畸形制表符行、多 `To ` 头、记录上限溢出与 `stdout_stream_incomplete`；
//! - 严格比对预期 `refs/tags/<name>` 集合与实际返回集合：缺失、重复、异常目标或截断一律标 `TagPushRefStatus::Unknown`，绝不合成成功回执！

use super::MAX_SYNC_UNBROKEN_LINE_BYTES;
use crate::ipc::{sanitize_diagnostic, TagPushRefResult, TagPushRefStatus};
use std::collections::{BTreeMap, BTreeSet};

/// 单条已解析并保留原始无损 `src`/`dst` 字段的标签 porcelain 记录
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedTagPorcelainRecord {
    pub(crate) flag: String,
    pub(crate) src: String,
    pub(crate) dst: String,
    pub(crate) summary: String,
}

/// 流式消费完整未裁剪 stdout 产出的标签 porcelain 协议摘要
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TagPorcelainStreamSummary {
    pub(crate) records: Vec<OwnedTagPorcelainRecord>,
    pub(crate) total_record_count: u64,
    pub(crate) record_cap_exceeded: bool,
    pub(crate) malformed_tab_line_count: u64,
    pub(crate) to_header_count: u64,
    pub(crate) oversized_line_truncated: bool,
    pub(crate) non_utf8_detected: bool,
    pub(crate) nul_byte_detected: bool,
    pub(crate) unterminated_trailing_line: bool,
}

impl TagPorcelainStreamSummary {
    /// 是否存在任意流式协议完整性异常（含管道未 EOF、读取失败或排空超时）
    pub(crate) fn is_protocol_incomplete(&self, stdout_stream_incomplete: bool) -> bool {
        self.record_cap_exceeded
            || self.malformed_tab_line_count > 0
            || self.to_header_count > 1
            || self.oversized_line_truncated
            || self.non_utf8_detected
            || self.nul_byte_detected
            || self.unterminated_trailing_line
            || stdout_stream_incomplete
    }

    /// 是否观测到任何 porcelain 记录或协议异常（决定是否可安全降级常规同步错误分类）
    pub(crate) fn saw_any_record_or_anomaly(&self, stdout_stream_incomplete: bool) -> bool {
        self.total_record_count > 0 || self.is_protocol_incomplete(stdout_stream_incomplete)
    }

    /// 导出当前已经解析出的所有逐 ref 结果快照（供在途取消/超时对账保留已发生的远端写入回执，W4A-R1-P1-10）
    pub(crate) fn to_partial_ref_results(&self) -> Vec<TagPushRefResult> {
        self.records
            .iter()
            .map(|rec| {
                let tag_name = rec
                    .dst
                    .strip_prefix("refs/tags/")
                    .unwrap_or(&rec.dst)
                    .to_string();
                let clean_summary = sanitize_diagnostic(rec.summary.trim());
                let reason = (!clean_summary.is_empty()).then_some(clean_summary);
                let status = map_porcelain_record_to_status(&rec.flag, &rec.summary);
                TagPushRefResult {
                    tag_name,
                    remote_ref: rec.dst.clone(),
                    status,
                    reason,
                }
            })
            .collect()
    }
}

/// 判定 `!` porcelain 摘要是否表示 Git 2.40 `REF_STATUS_EXPECTING_REPORT`（`[remote failure]` / 远端未回报最终状态，可能已写入，W4A-R1-P1-10）
pub(crate) fn is_expecting_report_or_remote_failure_summary(summary: &str) -> bool {
    let lower = summary.trim().to_ascii_lowercase();
    lower.starts_with("[remote failure]")
        || lower.contains("remote failed to report status")
        || lower.contains("expecting report")
}

/// 判定 `!` porcelain 摘要是否表示明确的本地/远端拒绝（`[rejected]` 或 `[remote rejected]`，W4A-R1-P1-10）
pub(crate) fn is_explicit_rejection_summary(summary: &str) -> bool {
    let lower = summary.trim().to_ascii_lowercase();
    lower.starts_with("[rejected]") || lower.starts_with("[remote rejected]")
}

/// 将 porcelain 首列标志与摘要精确映射为状态（严格区分 `[remote failure]` -> `Unknown` 与明确拒绝 -> `Rejected`，W4A-R1-P1-10）
fn map_porcelain_record_to_status(flag: &str, summary: &str) -> TagPushRefStatus {
    match flag {
        "*" => TagPushRefStatus::Created,
        " " | "+" => TagPushRefStatus::Updated,
        "-" => TagPushRefStatus::Deleted,
        "=" => TagPushRefStatus::UpToDate,
        "!" => {
            if is_expecting_report_or_remote_failure_summary(summary) {
                TagPushRefStatus::Unknown
            } else if is_explicit_rejection_summary(summary) {
                TagPushRefStatus::Rejected
            } else {
                TagPushRefStatus::Unknown
            }
        }
        _ => TagPushRefStatus::Unknown,
    }
}

/// 有界内存的标签 `git push --porcelain` 流式逐行解析器（W4A-R1-P1-09）
#[derive(Debug, Clone)]
pub(crate) struct TagPorcelainStreamParser {
    line_buf: Vec<u8>,
    discarding_oversized_line: bool,
    finished: bool,
    max_records: usize,
    summary: TagPorcelainStreamSummary,
}

impl TagPorcelainStreamParser {
    /// 构造带记录数上限的流式解析器（常规设为 `expected_count.saturating_add(128)`，超限置 `record_cap_exceeded` 绝不静默截断）
    pub(crate) fn with_max_records(max_records: usize) -> Self {
        Self {
            line_buf: Vec::with_capacity(256),
            discarding_oversized_line: false,
            finished: false,
            max_records: max_records.max(16),
            summary: TagPorcelainStreamSummary::default(),
        }
    }

    /// 增量消费一个原始 stdout 字节块（按 `\n` 切行，单行上限 `MAX_SYNC_UNBROKEN_LINE_BYTES`）
    pub(crate) fn push_bytes(&mut self, chunk: &[u8]) {
        if chunk.is_empty() || self.finished {
            return;
        }
        if chunk.contains(&0) {
            self.summary.nul_byte_detected = true;
        }

        let mut offset = 0usize;
        while offset < chunk.len() {
            let slice = &chunk[offset..];
            if let Some(rel_nl) = slice.iter().position(|&b| b == b'\n') {
                let segment = &slice[..rel_nl];
                offset += rel_nl + 1;
                if self.discarding_oversized_line {
                    self.discarding_oversized_line = false;
                    self.line_buf.clear();
                    continue;
                }
                if self.line_buf.len().saturating_add(segment.len()) > MAX_SYNC_UNBROKEN_LINE_BYTES
                {
                    self.summary.oversized_line_truncated = true;
                    self.line_buf.clear();
                    continue;
                }
                self.line_buf.extend_from_slice(segment);
                self.process_completed_line();
                self.line_buf.clear();
            } else {
                if !self.discarding_oversized_line {
                    if self.line_buf.len().saturating_add(slice.len())
                        > MAX_SYNC_UNBROKEN_LINE_BYTES
                    {
                        self.summary.oversized_line_truncated = true;
                        self.discarding_oversized_line = true;
                        self.line_buf.clear();
                    } else {
                        self.line_buf.extend_from_slice(slice);
                    }
                }
                break;
            }
        }
    }

    fn process_completed_line(&mut self) {
        let raw_line = self
            .line_buf
            .strip_suffix(b"\r")
            .unwrap_or(&self.line_buf);
        if raw_line.contains(&0) {
            self.summary.nul_byte_detected = true;
            return;
        }
        let Ok(line) = std::str::from_utf8(raw_line) else {
            self.summary.non_utf8_detected = true;
            return;
        };
        if !line.contains('\t') {
            if line.starts_with("To ") {
                self.summary.to_header_count = self.summary.to_header_count.saturating_add(1);
            }
            return;
        }

        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 3 {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        }
        let flag = cols[0];
        let ref_pair = cols[1];
        if ref_pair.chars().any(char::is_control) {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        }
        let Some((src, dst)) = ref_pair.split_once(':') else {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        };
        if dst.is_empty() || dst.contains(':') {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        }

        self.summary.total_record_count = self.summary.total_record_count.saturating_add(1);
        if self.summary.records.len() < self.max_records {
            self.summary.records.push(OwnedTagPorcelainRecord {
                flag: flag.to_string(),
                src: src.to_string(),
                dst: dst.to_string(),
                summary: cols[2].trim().to_string(),
            });
        } else {
            self.summary.record_cap_exceeded = true;
        }
    }

    /// 结束流式消费并返回完整摘要；残缺尾行显式标记 `unterminated_trailing_line = true`
    pub(crate) fn finish(&mut self) -> TagPorcelainStreamSummary {
        if !self.finished {
            if self.discarding_oversized_line {
                self.summary.unterminated_trailing_line = true;
                self.discarding_oversized_line = false;
            }
            if !self.line_buf.is_empty() {
                self.summary.unterminated_trailing_line = true;
                let raw_tail = self
                    .line_buf
                    .strip_suffix(b"\r")
                    .unwrap_or(&self.line_buf);
                if raw_tail.contains(&0) {
                    self.summary.nul_byte_detected = true;
                } else if std::str::from_utf8(raw_tail).is_err() {
                    self.summary.non_utf8_detected = true;
                }
                self.line_buf.clear();
            }
            self.finished = true;
        }
        self.summary.clone()
    }
}

/// 校验推送记录的 `src` 字段是否匹配预期对象表达式（支持 `<oid>` 或 `<oid>^{<type>}`，仅十六进制大小写对齐，绝不 trim）
pub(crate) fn push_record_src_matches_expected(
    src: &str,
    expected_oid_lower: &str,
    expected_type: &str,
) -> bool {
    let expected_typed = format!("{expected_oid_lower}^{{{expected_type}}}");
    if src.eq_ignore_ascii_case(&expected_typed) {
        return true;
    }
    src.len() == expected_oid_lower.len()
        && src.bytes().all(|b| b.is_ascii_hexdigit())
        && src.eq_ignore_ascii_case(expected_oid_lower)
}

/// 推送标签逐 ref 严格对账结果
#[derive(Debug, Clone)]
pub(crate) struct TagPushReconciliation {
    pub(crate) ref_results: Vec<TagPushRefResult>,
    pub(crate) all_succeeded: bool,
    pub(crate) has_rejected: bool,
    pub(crate) has_unknown: bool,
    pub(crate) needs_remote_verification: bool,
    pub(crate) anomaly_notes: Vec<String>,
}

/// 将流式 porcelain 摘要与本次预期推送的标签集合逐项严格匹配（W4A-R1-P1-09）：
/// - 任何缺失回执、重复记录、异常目标、源 OID 不匹配、非法删除标记或协议流不完整，
///   均标记为 `TagPushRefStatus::Unknown`、`has_unknown = true`、`all_succeeded = false`，绝不合成成功！
pub(crate) fn reconcile_tag_push_porcelain(
    summary: &TagPorcelainStreamSummary,
    expected_targets: &BTreeMap<String, (String, String, String)>, // remote_ref -> (tag_name, oid_lower, obj_type)
    exit_success: bool,
    stdout_stream_incomplete: bool,
) -> TagPushReconciliation {
    let protocol_incomplete = summary.is_protocol_incomplete(stdout_stream_incomplete);
    let mut anomaly_notes: Vec<String> = Vec::new();
    if summary.oversized_line_truncated {
        anomaly_notes.push("porcelain 输出包含超长截断行".to_string());
    }
    if summary.record_cap_exceeded {
        anomaly_notes.push("porcelain 记录数量超出预期上限".to_string());
    }
    if summary.malformed_tab_line_count > 0 {
        anomaly_notes.push(format!(
            "porcelain 包含 {} 条格式异常行",
            summary.malformed_tab_line_count
        ));
    }
    if summary.to_header_count > 1 {
        anomaly_notes.push(format!(
            "porcelain 观测到多个推送目标头（共 {} 个）",
            summary.to_header_count
        ));
    }
    if summary.non_utf8_detected {
        anomaly_notes.push("porcelain 输出包含非 UTF-8 字节".to_string());
    }
    if summary.nul_byte_detected {
        anomaly_notes.push("porcelain 输出包含 NUL 字节".to_string());
    }
    if summary.unterminated_trailing_line {
        anomaly_notes.push("porcelain 输出末尾存在未完结残缺行".to_string());
    }
    if stdout_stream_incomplete {
        anomaly_notes.push("stdout 输出流未完整到达 EOF 或发生读取/排空异常".to_string());
    }

    let mut records_by_ref: BTreeMap<String, Vec<&OwnedTagPorcelainRecord>> = BTreeMap::new();
    let mut unexpected_refs: BTreeSet<String> = BTreeSet::new();
    for rec in &summary.records {
        if expected_targets.contains_key(&rec.dst) {
            records_by_ref
                .entry(rec.dst.clone())
                .or_default()
                .push(rec);
        } else {
            unexpected_refs.insert(rec.dst.clone());
        }
    }

    let mut ref_results: Vec<TagPushRefResult> = Vec::with_capacity(
        expected_targets.len().saturating_add(unexpected_refs.len()),
    );
    let mut has_rejected = false;
    let mut has_unknown = protocol_incomplete;
    let mut needs_remote_verification = protocol_incomplete;

    for (remote_ref, (tag_name, expected_oid, expected_type)) in expected_targets {
        match records_by_ref.get(remote_ref).map(Vec::as_slice) {
            None | Some([]) => {
                // 缺失回执绝不合成成功！
                has_unknown = true;
                needs_remote_verification = true;
                anomaly_notes.push(format!("预期标签 '{remote_ref}' 缺失 porcelain 回执"));
                ref_results.push(TagPushRefResult {
                    tag_name: tag_name.clone(),
                    remote_ref: remote_ref.clone(),
                    status: TagPushRefStatus::Unknown,
                    reason: Some(
                        "git push --porcelain 缺失该标签的逐 ref 回执，结果未知（禁止合成成功）"
                            .to_string(),
                    ),
                });
            }
            Some([rec]) => {
                let clean_summary = sanitize_diagnostic(rec.summary.trim());
                let src_ok = push_record_src_matches_expected(&rec.src, expected_oid, expected_type);
                if !src_ok {
                    has_unknown = true;
                    needs_remote_verification = true;
                    anomaly_notes.push(format!(
                        "标签 '{remote_ref}' 回执源表达式异常（'{}'）",
                        sanitize_diagnostic(&rec.src)
                    ));
                    ref_results.push(TagPushRefResult {
                        tag_name: tag_name.clone(),
                        remote_ref: remote_ref.clone(),
                        status: TagPushRefStatus::Unknown,
                        reason: Some(format!(
                            "porcelain 回执源对象与已确认快照不匹配（收到 '{}'），结果未知",
                            sanitize_diagnostic(&rec.src)
                        )),
                    });
                    continue;
                }
                match rec.flag.as_str() {
                    "*" | " " | "+" | "=" => {
                        if protocol_incomplete {
                            has_unknown = true;
                            needs_remote_verification = true;
                            ref_results.push(TagPushRefResult {
                                tag_name: tag_name.clone(),
                                remote_ref: remote_ref.clone(),
                                status: TagPushRefStatus::Unknown,
                                reason: Some(format!(
                                    "输出流不完整（原回执 '{}'），结果需以远端核实为准",
                                    clean_summary
                                )),
                            });
                        } else {
                            let status = map_porcelain_record_to_status(&rec.flag, &rec.summary);
                            ref_results.push(TagPushRefResult {
                                tag_name: tag_name.clone(),
                                remote_ref: remote_ref.clone(),
                                status,
                                reason: (!clean_summary.is_empty()).then_some(clean_summary),
                            });
                        }
                    }
                    "!" => {
                        // W4A-R1-P1-10：严格区分 Git 2.40 `REF_STATUS_EXPECTING_REPORT`（`[remote failure]`）与明确拒绝；
                        // `[remote failure]` 或缺少明确拒绝前缀的 `!` 一律标为 `Unknown` 并触发远端对账，禁止误判为已拒绝！
                        if is_expecting_report_or_remote_failure_summary(&rec.summary) {
                            has_unknown = true;
                            needs_remote_verification = true;
                            anomaly_notes.push(format!(
                                "标签 '{remote_ref}' 远端未能回报最终状态（'{}'），写入可能已生效",
                                clean_summary
                            ));
                            ref_results.push(TagPushRefResult {
                                tag_name: tag_name.clone(),
                                remote_ref: remote_ref.clone(),
                                status: TagPushRefStatus::Unknown,
                                reason: Some(format!(
                                    "远端未回报最终写入状态（{}），写入可能已生效，禁止自动重试",
                                    if clean_summary.is_empty() {
                                        "[remote failure]"
                                    } else {
                                        clean_summary.as_str()
                                    }
                                )),
                            });
                        } else if is_explicit_rejection_summary(&rec.summary) {
                            has_rejected = true;
                            // 部分拒绝同样需要复读已确认推送端点以保留远端真实状态（W4A-R1-P1-10）
                            needs_remote_verification = true;
                            ref_results.push(TagPushRefResult {
                                tag_name: tag_name.clone(),
                                remote_ref: remote_ref.clone(),
                                status: TagPushRefStatus::Rejected,
                                reason: (!clean_summary.is_empty()).then_some(clean_summary),
                            });
                        } else {
                            has_unknown = true;
                            needs_remote_verification = true;
                            anomaly_notes.push(format!(
                                "标签 '{remote_ref}' 返回未明确归类的 '!' 摘要（'{}'），结果未知",
                                clean_summary
                            ));
                            ref_results.push(TagPushRefResult {
                                tag_name: tag_name.clone(),
                                remote_ref: remote_ref.clone(),
                                status: TagPushRefStatus::Unknown,
                                reason: Some(format!(
                                    "porcelain 返回非明确拒绝的 '!' 状态（{}），远端最终状态未知，禁止自动重试",
                                    clean_summary
                                )),
                            });
                        }
                    }
                    "-" => {
                        // 推送标签不应出现删除回执
                        has_unknown = true;
                        needs_remote_verification = true;
                        anomaly_notes.push(format!("推送标签 '{remote_ref}' 出现非预期删除标记 '-'"));
                        ref_results.push(TagPushRefResult {
                            tag_name: tag_name.clone(),
                            remote_ref: remote_ref.clone(),
                            status: TagPushRefStatus::Unknown,
                            reason: Some(
                                "推送标签回执出现非预期删除标记 '-'，结果异常未知".to_string(),
                            ),
                        });
                    }
                    other => {
                        has_unknown = true;
                        needs_remote_verification = true;
                        ref_results.push(TagPushRefResult {
                            tag_name: tag_name.clone(),
                            remote_ref: remote_ref.clone(),
                            status: TagPushRefStatus::Unknown,
                            reason: Some(format!(
                                "porcelain 返回未知状态标记 '{}'（{}）",
                                sanitize_diagnostic(other),
                                clean_summary
                            )),
                        });
                    }
                }
            }
            Some(dups) => {
                // 重复回执绝不取首条凑数
                has_unknown = true;
                needs_remote_verification = true;
                anomaly_notes.push(format!(
                    "预期标签 '{remote_ref}' 收到 {} 条重复 porcelain 回执",
                    dups.len()
                ));
                ref_results.push(TagPushRefResult {
                    tag_name: tag_name.clone(),
                    remote_ref: remote_ref.clone(),
                    status: TagPushRefStatus::Unknown,
                    reason: Some(format!(
                        "该标签收到 {} 条重复 porcelain 回执，存在多目标或协议异常，结果未知",
                        dups.len()
                    )),
                });
            }
        }
    }

    // 额外记录任何不在预期清单内的异常目标引用
    for unexpected in unexpected_refs {
        has_unknown = true;
        needs_remote_verification = true;
        anomaly_notes.push(format!(
            "porcelain 出现预期集合之外的异常目标引用 '{}'",
            sanitize_diagnostic(&unexpected)
        ));
        let tag_name = unexpected
            .strip_prefix("refs/tags/")
            .unwrap_or(&unexpected)
            .to_string();
        ref_results.push(TagPushRefResult {
            tag_name,
            remote_ref: unexpected,
            status: TagPushRefStatus::Unknown,
            reason: Some("该目标引用不在本次确认推送集合内，已标记结果未知".to_string()),
        });
    }

    // 若进程非零退出但未观测到任何拒绝或未知项，仍不可宣称成功
    if !exit_success && !has_rejected && !has_unknown {
        has_unknown = true;
        needs_remote_verification = true;
        anomaly_notes.push("git push 非零退出但未返回对应拒绝记录，结果未知".to_string());
    }

    let all_succeeded = exit_success && !has_rejected && !has_unknown && !protocol_incomplete;

    TagPushReconciliation {
        ref_results,
        all_succeeded,
        has_rejected,
        has_unknown,
        needs_remote_verification,
        anomaly_notes,
    }
}

/// 远端删除单个标签的严格 porcelain 裁定结论（W4A-R1-P0-03 / P1-09）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TagDeleteRemotePorcelainVerdict {
    /// 经完整无异常 porcelain 精确确认远端已删除（恰好 1 条 `-\t:refs/tags/<name>\t...` 且退出码 0）
    Deleted { ref_result: TagPushRefResult },
    /// 远端标签对象已与确认快照不符（`--force-with-lease` 返回 `[rejected] (stale info)`），保护了新对象
    StaleLeaseRejected { reason: String },
    /// 远端明确拒绝（非 stale lease）
    Rejected { ref_result: TagPushRefResult },
    /// 缺失回执、重复记录、异常目标、截断或流不完整（禁止合成 Deleted，须远端核实）
    Unknown {
        ref_result: TagPushRefResult,
        anomaly_notes: Vec<String>,
    },
}

/// 严格裁定单个远端标签条件删除的流式 porcelain 摘要（禁止在缺失回执时根据退出码合成 Deleted，W4A-R1-P1-09）
pub(crate) fn evaluate_tag_delete_remote_porcelain(
    summary: &TagPorcelainStreamSummary,
    tag_name: &str,
    expected_remote_ref: &str,
    exit_success: bool,
    stdout_stream_incomplete: bool,
) -> TagDeleteRemotePorcelainVerdict {
    let protocol_incomplete = summary.is_protocol_incomplete(stdout_stream_incomplete);
    let mut notes = Vec::new();
    if summary.oversized_line_truncated {
        notes.push("porcelain 存在超长截断行".to_string());
    }
    if summary.record_cap_exceeded {
        notes.push("porcelain 记录数超出上限".to_string());
    }
    if summary.malformed_tab_line_count > 0 {
        notes.push(format!(
            "porcelain 包含 {} 条畸形行",
            summary.malformed_tab_line_count
        ));
    }
    if summary.to_header_count > 1 {
        notes.push(format!(
            "porcelain 观测到多个推送目标头（共 {} 个）",
            summary.to_header_count
        ));
    }
    if summary.non_utf8_detected {
        notes.push("porcelain 包含非 UTF-8 字节".to_string());
    }
    if summary.nul_byte_detected {
        notes.push("porcelain 包含 NUL 字节".to_string());
    }
    if summary.unterminated_trailing_line {
        notes.push("porcelain 存在残缺尾行".to_string());
    }
    if stdout_stream_incomplete {
        notes.push("stdout 输出流未确认完整到达 EOF".to_string());
    }

    if protocol_incomplete {
        return TagDeleteRemotePorcelainVerdict::Unknown {
            ref_result: TagPushRefResult {
                tag_name: tag_name.to_string(),
                remote_ref: expected_remote_ref.to_string(),
                status: TagPushRefStatus::Unknown,
                reason: Some(format!(
                    "远端删除 porcelain 输出流不完整（{}），禁止合成删除成功",
                    notes.join("；")
                )),
            },
            anomaly_notes: notes,
        };
    }

    if summary.records.len() != 1 {
        let detail = if summary.records.is_empty() {
            "git push --porcelain 未返回目标标签删除回执（禁止根据退出码合成 Deleted）".to_string()
        } else {
            format!(
                "期望恰好 1 条目标标签删除回执，实际收到 {} 条（存在重复或异常目标风险）",
                summary.records.len()
            )
        };
        notes.push(detail.clone());
        return TagDeleteRemotePorcelainVerdict::Unknown {
            ref_result: TagPushRefResult {
                tag_name: tag_name.to_string(),
                remote_ref: expected_remote_ref.to_string(),
                status: TagPushRefStatus::Unknown,
                reason: Some(detail),
            },
            anomaly_notes: notes,
        };
    }

    let rec = &summary.records[0];
    if rec.dst != expected_remote_ref {
        let detail = format!(
            "porcelain 返回目标引用 '{}' 与预期 '{}' 不匹配，结果未知",
            sanitize_diagnostic(&rec.dst),
            expected_remote_ref
        );
        notes.push(detail.clone());
        return TagDeleteRemotePorcelainVerdict::Unknown {
            ref_result: TagPushRefResult {
                tag_name: tag_name.to_string(),
                remote_ref: expected_remote_ref.to_string(),
                status: TagPushRefStatus::Unknown,
                reason: Some(detail),
            },
            anomaly_notes: notes,
        };
    }

    let clean_summary = sanitize_diagnostic(rec.summary.trim());
    match rec.flag.as_str() {
        "-" => {
            if !exit_success || !rec.src.is_empty() {
                let detail = format!(
                    "远端删除回执状态与退出码或源字段不一致（exit_success={exit_success}, src='{}'），结果未知",
                    sanitize_diagnostic(&rec.src)
                );
                notes.push(detail.clone());
                return TagDeleteRemotePorcelainVerdict::Unknown {
                    ref_result: TagPushRefResult {
                        tag_name: tag_name.to_string(),
                        remote_ref: expected_remote_ref.to_string(),
                        status: TagPushRefStatus::Unknown,
                        reason: Some(detail),
                    },
                    anomaly_notes: notes,
                };
            }
            TagDeleteRemotePorcelainVerdict::Deleted {
                ref_result: TagPushRefResult {
                    tag_name: tag_name.to_string(),
                    remote_ref: expected_remote_ref.to_string(),
                    status: TagPushRefStatus::Deleted,
                    reason: (!clean_summary.is_empty()).then_some(clean_summary),
                },
            }
        }
        "!" => {
            if exit_success {
                let detail = "porcelain 汇报拒绝删除，但 git push 返回退出码 0，结果矛盾未知".to_string();
                notes.push(detail.clone());
                return TagDeleteRemotePorcelainVerdict::Unknown {
                    ref_result: TagPushRefResult {
                        tag_name: tag_name.to_string(),
                        remote_ref: expected_remote_ref.to_string(),
                        status: TagPushRefStatus::Unknown,
                        reason: Some(detail),
                    },
                    anomaly_notes: notes,
                };
            }
            if !rec.src.is_empty() && rec.src != "(delete)" {
                let detail = format!(
                    "远端删除拒绝回执源字段异常（'{}'），结果未知",
                    sanitize_diagnostic(&rec.src)
                );
                notes.push(detail.clone());
                return TagDeleteRemotePorcelainVerdict::Unknown {
                    ref_result: TagPushRefResult {
                        tag_name: tag_name.to_string(),
                        remote_ref: expected_remote_ref.to_string(),
                        status: TagPushRefStatus::Unknown,
                        reason: Some(detail),
                    },
                    anomaly_notes: notes,
                };
            }
            if is_expecting_report_or_remote_failure_summary(&rec.summary) {
                let detail = format!(
                    "远端未回报删除最终状态（{}），远端删除可能已生效，禁止自动重试",
                    if clean_summary.is_empty() {
                        "[remote failure]"
                    } else {
                        clean_summary.as_str()
                    }
                );
                notes.push(detail.clone());
                return TagDeleteRemotePorcelainVerdict::Unknown {
                    ref_result: TagPushRefResult {
                        tag_name: tag_name.to_string(),
                        remote_ref: expected_remote_ref.to_string(),
                        status: TagPushRefStatus::Unknown,
                        reason: Some(detail),
                    },
                    anomaly_notes: notes,
                };
            }
            if let Some(after_tag) = rec.summary.strip_prefix("[rejected]") {
                let lower = after_tag.trim().to_ascii_lowercase();
                if lower == "(stale info)"
                    || lower.starts_with("(stale info,")
                    || lower == "(fetch first)"
                    || lower.starts_with("(fetch first,")
                {
                    return TagDeleteRemotePorcelainVerdict::StaleLeaseRejected {
                        reason: clean_summary,
                    };
                }
            }
            if !is_explicit_rejection_summary(&rec.summary) {
                let detail = format!(
                    "远端删除返回非明确拒绝的 '!' 摘要（{}），结果未知，禁止自动重试",
                    clean_summary
                );
                notes.push(detail.clone());
                return TagDeleteRemotePorcelainVerdict::Unknown {
                    ref_result: TagPushRefResult {
                        tag_name: tag_name.to_string(),
                        remote_ref: expected_remote_ref.to_string(),
                        status: TagPushRefStatus::Unknown,
                        reason: Some(detail),
                    },
                    anomaly_notes: notes,
                };
            }
            TagDeleteRemotePorcelainVerdict::Rejected {
                ref_result: TagPushRefResult {
                    tag_name: tag_name.to_string(),
                    remote_ref: expected_remote_ref.to_string(),
                    status: TagPushRefStatus::Rejected,
                    reason: (!clean_summary.is_empty()).then_some(clean_summary),
                },
            }
        }
        other => {
            let detail = format!(
                "远端删除 porcelain 返回非预期状态标记 '{}'（{}），禁止按删除成功处理",
                sanitize_diagnostic(other),
                clean_summary
            );
            notes.push(detail.clone());
            TagDeleteRemotePorcelainVerdict::Unknown {
                ref_result: TagPushRefResult {
                    tag_name: tag_name.to_string(),
                    remote_ref: expected_remote_ref.to_string(),
                    status: TagPushRefStatus::Unknown,
                    reason: Some(detail),
                },
                anomaly_notes: notes,
            }
        }
    }
}

/// 便捷解析辅助（供单元测试验证基础 porcelain 文本解析，内部复用 `TagPorcelainStreamParser`）
#[cfg(test)]
pub(crate) fn parse_tag_push_porcelain(raw_stdout: &str) -> Vec<TagPushRefResult> {
    let mut parser = TagPorcelainStreamParser::with_max_records(4096);
    parser.push_bytes(raw_stdout.as_bytes());
    let summary = parser.finish();
    summary.to_partial_ref_results()
}
