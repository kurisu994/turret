use super::*;

pub(super) fn build_chat_completions_body(
    config: &AiClientConfig,
    context: &AiCommitContext,
) -> Result<Vec<u8>, AppError> {
    let mut messages = Vec::with_capacity(2);
    if !config.system_prompt.trim().is_empty() {
        messages.push(serde_json::json!({
            "role": "system",
            "content": config.system_prompt,
        }));
    }
    messages.push(serde_json::json!({
        "role": "user",
        "content": context.prompt_text,
    }));

    let payload = serde_json::json!({
        "model": config.model.trim(),
        "stream": true,
        "messages": messages,
    });
    serde_json::to_vec(&payload)
        .map_err(|err| AppError::serialization_error(format!("序列化 OpenAI 请求体失败: {err}")))
}

/// 后台阻塞传输线程向异步流控循环发送的事件（经有界同步通道背压传递）
pub(super) enum TransportEvent {
    Head { framing_delimited: bool },
    Bytes(Vec<u8>),
    Eof,
    Cancelled,
    Failed(Box<AppError>),
}

/// 底层传输参数包（纯 owned，可安全送入 `tokio::task::spawn_blocking`）
pub(super) struct TransportParams {
    pub(super) endpoint: ParsedEndpoint,
    pub(super) body: Vec<u8>,
    pub(super) secret: Arc<SecretString>,
    pub(super) connect_timeout: Duration,
    pub(super) idle_timeout: Duration,
    pub(super) cancel: AiCancelHandle,
    pub(super) internal_stop: Arc<AtomicBool>,
}

impl TransportParams {
    pub(super) fn should_stop(&self) -> bool {
        self.cancel.has_cancel_won() || self.internal_stop.load(Ordering::SeqCst)
    }
}

/// HTTP 响应头解析结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedHttpHead {
    pub(super) status_code: u16,
    pub(super) status_reason: String,
    pub(super) is_chunked: bool,
    pub(super) content_length: Option<usize>,
    pub(super) has_content_encoding: bool,
}

fn find_http_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let crlf_pos = buf.windows(4).position(|w| w == b"\r\n\r\n");
    let lf_pos = buf.windows(2).position(|w| w == b"\n\n");
    match (crlf_pos, lf_pos) {
        (Some(a), Some(b)) => {
            if a <= b {
                Some((a, 4))
            } else {
                Some((b, 2))
            }
        }
        (Some(a), None) => Some((a, 4)),
        (None, Some(b)) => Some((b, 2)),
        (None, None) => None,
    }
}

fn parse_single_http_head(raw_head: &[u8]) -> Result<ParsedHttpHead, AppError> {
    let text = String::from_utf8_lossy(raw_head);
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));

    let status_line = lines
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| AppError::io_error("AI 服务返回空的 HTTP 响应状态行"))?;

    let version_end = status_line
        .find(|ch: char| ch.is_ascii_whitespace())
        .ok_or_else(|| AppError::io_error("AI 服务返回格式非法的 HTTP 状态行"))?;
    let version = &status_line[..version_end];
    if !version.starts_with("HTTP/") {
        return Err(AppError::io_error(format!(
            "AI 服务返回无法识别的 HTTP 协议头: {version}"
        )));
    }
    let after_version = status_line[version_end..].trim_start();
    let (code_str, reason_str) = match after_version.find(|ch: char| ch.is_ascii_whitespace()) {
        Some(idx) => (&after_version[..idx], after_version[idx..].trim()),
        None => (after_version, ""),
    };
    let status_code = code_str
        .parse::<u16>()
        .map_err(|_| AppError::io_error(format!("AI 服务返回非法 HTTP 状态码: {code_str}")))?;

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    let mut has_content_encoding = false;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, val)) = line.split_once(':') {
            let header_name = name.trim();
            let header_value = val.trim();
            if header_name.eq_ignore_ascii_case("transfer-encoding")
                && header_value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
            {
                is_chunked = true;
            } else if header_name.eq_ignore_ascii_case("content-length") {
                let parsed_len = header_value.parse::<usize>().map_err(|_| {
                    AppError::io_error(format!(
                        "AI 服务返回非法 Content-Length 头: '{header_value}'"
                    ))
                })?;
                if let Some(prev) = content_length {
                    if prev != parsed_len {
                        return Err(AppError::io_error(
                            "AI 服务返回相互冲突的多个 Content-Length 响应头",
                        ));
                    }
                } else {
                    content_length = Some(parsed_len);
                }
            } else if header_name.eq_ignore_ascii_case("content-encoding")
                && !header_value.is_empty()
                && !header_value.eq_ignore_ascii_case("identity")
            {
                has_content_encoding = true;
            }
        }
    }

    if is_chunked {
        content_length = None;
    }

    Ok(ParsedHttpHead {
        status_code,
        status_reason: reason_str.to_string(),
        is_chunked,
        content_length,
        has_content_encoding,
    })
}

/// 尝试从累积缓冲中解析出最终 HTTP 响应头（自动跳过 `1xx` 及代理 `200 Connection established` 隧道头）
pub(super) fn try_extract_http_head(
    buf: &mut Vec<u8>,
    allow_proxy_connect_header: bool,
) -> Result<Option<ParsedHttpHead>, AppError> {
    loop {
        let Some((sep_pos, sep_len)) = find_http_header_end(buf) else {
            if buf.len() > MAX_HTTP_HEADER_BYTES {
                return Err(AppError::io_error("AI 服务 HTTP 响应头超过大小上限"));
            }
            return Ok(None);
        };

        let head = parse_single_http_head(&buf[..sep_pos])?;
        buf.drain(..sep_pos + sep_len);

        let is_informational = (100..200).contains(&head.status_code);
        let is_proxy_connect = allow_proxy_connect_header
            && head.status_code == 200
            && head
                .status_reason
                .to_ascii_lowercase()
                .contains("connection established");

        if is_informational || is_proxy_connect {
            continue;
        }

        return Ok(Some(head));
    }
}

/// 根据非 2xx HTTP 状态码与脱敏后的错误响应体构造统一 `AppError`
pub(super) fn map_http_error_status(
    status_code: u16,
    status_reason: &str,
    raw_body: &[u8],
    known_secret: &str,
) -> AppError {
    let raw_text = String::from_utf8_lossy(raw_body);
    let cleaned = scrub_text(raw_text.trim(), &[known_secret]);
    let excerpt: String = cleaned.chars().take(MAX_ERROR_EXCERPT_CHARS).collect();
    let reason_part = if status_reason.is_empty() {
        String::new()
    } else {
        format!(" {status_reason}")
    };

    if status_code == 401 || status_code == 403 {
        let message =
            format!("AI 服务鉴权失败（HTTP {status_code}{reason_part}），请检查 API 密钥");
        let stderr = (!excerpt.is_empty()).then_some(excerpt);
        return AppError::auth_failed(message, stderr);
    }

    let message = if excerpt.is_empty() {
        format!("AI 服务请求失败（HTTP {status_code}{reason_part}）")
    } else {
        format!("AI 服务请求失败（HTTP {status_code}{reason_part}）：{excerpt}")
    };
    let mut err = AppError::io_error(message);
    err.retryable = status_code == 429 || status_code >= 500;
    err.details = Some(serde_json::json!({
        "httpStatus": status_code,
        "body": excerpt,
    }));
    err
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkedState {
    ReadingSizeLine,
    ReadingData { remaining: usize },
    ReadingDataCrlf,
    ReadingTrailers,
    Finished,
}

/// HTTP/1.1 `Transfer-Encoding: chunked` 增量流式解码器（严格要求收到 0 长度终结块及空 trailer 才算完成）
#[derive(Debug)]
pub(super) struct ChunkedBodyDecoder {
    state: ChunkedState,
    pending: Vec<u8>,
}

impl ChunkedBodyDecoder {
    pub(super) fn new() -> Self {
        Self {
            state: ChunkedState::ReadingSizeLine,
            pending: Vec::new(),
        }
    }

    pub(super) fn is_finished(&self) -> bool {
        self.state == ChunkedState::Finished
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Result<Vec<u8>, AppError> {
        if self.state == ChunkedState::Finished || bytes.is_empty() {
            return Ok(Vec::new());
        }
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();

        loop {
            match self.state {
                ChunkedState::ReadingSizeLine => {
                    let Some(nl_pos) = self.pending.iter().position(|&b| b == b'\n') else {
                        if self.pending.len() > 1024 {
                            return Err(AppError::io_error("HTTP chunked 块大小行过长"));
                        }
                        break;
                    };
                    let line_bytes: Vec<u8> = self.pending.drain(..=nl_pos).collect();
                    let line = String::from_utf8_lossy(&line_bytes);
                    let trimmed = line.trim_end_matches(['\r', '\n']).trim();
                    let size_hex = trimmed.split(';').next().unwrap_or("").trim();
                    let chunk_size = usize::from_str_radix(size_hex, 16).map_err(|_| {
                        AppError::io_error(format!("HTTP chunked 块长度字段格式非法: '{size_hex}'"))
                    })?;
                    if chunk_size == 0 {
                        self.state = ChunkedState::ReadingTrailers;
                    } else {
                        self.state = ChunkedState::ReadingData {
                            remaining: chunk_size,
                        };
                    }
                }
                ChunkedState::ReadingData { remaining } => {
                    if self.pending.is_empty() {
                        break;
                    }
                    let take = remaining.min(self.pending.len());
                    out.extend_from_slice(&self.pending[..take]);
                    self.pending.drain(..take);
                    let next_remaining = remaining - take;
                    if next_remaining == 0 {
                        self.state = ChunkedState::ReadingDataCrlf;
                    } else {
                        self.state = ChunkedState::ReadingData {
                            remaining: next_remaining,
                        };
                        break;
                    }
                }
                ChunkedState::ReadingDataCrlf => {
                    if self.pending.is_empty() {
                        break;
                    }
                    if self.pending[0] == b'\r' {
                        if self.pending.len() < 2 {
                            break;
                        }
                        if self.pending[1] != b'\n' {
                            return Err(AppError::io_error("HTTP chunked 块末尾缺少 CRLF"));
                        }
                        self.pending.drain(..2);
                        self.state = ChunkedState::ReadingSizeLine;
                    } else if self.pending[0] == b'\n' {
                        self.pending.drain(..1);
                        self.state = ChunkedState::ReadingSizeLine;
                    } else {
                        return Err(AppError::io_error("HTTP chunked 块数据末尾格式非法"));
                    }
                }
                ChunkedState::ReadingTrailers => {
                    let Some(nl_pos) = self.pending.iter().position(|&b| b == b'\n') else {
                        if self.pending.len() > MAX_HTTP_HEADER_BYTES {
                            return Err(AppError::io_error("HTTP chunked trailer 超过大小上限"));
                        }
                        break;
                    };
                    let line_bytes: Vec<u8> = self.pending.drain(..=nl_pos).collect();
                    if line_bytes == b"\n" || line_bytes == b"\r\n" {
                        self.state = ChunkedState::Finished;
                        self.pending.clear();
                        break;
                    }
                }
                ChunkedState::Finished => break,
            }
        }

        Ok(out)
    }
}
