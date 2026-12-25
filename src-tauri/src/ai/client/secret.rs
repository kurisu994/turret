use super::*;

/// Drop 时自动清零并插入内存栅栏的字节缓冲包装
pub(super) struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.fill(0);
        compiler_fence(Ordering::SeqCst);
        self.0.clear();
    }
}

/// 擦除字符串底层字节并清空内容，防止敏感残片滞留堆内存
pub(super) fn zeroize_string(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    bytes.fill(0);
    compiler_fence(Ordering::SeqCst);
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut pos = idx;
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

pub(super) fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    let rem = remainder;
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

pub(super) fn percent_encode_rfc3986(input: &str, uppercase: bool) -> String {
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    const LOWER: &[u8; 16] = b"0123456789abcdef";
    let hex = if uppercase { UPPER } else { LOWER };
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex[(b >> 4) as usize] as char);
            out.push(hex[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn escape_json_secret(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn starts_with_ascii_case_insensitive(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

struct SecretWatchPattern {
    text: String,
    ascii_case_insensitive: bool,
}

impl Drop for SecretWatchPattern {
    fn drop(&mut self) {
        zeroize_string(&mut self.text);
    }
}

/// 跨分片流式已知密钥拦截器（P0-02）
///
/// 在发射任何 `Delta` 帧之前运行：
/// - 同时监测当前会话 API Key 的原始形态、`Bearer <key>`（ASCII 大小写无关）、URL 百分号编码、JSON 转义及 Base64 形态；
/// - 动态保留所有可能成为上述形态前缀的最长尾部（上限 `max_pattern.len() - 1` 字节，严格对齐 UTF-8 字符边界），
///   既保证正常流零额外延迟，又在代理把密钥拆到多个连续 `Delta` 时做到零字节泄露；
/// - 一旦命中立即清空并擦除待发缓冲，返回 `Err(())` 阻断后续输出。
pub(super) struct StreamSecretGuard {
    patterns: Vec<SecretWatchPattern>,
    max_holdback: usize,
    pending: String,
}

impl StreamSecretGuard {
    pub(super) fn new(raw_secret: &str) -> Self {
        let mut patterns: Vec<SecretWatchPattern> = Vec::new();
        let push_unique = |list: &mut Vec<SecretWatchPattern>,
                           candidate: String,
                           ascii_case_insensitive: bool| {
            if candidate.is_empty() {
                return;
            }
            if list.iter().any(|existing| {
                existing.ascii_case_insensitive == ascii_case_insensitive
                    && existing.text == candidate
            }) {
                return;
            }
            list.push(SecretWatchPattern {
                text: candidate,
                ascii_case_insensitive,
            });
        };

        if !raw_secret.is_empty() {
            push_unique(&mut patterns, raw_secret.to_string(), false);

            let trimmed = raw_secret.trim();
            if !trimmed.is_empty() {
                if trimmed != raw_secret {
                    push_unique(&mut patterns, trimmed.to_string(), false);
                }
                push_unique(&mut patterns, format!("bearer {trimmed}"), true);

                let json_escaped = escape_json_secret(trimmed);
                if json_escaped != trimmed {
                    push_unique(&mut patterns, json_escaped, false);
                }

                let pct_upper = percent_encode_rfc3986(trimmed, true);
                if pct_upper != trimmed {
                    push_unique(&mut patterns, pct_upper, false);
                }
                let pct_lower = percent_encode_rfc3986(trimmed, false);
                if pct_lower != trimmed {
                    push_unique(&mut patterns, pct_lower, false);
                }

                if trimmed.len() >= 8 {
                    let b64_std = encode_base64_standard(trimmed.as_bytes());
                    let b64_std_unpadded = b64_std.trim_end_matches('=').to_string();
                    let b64_url = b64_std.replace('+', "-").replace('/', "_");
                    let b64_url_unpadded = b64_url.trim_end_matches('=').to_string();
                    push_unique(&mut patterns, b64_std, false);
                    push_unique(&mut patterns, b64_std_unpadded, false);
                    push_unique(&mut patterns, b64_url, false);
                    push_unique(&mut patterns, b64_url_unpadded, false);
                }
            }
        }

        let max_holdback = patterns
            .iter()
            .map(|p| p.text.len().saturating_sub(1))
            .max()
            .unwrap_or(0);

        Self {
            patterns,
            max_holdback,
            pending: String::new(),
        }
    }

    fn contains_any_pattern(&self, haystack: &str) -> bool {
        self.patterns.iter().any(|pattern| {
            if pattern.ascii_case_insensitive {
                contains_ascii_case_insensitive(haystack, &pattern.text)
            } else {
                haystack.contains(pattern.text.as_str())
            }
        })
    }

    fn is_prefix_of_any_pattern(&self, suffix: &str) -> bool {
        if suffix.is_empty() {
            return false;
        }
        self.patterns.iter().any(|pattern| {
            suffix.len() < pattern.text.len()
                && if pattern.ascii_case_insensitive {
                    starts_with_ascii_case_insensitive(&pattern.text, suffix)
                } else {
                    pattern.text.starts_with(suffix)
                }
        })
    }

    fn compute_hold_start(&self) -> usize {
        if self.pending.is_empty() || self.max_holdback == 0 {
            return self.pending.len();
        }
        let scan_start = floor_char_boundary(
            &self.pending,
            self.pending.len().saturating_sub(self.max_holdback),
        );
        for (rel_idx, _) in self.pending[scan_start..].char_indices() {
            let candidate_start = scan_start + rel_idx;
            if self.is_prefix_of_any_pattern(&self.pending[candidate_start..]) {
                return candidate_start;
            }
        }
        self.pending.len()
    }

    /// 喂入单个待发文本分片，返回可立即安全发出的前缀；若命中任何密钥形态则清空缓冲并返回 `Err(())`
    pub(super) fn push(&mut self, chunk: &str) -> Result<Option<String>, ()> {
        if chunk.is_empty() {
            return Ok(None);
        }
        if self.patterns.is_empty() {
            return Ok(Some(chunk.to_string()));
        }

        self.pending.push_str(chunk);
        if self.contains_any_pattern(&self.pending) {
            self.clear();
            return Err(());
        }

        let hold_start = self.compute_hold_start();
        if hold_start == 0 {
            return Ok(None);
        }
        if hold_start >= self.pending.len() {
            return Ok(Some(std::mem::take(&mut self.pending)));
        }

        let safe_prefix = self.pending[..hold_start].to_string();
        self.pending.drain(..hold_start);
        Ok(Some(safe_prefix))
    }

    /// 流正常结束时冲刷剩余安全尾部（再次核验绝不含已知密钥）
    pub(super) fn finish(&mut self) -> Result<Option<String>, ()> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        if self.contains_any_pattern(&self.pending) {
            self.clear();
            return Err(());
        }
        Ok(Some(std::mem::take(&mut self.pending)))
    }

    /// 立即清零并丢弃所有未发尾部缓冲
    pub(super) fn clear(&mut self) {
        zeroize_string(&mut self.pending);
    }
}

impl Drop for StreamSecretGuard {
    fn drop(&mut self) {
        self.clear();
    }
}

/// 唯一终态帧发射器（维护从 1 严格递增的 `seq` 与终态幂等守卫，防止终态后残留帧或双终态）
pub(super) struct StreamFrameEmitter<F>
where
    F: FnMut(IpcStreamFrame),
{
    request_id: String,
    operation_id: String,
    pub(super) next_seq: u64,
    terminal_emitted: bool,
    on_frame: F,
}

impl<F> StreamFrameEmitter<F>
where
    F: FnMut(IpcStreamFrame),
{
    pub(super) fn new(
        request_id: impl Into<String>,
        operation_id: impl Into<String>,
        on_frame: F,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            operation_id: operation_id.into(),
            next_seq: 1,
            terminal_emitted: false,
            on_frame,
        }
    }

    pub(super) fn emit_delta(&mut self, chunk: String) -> bool {
        if self.terminal_emitted || chunk.is_empty() {
            return false;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        (self.on_frame)(IpcStreamFrame::Delta {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
            chunk,
        });
        true
    }

    pub(super) fn emit_completed(&mut self, state_version: u64) -> Option<IpcStreamFrame> {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = IpcStreamFrame::Completed {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
            state_version,
        };
        (self.on_frame)(frame.clone());
        Some(frame)
    }

    pub(super) fn emit_cancelled(&mut self) -> Option<IpcStreamFrame> {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = IpcStreamFrame::Cancelled {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
        };
        (self.on_frame)(frame.clone());
        Some(frame)
    }

    pub(super) fn emit_failed(&mut self, error: AppError) -> Option<IpcStreamFrame> {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = IpcStreamFrame::Failed {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
            error,
        };
        (self.on_frame)(frame.clone());
        Some(frame)
    }
}

/// 对任意文本执行钥匙串与全局双重脱敏，并显式擦除本次会话的已知密钥明文及常见编码形态
pub(super) fn scrub_text(raw: &str, known_secrets: &[&str]) -> String {
    let mut cleaned = sanitize_keychain_diagnostic(raw, known_secrets);
    for secret in known_secrets {
        if !secret.is_empty() {
            cleaned = cleaned.replace(secret, "[REDACTED]");
            let trimmed = secret.trim();
            if !trimmed.is_empty() {
                if trimmed != *secret {
                    cleaned = cleaned.replace(trimmed, "[REDACTED]");
                }
                let pct_upper = percent_encode_rfc3986(trimmed, true);
                if pct_upper != trimmed {
                    cleaned = cleaned.replace(&pct_upper, "[REDACTED]");
                }
                let pct_lower = percent_encode_rfc3986(trimmed, false);
                if pct_lower != trimmed {
                    cleaned = cleaned.replace(&pct_lower, "[REDACTED]");
                }
                let json_escaped = escape_json_secret(trimmed);
                if json_escaped != trimmed {
                    cleaned = cleaned.replace(&json_escaped, "[REDACTED]");
                }
                if trimmed.len() >= 8 {
                    let b64_std = encode_base64_standard(trimmed.as_bytes());
                    let b64_unpadded = b64_std.trim_end_matches('=');
                    cleaned = cleaned.replace(&b64_std, "[REDACTED]");
                    if !b64_unpadded.is_empty() {
                        cleaned = cleaned.replace(b64_unpadded, "[REDACTED]");
                    }
                }
            }
        }
    }
    sanitize_diagnostic(&cleaned)
}

fn scrub_json_value(value: serde_json::Value, known_secrets: &[&str]) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => {
            serde_json::Value::String(scrub_text(&text, known_secrets))
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .into_iter()
                .map(|item| scrub_json_value(item, known_secrets))
                .collect(),
        ),
        serde_json::Value::Object(map) => {
            let cleaned = map
                .into_iter()
                .map(|(k, v)| (k, scrub_json_value(v, known_secrets)))
                .collect();
            serde_json::Value::Object(cleaned)
        }
        other => other,
    }
}

/// 对 `AppError` 的消息与结构化详情执行双重脱敏兜底并补齐 `operation_id`
pub(super) fn scrub_app_error(
    mut error: AppError,
    known_secrets: &[&str],
    operation_id: &str,
) -> AppError {
    error.message = scrub_text(&error.message, known_secrets);
    error.details = error
        .details
        .map(|details| scrub_json_value(details, known_secrets));
    if error.operation_id.is_none() {
        error.operation_id = Some(operation_id.to_string());
    }
    error
}

pub(super) fn make_cancelled_error(operation_id: &str, message: &str) -> AppError {
    AppError::cancelled(Some(operation_id.to_string()), message, None, None)
}

pub(super) fn make_retryable_io_error(message: impl Into<String>) -> AppError {
    let mut err = AppError::io_error(message);
    err.retryable = true;
    err
}

pub(super) fn make_secret_leak_blocked_error(operation_id: &str) -> AppError {
    let mut err = AppError::io_error(SECRET_LEAK_BLOCKED_MESSAGE);
    err.retryable = false;
    err.operation_id = Some(operation_id.to_string());
    err.details = Some(serde_json::json!({
        "reason": "secret_leak_blocked",
    }));
    err
}
