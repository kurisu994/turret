use super::*;

/// 解析单行 Markdown 代码围栏头或尾（要求开头连续至少 3 个 `` ` `` 或 `~`；反引号围栏的 info 不得含 `` ` ``）
fn parse_fence_line(trimmed: &str) -> Option<(char, usize, &str)> {
    let first_byte = *trimmed.as_bytes().first()?;
    if first_byte != b'`' && first_byte != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first_byte).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if first_byte == b'`' && info.contains('`') {
        return None;
    }
    Some((first_byte as char, count, info))
}

/// 剥离成对匹配的最外层 Markdown 围栏（与前端 `composer-draft` 逐字符一致）
///
/// 规则：
/// - 规范化 `\r\n` 与独立 `\r` 为 `\n` 后按行切分；
/// - 找首尾非空白行 `first_idx` / `last_idx`（`last_idx <= first_idx` 原样返回）；
/// - 首行须为合法围栏 `(outer_char, outer_len, _)`，末行须为同字符、`close_len >= outer_len` 且 `info` 为空的闭合围栏；
/// - 中间行从 `depth = 1` 起追踪同字符且 `len >= outer_len` 的嵌套围栏（`info` 非空 `depth += 1`，`info` 为空 `depth -= 1` 且降为 0 时立刻原样返回）；
/// - 结束时须满足 `depth == 1`，否则原样返回。
pub fn strip_outer_commit_fence(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let Some(first_idx) = lines.iter().position(|line| !line.trim().is_empty()) else {
        return raw.to_string();
    };
    let Some(last_idx) = lines.iter().rposition(|line| !line.trim().is_empty()) else {
        return raw.to_string();
    };
    if last_idx <= first_idx {
        return raw.to_string();
    }

    let Some((outer_char, outer_len, _outer_info)) = parse_fence_line(lines[first_idx].trim())
    else {
        return raw.to_string();
    };

    let Some((close_char, close_len, close_info)) = parse_fence_line(lines[last_idx].trim()) else {
        return raw.to_string();
    };
    if close_char != outer_char || close_len < outer_len || !close_info.is_empty() {
        return raw.to_string();
    }

    // 追踪围栏嵌套深度：防止将两段独立代码块的首尾误判为包裹全文的同一对最外层围栏，
    // 同时正确支持外层 ```gitcommit 内嵌 ```rust ... ``` 子代码块。
    let mut depth: usize = 1;
    for line in &lines[(first_idx + 1)..last_idx] {
        let Some((ch, len, info)) = parse_fence_line(line.trim()) else {
            continue;
        };
        if ch == outer_char && len >= outer_len {
            if info.is_empty() {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return raw.to_string();
                }
            } else {
                depth += 1;
            }
        }
    }

    if depth != 1 {
        return raw.to_string();
    }

    lines[(first_idx + 1)..last_idx].join("\n")
}

/// 将模型生成的原始 Commit Message 解析为 `subject` 与 `body`（与前端 `composer-draft` 逐字符一致）
///
/// 规则：
/// - 先经 `strip_outer_commit_fence` 处理并规范化 `\r\n` / `\r` 为 `\n` 切行；
/// - 取首条非空白行经 `trim` 作为 `subject`；
/// - 若 `subject` 之后全为空白行则 `body = ""`；
/// - 否则仅当紧随 `subject` 的首行 `rest[0]` 为空白行时消费这唯一 1 行作为约定分隔符，
///   完整保留正文首尾空行及内部全部换行结构。
pub fn parse_commit_message(raw: &str) -> AiParsedCommitMessage {
    let stripped = strip_outer_commit_fence(raw);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let Some(subject_idx) = lines.iter().position(|line| !line.trim().is_empty()) else {
        return AiParsedCommitMessage {
            subject: String::new(),
            body: String::new(),
        };
    };

    let subject = lines[subject_idx].trim().to_string();
    let rest = &lines[(subject_idx + 1)..];
    if rest.iter().all(|line| line.trim().is_empty()) {
        return AiParsedCommitMessage {
            subject,
            body: String::new(),
        };
    }

    let body_lines = if rest[0].trim().is_empty() {
        &rest[1..]
    } else {
        rest
    };

    AiParsedCommitMessage {
        subject,
        body: body_lines.join("\n"),
    }
}

/// 跨 UTF-8 多字节与 WHATWG SSE 标准事件边界的增量 OpenAI SSE 解码器
///
/// 严格遵守 WHATWG SSE 规范：
/// - 统一支持 `\r\n`、`\n` 与独立 `\r` 行结束符（跨分片拆分 `\r` / `\n` 同样安全）；
/// - 缓存当前事件的 `event` 与全部 `data` 行，仅在收到空行时才派发事件（禁止提前消费 `data`）；
/// - 强制限制单行缓冲（256 KiB）与单事件缓冲（512 KiB），超限立即返回受控错误。
#[derive(Debug, Default)]
pub struct SseIncrementalDecoder {
    utf8_pending: Vec<u8>,
    line_buffer: String,
    bom_checked: bool,
    skip_next_lf: bool,
    current_event_type: Option<String>,
    event_data_lines: Vec<String>,
    current_event_bytes: usize,
    done: bool,
}

impl SseIncrementalDecoder {
    /// 创建新的增量 SSE 解码器
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回流是否已收到 `[DONE]` 结束标记
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// 喂入任意分片的原始字节，按 UTF-8 与 WHATWG SSE 空行事件边界增量产出 OpenAI `delta.content` 片段
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Result<Vec<String>, AppError> {
        if self.done || bytes.is_empty() {
            return Ok(Vec::new());
        }

        self.utf8_pending.extend_from_slice(bytes);
        let mut emitted = Vec::new();
        self.drain_valid_utf8_prefix(&mut emitted)?;
        Ok(emitted)
    }

    /// 结束流并校验不存在截断 UTF-8、未完成行或未以空行结束的半截事件
    pub fn finish(&mut self) -> Result<Vec<String>, AppError> {
        if self.done {
            self.clear_buffers();
            return Ok(Vec::new());
        }

        if !self.utf8_pending.is_empty() {
            self.clear_buffers();
            return Err(AppError::serialization_error(
                "SSE 流结束时存在不完整的 UTF-8 多字节序列",
            ));
        }

        if !self.line_buffer.is_empty() {
            let tail = std::mem::take(&mut self.line_buffer);
            // 容忍流末独立注释行，或未补尾换行的唯一 `data: [DONE]` 结束标记
            if tail.starts_with(':') && self.event_data_lines.is_empty() {
                self.current_event_type = None;
                self.current_event_bytes = 0;
                return Ok(Vec::new());
            }
            if let Some(rest) = tail.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest).trim();
                let is_error_event = self
                    .current_event_type
                    .as_deref()
                    .is_some_and(|et| et.eq_ignore_ascii_case("error"));
                if value == "[DONE]" && self.event_data_lines.is_empty() && !is_error_event {
                    self.done = true;
                    self.clear_buffers();
                    return Ok(Vec::new());
                }
            }
            self.clear_buffers();
            return Err(AppError::io_error("SSE 流在未完成的行尾意外结束"));
        }

        if !self.event_data_lines.is_empty() {
            let is_error_event = self
                .current_event_type
                .as_deref()
                .is_some_and(|et| et.eq_ignore_ascii_case("error"));
            if self.event_data_lines.len() == 1
                && self.event_data_lines[0].trim() == "[DONE]"
                && !is_error_event
            {
                self.done = true;
                self.clear_buffers();
                return Ok(Vec::new());
            }
            self.clear_buffers();
            if is_error_event {
                return Err(AppError::io_error("AI 服务流内返回未闭合的错误事件"));
            }
            return Err(AppError::io_error("SSE 流在事件未以空行结束前意外断开"));
        }

        self.current_event_type = None;
        self.current_event_bytes = 0;
        Ok(Vec::new())
    }

    fn clear_buffers(&mut self) {
        self.utf8_pending.clear();
        self.line_buffer.clear();
        self.event_data_lines.clear();
        self.current_event_type = None;
        self.current_event_bytes = 0;
    }

    fn drain_valid_utf8_prefix(&mut self, emitted: &mut Vec<String>) -> Result<(), AppError> {
        match std::str::from_utf8(&self.utf8_pending) {
            Ok(valid) => {
                let owned = valid.to_string();
                self.utf8_pending.clear();
                self.process_decoded_str(&owned, emitted)
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    let owned = std::str::from_utf8(&self.utf8_pending[..valid_up_to])
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    self.utf8_pending.drain(..valid_up_to);
                    self.process_decoded_str(&owned, emitted)?;
                }
                if err.error_len().is_none() {
                    // 末尾是不完整的多字节 UTF-8 序列，等待下一分片补齐
                    return Ok(());
                }
                self.clear_buffers();
                Err(AppError::serialization_error(
                    "SSE 流包含非法 UTF-8 字节序列",
                ))
            }
        }
    }

    fn process_decoded_str(
        &mut self,
        text: &str,
        emitted: &mut Vec<String>,
    ) -> Result<(), AppError> {
        if self.done || text.is_empty() {
            return Ok(());
        }
        let content = if !self.bom_checked {
            self.bom_checked = true;
            text.strip_prefix('\u{FEFF}').unwrap_or(text)
        } else {
            text
        };

        let bytes = content.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            if self.done {
                self.clear_buffers();
                return Ok(());
            }

            if self.skip_next_lf {
                self.skip_next_lf = false;
                if bytes[cursor] == b'\n' {
                    cursor += 1;
                    continue;
                }
            }

            // CR / LF 均为单字节 ASCII，必然位于合法 UTF-8 字符边界
            let mut rel_end = 0usize;
            while cursor + rel_end < bytes.len()
                && bytes[cursor + rel_end] != b'\n'
                && bytes[cursor + rel_end] != b'\r'
            {
                rel_end += 1;
            }

            if rel_end > 0 {
                let segment = &content[cursor..cursor + rel_end];
                if self.line_buffer.len().saturating_add(segment.len()) > MAX_SSE_LINE_BYTES {
                    self.clear_buffers();
                    return Err(AppError::io_error(format!(
                        "SSE 单行缓冲超过上限（{MAX_SSE_LINE_BYTES} 字节）"
                    )));
                }
                self.line_buffer.push_str(segment);
                cursor += rel_end;
            }

            if cursor < bytes.len() {
                let delim = bytes[cursor];
                cursor += 1;
                if delim == b'\r' {
                    self.skip_next_lf = true;
                }
                let line = std::mem::take(&mut self.line_buffer);
                self.process_line(&line, emitted)?;
            }
        }
        Ok(())
    }

    fn process_line(&mut self, line: &str, emitted: &mut Vec<String>) -> Result<(), AppError> {
        if self.done {
            return Ok(());
        }

        if line.is_empty() {
            return self.dispatch_event(emitted);
        }

        // SSE 规范：以 ':' 开头的行为注释/心跳行，直接忽略
        if line.starts_with(':') {
            return Ok(());
        }

        let (field, raw_value) = match line.split_once(':') {
            Some((name, val)) => (name, val.strip_prefix(' ').unwrap_or(val)),
            None => (line, ""),
        };

        match field {
            "event" => {
                let event_name = raw_value.trim().to_string();
                let prev_len = self.current_event_type.as_ref().map_or(0, String::len);
                let next_bytes = self
                    .current_event_bytes
                    .saturating_sub(prev_len)
                    .saturating_add(event_name.len());
                if next_bytes > MAX_SSE_EVENT_BYTES {
                    self.clear_buffers();
                    return Err(AppError::io_error(format!(
                        "SSE 单事件缓冲超过上限（{MAX_SSE_EVENT_BYTES} 字节）"
                    )));
                }
                self.current_event_bytes = next_bytes;
                self.current_event_type = Some(event_name);
            }
            "data" => {
                let sep_len = usize::from(!self.event_data_lines.is_empty());
                let next_bytes = self
                    .current_event_bytes
                    .saturating_add(sep_len)
                    .saturating_add(raw_value.len());
                if next_bytes > MAX_SSE_EVENT_BYTES {
                    self.clear_buffers();
                    return Err(AppError::io_error(format!(
                        "SSE 单事件缓冲超过上限（{MAX_SSE_EVENT_BYTES} 字节）"
                    )));
                }
                self.current_event_bytes = next_bytes;
                self.event_data_lines.push(raw_value.to_string());
            }
            // 按 WHATWG SSE 规范忽略 id、retry 及未知字段
            _ => {}
        }

        Ok(())
    }

    fn dispatch_event(&mut self, emitted: &mut Vec<String>) -> Result<(), AppError> {
        let event_type = self.current_event_type.take();
        self.current_event_bytes = 0;
        if self.event_data_lines.is_empty() {
            return Ok(());
        }
        let joined = self.event_data_lines.join("\n");
        self.event_data_lines.clear();

        let is_error_event = event_type
            .as_deref()
            .is_some_and(|et| et.eq_ignore_ascii_case("error"));
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            if is_error_event {
                return Err(AppError::io_error("AI 服务流内返回错误事件"));
            }
            return Ok(());
        }
        if trimmed == "[DONE]" {
            if is_error_event {
                return Err(AppError::io_error("AI 服务流内返回错误事件: [DONE]"));
            }
            self.done = true;
            return Ok(());
        }

        if is_error_event {
            let detail = serde_json::from_str::<serde_json::Value>(trimmed)
                .ok()
                .and_then(|val| {
                    val.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                        .or_else(|| val.get("message").and_then(|m| m.as_str()))
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| "未提供错误详情".to_string());
            return Err(AppError::io_error(format!(
                "AI 服务流内返回错误事件: {detail}"
            )));
        }

        let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
            AppError::serialization_error(format!("解析 OpenAI SSE JSON 负载失败: {err}"))
        })?;
        if let Some(delta) = extract_openai_delta_from_value(&value, event_type.as_deref())? {
            emitted.push(delta);
        }
        Ok(())
    }
}

fn extract_openai_delta_from_value(
    value: &serde_json::Value,
    event_type: Option<&str>,
) -> Result<Option<String>, AppError> {
    if let Some(err_obj) = value.get("error").filter(|v| !v.is_null()) {
        let detail = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| err_obj.to_string());
        return Err(AppError::io_error(format!("AI 服务流内返回错误: {detail}")));
    }

    if event_type.is_some_and(|et| et.eq_ignore_ascii_case("error")) {
        let detail = value
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| value.to_string());
        return Err(AppError::io_error(format!(
            "AI 服务流内返回错误事件: {detail}"
        )));
    }

    let content = value
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|choice| {
            choice
                .get("delta")
                .and_then(|d| d.get("content"))
                .or_else(|| choice.get("message").and_then(|m| m.get("content")))
        })
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Ok(content)
}
