use super::keys::{is_key_ident_byte, is_word_boundary_before};

/// 识别起始位置处的完整脱敏占位符，保证重复调用 `sanitize_diagnostic` 严格幂等且绝不残留多余 `]`
pub(super) fn match_redacted_placeholder(bytes: &[u8], start: usize) -> Option<usize> {
    const PLACEHOLDERS: &[&[u8]] = &[b"[REDACTED_TOKEN]", b"[REDACTED_KEY]", b"[REDACTED]"];
    for &placeholder in PLACEHOLDERS {
        if bytes[start..].starts_with(placeholder) {
            return Some(placeholder.len());
        }
    }
    None
}

/// 判定认证方案是否为多参数形式（如 `Digest` / `AWS4-HMAC-SHA256` / `OAuth` / `Hawk` 等），需整值脱敏至行尾
pub(super) fn is_multi_param_auth_scheme(tok: &[u8]) -> bool {
    tok.eq_ignore_ascii_case(b"digest")
        || tok.eq_ignore_ascii_case(b"aws4-hmac-sha256")
        || tok.eq_ignore_ascii_case(b"oauth")
        || tok.eq_ignore_ascii_case(b"signature")
        || tok.eq_ignore_ascii_case(b"hoba")
        || tok.eq_ignore_ascii_case(b"mutual")
        || tok.eq_ignore_ascii_case(b"negotiate")
        || tok.eq_ignore_ascii_case(b"ntlm")
        || tok.eq_ignore_ascii_case(b"scram-sha-1")
        || tok.eq_ignore_ascii_case(b"scram-sha-256")
        || tok.eq_ignore_ascii_case(b"vapid")
        || tok.eq_ignore_ascii_case(b"hawk")
}

/// 判定认证头首词是否为常见方案前缀（支持后续 Base64 末尾 `=`/`==` 填充凭据）
pub(super) fn is_auth_scheme_prefix(tok: &[u8]) -> bool {
    tok.eq_ignore_ascii_case(b"token")
        || tok.eq_ignore_ascii_case(b"apikey")
        || tok.eq_ignore_ascii_case(b"api-key")
        || tok.eq_ignore_ascii_case(b"key")
        || tok.eq_ignore_ascii_case(b"bearer")
        || tok.eq_ignore_ascii_case(b"basic")
        || tok.eq_ignore_ascii_case(b"ssws")
        || tok.eq_ignore_ascii_case(b"bot")
        || tok.eq_ignore_ascii_case(b"mac")
        || tok.eq_ignore_ascii_case(b"dpop")
        || tok.eq_ignore_ascii_case(b"hmac")
        || tok.eq_ignore_ascii_case(b"sharedkey")
        || tok.eq_ignore_ascii_case(b"sharedkeylite")
        || tok.eq_ignore_ascii_case(b"session")
        || tok.eq_ignore_ascii_case(b"pat")
}

/// 判断无引号词元是否形如独立的 `key=value` 赋值（要求 `=` 左侧为合法标识符且右侧非纯 Base64 `=` 填充，
/// 避免将 `SharedKey demo:YWJjZA==` 或含冒号凭据 `acct:sig=abc` 误判为独立赋值）
pub(super) fn is_kv_assignment_token(tok: &[u8]) -> bool {
    let Some(eq_pos) = tok.iter().position(|&b| b == b'=') else {
        return false;
    };
    if eq_pos == 0 {
        return false;
    }
    let before_eq = &tok[..eq_pos];
    if !before_eq[0].is_ascii_alphabetic() || !before_eq.iter().all(|&b| is_key_ident_byte(b)) {
        return false;
    }
    let after_eq = &tok[eq_pos + 1..];
    !after_eq.is_empty() && !after_eq.iter().all(|&b| b == b'=')
}

/// 判定 `bytes[start..]` 是否起始一个新的 `<Ident>:` 头名或标签（冒号位于标识符末尾且后接空白与值，
/// 与凭据内部冒号如 `demo:YWJjZA==` 明确区分）
pub(super) fn is_colon_header_or_label_at(bytes: &[u8], start: usize) -> bool {
    if start >= bytes.len() || !bytes[start].is_ascii_alphabetic() {
        return false;
    }
    let mut end = start;
    while end < bytes.len() && is_key_ident_byte(bytes[end]) {
        end += 1;
    }
    if end == start || end >= bytes.len() || bytes[end] != b':' {
        return false;
    }
    let mut after_colon = end + 1;
    let mut saw_ws = false;
    while after_colon < bytes.len() && matches!(bytes[after_colon], b' ' | b'\t') {
        saw_ws = true;
        after_colon += 1;
    }
    saw_ws && after_colon < bytes.len() && !matches!(bytes[after_colon], b'\r' | b'\n')
}

/// 判定 `bytes[start..]` 是否起始一个带空格的独立赋值 `ident = value`（如 `tokenizer = safe_word`）
pub(super) fn is_spaced_kv_assignment_at(bytes: &[u8], start: usize) -> bool {
    if start >= bytes.len() || !bytes[start].is_ascii_alphabetic() {
        return false;
    }
    let mut end = start;
    while end < bytes.len() && is_key_ident_byte(bytes[end]) {
        end += 1;
    }
    if end == start || end >= bytes.len() || !matches!(bytes[end], b' ' | b'\t') {
        return false;
    }
    let mut eq = end;
    while eq < bytes.len() && matches!(bytes[eq], b' ' | b'\t') {
        eq += 1;
    }
    if eq >= bytes.len() || bytes[eq] != b'=' {
        return false;
    }
    let mut after_eq = eq + 1;
    while after_eq < bytes.len() && matches!(bytes[after_eq], b' ' | b'\t') {
        after_eq += 1;
    }
    after_eq < bytes.len() && !matches!(bytes[after_eq], b'\r' | b'\n')
}

/// 当前键所处的外层语法边界（防止整值脱敏吞掉外层括号、JSON 引号或转义双引号）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnclosingBoundary {
    None,
    Byte(u8),
    EscapedDoubleQuote,
}

/// 检测当前键起始位置 `idx` 是否处于未闭合括号、外层双/单引号或转义双引号 `\"...\"` 字符串内
pub(super) fn detect_enclosing_delimiter(bytes: &[u8], idx: usize) -> EnclosingBoundary {
    if idx >= 2 && bytes[idx - 2] == b'\\' && bytes[idx - 1] == b'"' {
        return EnclosingBoundary::EscapedDoubleQuote;
    }
    if let Some(prev) = idx.checked_sub(1).map(|i| bytes[i]) {
        match prev {
            b'(' => return EnclosingBoundary::Byte(b')'),
            b'[' => return EnclosingBoundary::Byte(b']'),
            b'{' => return EnclosingBoundary::Byte(b'}'),
            b'"' => return EnclosingBoundary::Byte(b'"'),
            b'\'' if idx < 2 || bytes[idx - 2] != b'\\' => return EnclosingBoundary::Byte(b'\''),
            _ => {}
        }
    }
    let mut line_start = idx;
    while line_start > 0 && !matches!(bytes[line_start - 1], b'\n' | b'\r') {
        line_start -= 1;
    }
    let mut in_double_quote = false;
    let mut in_escaped_double_quote = false;
    let mut scan = line_start;
    while scan < idx {
        if bytes[scan] == b'\\' && scan + 1 < idx && bytes[scan + 1] < 0x80 {
            if !in_double_quote && bytes[scan + 1] == b'"' {
                in_escaped_double_quote = !in_escaped_double_quote;
            }
            scan += 2;
            continue;
        }
        if bytes[scan] == b'"' {
            in_double_quote = !in_double_quote;
        }
        scan += 1;
    }
    if in_double_quote {
        EnclosingBoundary::Byte(b'"')
    } else if in_escaped_double_quote {
        EnclosingBoundary::EscapedDoubleQuote
    } else {
        EnclosingBoundary::None
    }
}

/// 消费整行敏感 HTTP 头（`Authorization`/`Proxy-Authorization`/`Cookie`/`Set-Cookie`）的值区间，尊重外层括号/JSON 引号边界
pub(super) fn consume_full_line_header_value(
    bytes: &[u8],
    val_start: usize,
    enclosing: EnclosingBoundary,
) -> usize {
    let mut scan = val_start;
    while scan < bytes.len() && !matches!(bytes[scan], b'\r' | b'\n') {
        if enclosing == EnclosingBoundary::Byte(b'"')
            && bytes[scan] == b'\\'
            && scan + 1 < bytes.len()
            && bytes[scan + 1] < 0x80
        {
            scan += 2;
            continue;
        }
        if enclosing == EnclosingBoundary::EscapedDoubleQuote && bytes[scan..].starts_with(b"\\\"")
        {
            break;
        }
        if let Some(ph_len) = match_redacted_placeholder(bytes, scan) {
            scan += ph_len;
            continue;
        }
        if let EnclosingBoundary::Byte(close) = enclosing {
            if bytes[scan] == close {
                break;
            }
        }
        scan += 1;
    }
    let stopped_at_boundary = match enclosing {
        EnclosingBoundary::None => false,
        EnclosingBoundary::Byte(close) => scan < bytes.len() && bytes[scan] == close,
        EnclosingBoundary::EscapedDoubleQuote => bytes[scan..].starts_with(b"\\\""),
    };
    if stopped_at_boundary {
        while scan > val_start && matches!(bytes[scan - 1], b' ' | b'\t') {
            scan -= 1;
        }
    }
    scan
}

fn is_header_token_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b';' | b',' | b'}' | b']' | b')' | b'"' | b'\'')
}

/// 扫描敏感 HTTP 头内部带引号词元（仅对 ASCII 转义步进 2 字节，始终保持合法 UTF-8 边界）
pub(super) fn scan_header_quoted_token(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut scan = start + 1;
    while scan < bytes.len() && !matches!(bytes[scan], b'\r' | b'\n') {
        if bytes[scan] == b'\\' && scan + 1 < bytes.len() && bytes[scan + 1] < 0x80 {
            scan += 2;
        } else if bytes[scan] == quote {
            scan += 1;
            break;
        } else {
            scan += 1;
        }
    }
    scan
}

/// 识别 HTTP 认证参数 `key="value"` / `key='value'` 并返回参数结束偏移
fn scan_quoted_auth_param(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || !bytes[start].is_ascii_alphabetic() {
        return None;
    }
    let mut eq = start;
    while eq < bytes.len() && is_key_ident_byte(bytes[eq]) {
        eq += 1;
    }
    if eq == start || eq >= bytes.len() || bytes[eq] != b'=' {
        return None;
    }
    let val_pos = eq + 1;
    if val_pos < bytes.len() && matches!(bytes[val_pos], b'"' | b'\'') {
        Some(scan_header_quoted_token(bytes, val_pos))
    } else {
        None
    }
}

/// 扫描敏感连字符/自定义 HTTP 头冒号后的完整值区间：
/// - 完整消费含冒号/Base64 填充/空格分隔的多词元凭据（如 `SharedKey demo:YWJjZA==`、`CustomScheme acct:tok==`）；
/// - 完整消费多参数认证头（`Digest` / `AWS4-HMAC-SHA256` / 带 `,`/`;` 续段的头参数）及已有占位符后的残余凭据；
/// - 遇到行尾、外层闭合括号/引号、同行新头名/标签或独立非认证 `key=value` 赋值时准确停界。
pub(super) fn consume_sensitive_http_header_value(
    bytes: &[u8],
    val_start: usize,
    enclosing: EnclosingBoundary,
) -> usize {
    let inside_json_str = enclosing == EnclosingBoundary::Byte(b'"');
    let inside_escaped_str = enclosing == EnclosingBoundary::EscapedDoubleQuote;

    let scan_unquoted_token = |start: usize| -> usize {
        let mut end = start;
        while end < bytes.len() {
            if inside_escaped_str && bytes[end..].starts_with(b"\\\"") {
                break;
            }
            if !inside_escaped_str && bytes[end..].starts_with(b"\\\"") {
                end += 2;
                continue;
            }
            if is_header_token_delimiter(bytes[end]) {
                break;
            }
            end += 1;
        }
        end
    };

    let mut val_end = if let Some(ph_len) = match_redacted_placeholder(bytes, val_start) {
        val_start + ph_len
    } else if let Some(q_end) = (!inside_json_str)
        .then(|| scan_quoted_auth_param(bytes, val_start))
        .flatten()
    {
        q_end
    } else {
        scan_unquoted_token(val_start)
    };

    if val_end == val_start {
        return val_start;
    }

    let first_tok = &bytes[val_start..val_end];
    let mut in_param_continuation = is_multi_param_auth_scheme(first_tok);

    loop {
        let mut next = val_end;
        while next < bytes.len() && matches!(bytes[next], b' ' | b'\t') {
            next += 1;
        }
        if next >= bytes.len() || matches!(bytes[next], b'\r' | b'\n' | b')' | b']' | b'}') {
            break;
        }
        if inside_escaped_str && bytes[next..].starts_with(b"\\\"") {
            break;
        }
        if let EnclosingBoundary::Byte(close) = enclosing {
            if bytes[next] == close {
                break;
            }
        }

        // 处理 `,` / `;` 参数续段：后接闭合边界或同行新头名/标签则停界，否则继续消费参数续段
        if matches!(bytes[next], b',' | b';') {
            let mut after_sep = next + 1;
            while after_sep < bytes.len() && matches!(bytes[after_sep], b' ' | b'\t') {
                after_sep += 1;
            }
            let hits_close = match enclosing {
                EnclosingBoundary::None => false,
                EnclosingBoundary::Byte(close) => {
                    after_sep < bytes.len() && bytes[after_sep] == close
                }
                EnclosingBoundary::EscapedDoubleQuote => bytes[after_sep..].starts_with(b"\\\""),
            };
            if after_sep >= bytes.len()
                || matches!(bytes[after_sep], b'\r' | b'\n' | b')' | b']' | b'}')
                || hits_close
                || is_colon_header_or_label_at(bytes, after_sep)
            {
                break;
            }
            in_param_continuation = true;
            val_end = next + 1;
            continue;
        }

        // 处理带引号的续段凭据词元（仅在前有空白或分隔符且非外层闭合引号时消费）
        if matches!(bytes[next], b'"' | b'\'') {
            let preceded_by_ws_or_sep = next > val_end
                || (val_end > val_start && matches!(bytes[val_end - 1], b',' | b';'));
            let looks_like_closing_quote = next + 1 >= bytes.len()
                || matches!(
                    bytes[next + 1],
                    b',' | b'}' | b']' | b')' | b'\r' | b'\n' | b' ' | b'\t'
                );
            if !inside_json_str && preceded_by_ws_or_sep && !looks_like_closing_quote {
                val_end = scan_header_quoted_token(bytes, next);
                continue;
            }
            break;
        }

        // 消费已有完整占位符（例如 `Bearer`/`Basic`/`SharedKey` 预脱敏后的 `[REDACTED]`）
        if let Some(ph_len) = match_redacted_placeholder(bytes, next) {
            val_end = next + ph_len;
            continue;
        }

        // 遇到新的 `<Header-Name>: ` 或 `<label>: ` 则停界（不误判凭据内部冒号 `demo:YWJjZA==`）
        if is_colon_header_or_label_at(bytes, next) {
            break;
        }

        // 非多参数续段内遇到独立的带空格赋值 `ident = value` 则停界
        if !in_param_continuation && is_spaced_kv_assignment_at(bytes, next) {
            break;
        }

        if let Some(q_end) = (!inside_json_str)
            .then(|| scan_quoted_auth_param(bytes, next))
            .flatten()
        {
            val_end = q_end;
            continue;
        }

        let tok_end = scan_unquoted_token(next);
        if tok_end == next {
            break;
        }

        let tok = &bytes[next..tok_end];
        if is_kv_assignment_token(tok) {
            let mut peek_after = tok_end;
            while peek_after < bytes.len() && matches!(bytes[peek_after], b' ' | b'\t') {
                peek_after += 1;
            }
            let followed_by_param_sep =
                peek_after < bytes.len() && matches!(bytes[peek_after], b',' | b';');
            if in_param_continuation || followed_by_param_sep {
                val_end = tok_end;
                continue;
            }
            break;
        }

        val_end = tok_end;
    }

    while val_end > val_start && matches!(bytes[val_end - 1], b',' | b';') {
        val_end -= 1;
    }

    val_end
}

pub(super) fn redact_auth_schemes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        let matched = if is_word_boundary_before(bytes, idx)
            && bytes.len() - idx >= 14
            && bytes[idx..idx + 14].eq_ignore_ascii_case(b"sharedkeylite ")
        {
            Some(("SharedKeyLite", 14usize))
        } else if is_word_boundary_before(bytes, idx)
            && bytes.len() - idx >= 10
            && bytes[idx..idx + 10].eq_ignore_ascii_case(b"sharedkey ")
        {
            Some(("SharedKey", 10usize))
        } else if is_word_boundary_before(bytes, idx)
            && bytes.len() - idx >= 7
            && bytes[idx..idx + 7].eq_ignore_ascii_case(b"bearer ")
        {
            Some(("Bearer", 7usize))
        } else if is_word_boundary_before(bytes, idx)
            && bytes.len() - idx >= 6
            && bytes[idx..idx + 6].eq_ignore_ascii_case(b"basic ")
        {
            Some(("Basic", 6usize))
        } else {
            None
        };

        if let Some((scheme_label, prefix_len)) = matched {
            let mut val_start = idx + prefix_len;
            while val_start < bytes.len() && bytes[val_start] == b' ' {
                val_start += 1;
            }
            if val_start < bytes.len() {
                if let Some(ph_len) = match_redacted_placeholder(bytes, val_start) {
                    out.push_str(scheme_label);
                    out.push_str(" [REDACTED]");
                    idx = val_start + ph_len;
                    continue;
                }
            }
            let mut val_end = val_start;
            while val_end < bytes.len()
                && !bytes[val_end].is_ascii_whitespace()
                && !matches!(
                    bytes[val_end],
                    b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}'
                )
                && !bytes[val_end..].starts_with(b"\\\"")
            {
                val_end += 1;
            }
            if val_end > val_start {
                out.push_str(scheme_label);
                out.push_str(" [REDACTED]");
                idx = val_end;
                continue;
            }
        }

        let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}
