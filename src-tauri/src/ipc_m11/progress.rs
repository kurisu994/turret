use super::*;

/// 解析 `git clone --progress` stderr 单条进度行的结构化输出
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCloneProgress {
    pub phase: ClonePhase,
    pub percent: Option<u8>,
    pub received: Option<u64>,
    pub total: Option<u64>,
    pub message: Option<String>,
}

/// 生产级跨块分片 `git clone --progress` stderr 增量流式进度累积器
///
/// 同时支持任意字符边界切片（`push_chunk`）与任意 UTF-8 原始字节边界切片（`push_bytes`），
/// 正确重组跨块 `\r` 覆盖更新与 `\n` 换行帧，并在 `finish` 时刷新末尾残余缓冲。
#[derive(Debug, Clone, Default)]
pub struct CloneProgressStreamAccumulator {
    pending_bytes: Vec<u8>,
}

impl CloneProgressStreamAccumulator {
    /// 创建空的流式进度累积器
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一段任意字符边界切分的 stderr 文本块，解析并输出全部已完成分段的进度条目
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<ParsedCloneProgress> {
        self.push_bytes(chunk.as_bytes())
    }

    /// 喂入一段任意字节边界（含多字节 UTF-8 字符内部截断）的 stderr 字节块，
    /// 仅在遇到完整 `\r` 或 `\n` 分隔符后解码并解析已完成分段，未完成字节保留至后续分块重组
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<ParsedCloneProgress> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.pending_bytes.extend_from_slice(bytes);

        // UTF-8 多字节序列永远不会包含 ASCII 0x0D('\r') 或 0x0A('\n')，可直接按字节安全定界
        let Some(last_sep_idx) = self
            .pending_bytes
            .iter()
            .rposition(|&b| b == b'\r' || b == b'\n')
        else {
            return Vec::new();
        };

        let ready_bytes: Vec<u8> = self.pending_bytes.drain(..=last_sep_idx).collect();
        let ready_text = String::from_utf8_lossy(&ready_bytes);
        parse_git_clone_progress_chunk(&ready_text)
    }

    /// 刷新流末尾残余缓冲并解析最后一段进度文本（重复调用幂等返回空列表）
    pub fn finish(&mut self) -> Vec<ParsedCloneProgress> {
        if self.pending_bytes.is_empty() {
            return Vec::new();
        }
        let tail_bytes = std::mem::take(&mut self.pending_bytes);
        let tail_text = String::from_utf8_lossy(&tail_bytes);
        parse_git_clone_progress_chunk(&tail_text)
    }
}

/// 剥离终端行内 ANSI CSI 控制序列（如 `\x1b[K` 清除行尾），避免干扰进度前缀匹配
fn strip_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for next_ch in chars.by_ref() {
                if ('@'..='~').contains(&next_ch) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// 大小写不敏感匹配行首前缀并返回剩余子串
fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() || !input.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = input.split_at(prefix.len());
    if head.eq_ignore_ascii_case(prefix) {
        Some(tail)
    } else {
        None
    }
}

/// 严格解析纯无符号十进制整数并要求不超过 JS 安全整数上界 `MAX_JS_SAFE_INT`
fn parse_strict_js_safe_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&v| v <= MAX_JS_SAFE_INT)
}

/// 严格解析 `(received/total)` 之前的 `<0..=100>%` 百分比字段：
/// - 必须为完整无符号十进制整数（检查数字前界，拒绝 `-1%`、`+10%`、`12.5%`、`abc50%`、`101%` 等）；
/// - 无 `%` 且前面为空白时返回 `Ok(None)`；含非法前缀或越界百分比时返回 `Err(())`。
fn parse_strict_percent_before_paren(before_paren: &str) -> Result<Option<u8>, ()> {
    let Some(pct_idx) = before_paren.find('%') else {
        if before_paren.trim().is_empty() {
            return Ok(None);
        }
        return Err(());
    };

    // `%` 之后到 `(` 之间只允许空白，拒绝多 `%` 或夹杂尾缀
    if !before_paren[pct_idx + 1..].trim().is_empty() {
        return Err(());
    }

    // 校验数字前界：去除前后空白后整体必须全为 ASCII 数字，杜绝 `-1%`、`+1%`、`12.5%`、`foo50%`
    let token = before_paren[..pct_idx].trim();
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }

    let val = token.parse::<u8>().map_err(|_| ())?;
    if val > 100 {
        return Err(());
    }
    Ok(Some(val))
}

/// 从 `git clone --progress` 的阶段内容区严格提取 `(percent, received, total)`：
/// - 若包含 `(received/total)`：严格要求 `total > 0`、`received <= total`、均不超过 `MAX_JS_SAFE_INT`，
///   且前置百分比必须满足 `0..=100` 无符号完整整数约束；违背任一规则返回 `None` 拒绝整行；
/// - 若无 `(received/total)`：禁止出现 `%`（未知总量绝不伪造百分比），支持未知总量无符号安全计数或纯状态文本（如 `done.`）。
fn parse_clone_progress_metrics(rest: &str) -> Option<(Option<u8>, Option<u64>, Option<u64>)> {
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return Some((None, None, None));
    }

    // 1. 若存在括号对，优先严格校验 `(received/total)` 计数对与前置百分比
    if let Some(open_idx) = trimmed.find('(') {
        let rel_close = trimmed[open_idx + 1..].find(')')?;
        let inside = &trimmed[open_idx + 1..open_idx + 1 + rel_close];
        if let Some((raw_r, raw_t)) = inside.split_once('/') {
            let r = parse_strict_js_safe_u64(raw_r.trim())?;
            let t = parse_strict_js_safe_u64(raw_t.trim())?;
            if t == 0 || r > t {
                return None;
            }
            let percent = parse_strict_percent_before_paren(&trimmed[..open_idx]).ok()?;
            return Some((percent, Some(r), Some(t)));
        }
        // 非 `(r/t)` 括号但前置含 `%` 时视为未知总量伪造百分比，直接拒绝
        if trimmed[..open_idx].contains('%') {
            return None;
        }
    }

    // 2. 无 `(received/total)` 时绝不允许出现 `%`（拒绝未知总量伪造百分比与非法负百分比）
    if trimmed.contains('%') {
        return None;
    }

    // 3. 拒绝以 `+` / `-` 开头的带符号数值行
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return None;
    }

    // 4. 检查前缀起始处是否为未知总量的合法无符号安全整数计数
    let digit_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    if digit_end > 0 {
        let after_digits = &trimmed[digit_end..];
        let valid_boundary = after_digits.is_empty()
            || after_digits
                .starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ';'));
        if !valid_boundary {
            return None;
        }
        let count = parse_strict_js_safe_u64(&trimmed[..digit_end])?;
        return Some((None, Some(count), None));
    }

    Some((None, None, None))
}

/// 解析由 `\r` / `\n` 分隔的 `git clone --progress` stderr 文本块为结构化阶段进度列表
///
/// 支持 `Cloning into`、`Enumerating objects`、`Counting objects`、`Compressing objects`、
/// `Receiving objects`、`Unpacking objects`（映射至 `ClonePhase::Receiving`）、
/// `Resolving deltas`、`Checking out files`、`Updating files` 与
/// `Checking connectivity`；遇到无百分比的未知总量行时绝不伪造百分比（返回 `percent: None`）；
/// 遇到非法百分比前缀（如 `-1% (1/100)`）、`total == 0`（如 `100% (0/0)`）、`received > total`
/// 或越界整数时严格拒绝并丢弃该畸形行。
pub fn parse_git_clone_progress_chunk(chunk: &str) -> Vec<ParsedCloneProgress> {
    let mut parsed = Vec::new();

    for raw_segment in chunk.split(['\r', '\n']) {
        let cleaned = strip_ansi_csi(raw_segment);
        let line = cleaned.trim();
        if line.is_empty() {
            continue;
        }

        // 剥离可选 `remote:` 前缀
        let body = strip_ascii_prefix_ignore_case(line, "remote:")
            .map(str::trim_start)
            .unwrap_or(line);
        if body.is_empty() {
            continue;
        }

        let sanitized_msg = Some(sanitize_diagnostic(line));

        if strip_ascii_prefix_ignore_case(body, "cloning into ").is_some() {
            parsed.push(ParsedCloneProgress {
                phase: ClonePhase::Preparing,
                percent: None,
                received: None,
                total: None,
                message: sanitized_msg,
            });
            continue;
        }

        let phase_and_rest = [
            ("enumerating objects:", ClonePhase::Enumerating),
            ("counting objects:", ClonePhase::Counting),
            ("compressing objects:", ClonePhase::Compressing),
            ("receiving objects:", ClonePhase::Receiving),
            ("unpacking objects:", ClonePhase::Receiving),
            ("resolving deltas:", ClonePhase::Resolving),
            ("checking out files:", ClonePhase::CheckingOut),
            ("updating files:", ClonePhase::CheckingOut),
            ("checking connectivity:", ClonePhase::Verifying),
        ]
        .into_iter()
        .find_map(|(prefix, phase)| {
            strip_ascii_prefix_ignore_case(body, prefix).map(|rest| (phase, rest))
        });

        if let Some((phase, rest)) = phase_and_rest {
            if let Some((percent, received, total)) = parse_clone_progress_metrics(rest) {
                parsed.push(ParsedCloneProgress {
                    phase,
                    percent,
                    received,
                    total,
                    message: sanitized_msg,
                });
            }
        }
    }

    parsed
}
