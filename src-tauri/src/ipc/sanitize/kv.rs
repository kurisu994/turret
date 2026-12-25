use super::headers::{
    consume_full_line_header_value, consume_sensitive_http_header_value,
    detect_enclosing_delimiter, is_auth_scheme_prefix, is_colon_header_or_label_at,
    is_kv_assignment_token, is_multi_param_auth_scheme, is_spaced_kv_assignment_at,
    match_redacted_placeholder, scan_header_quoted_token, EnclosingBoundary,
};
use super::keys::{
    is_authorization_header_key, is_full_line_sensitive_header_key, is_key_ident_byte,
    is_sensitive_http_header_key, is_sensitive_key_name,
};

fn match_secret_key(bytes: &[u8], idx: usize) -> Option<(&[u8], usize, bool)> {
    // 1. 匹配转义引号键（如日志或嵌套 JSON 中的 \"token\" / \"OPENAI_API_KEY\"）
    if bytes[idx..].starts_with(b"\\\"") {
        let key_start = idx + 2;
        let mut key_end = key_start;
        while key_end < bytes.len() && is_key_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        if key_end > key_start
            && bytes[key_end..].starts_with(b"\\\"")
            && is_sensitive_key_name(&bytes[key_start..key_end])
        {
            return Some((&bytes[key_start..key_end], key_end + 2, true));
        }
        return None;
    }

    // 2. 匹配标准单/双引号键（如 JSON 中的 "apiKey"、"X-API-Key" 或 'secret'）
    if matches!(bytes[idx], b'"' | b'\'') && (idx == 0 || bytes[idx - 1] != b'\\') {
        let quote = bytes[idx];
        let key_start = idx + 1;
        let mut key_end = key_start;
        while key_end < bytes.len() && is_key_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        if key_end > key_start
            && key_end < bytes.len()
            && bytes[key_end] == quote
            && is_sensitive_key_name(&bytes[key_start..key_end])
        {
            return Some((&bytes[key_start..key_end], key_end + 1, true));
        }
        return None;
    }

    // 3. 匹配无引号完整键名（支持 OPENAI_API_KEY=..., GITHUB_TOKEN=..., X-Auth-Token: ... 等）
    if bytes[idx].is_ascii_alphanumeric() && (idx == 0 || !is_key_ident_byte(bytes[idx - 1])) {
        let mut key_end = idx;
        while key_end < bytes.len() && is_key_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        let key_slice = &bytes[idx..key_end];
        if is_sensitive_key_name(key_slice) {
            return Some((key_slice, key_end, false));
        }
    }

    None
}

fn is_unquoted_value_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(byte, b'&' | b';' | b',' | b'}' | b']' | b')' | b'"' | b'\'')
}

pub(super) fn redact_kv_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] < 0x80 {
            if let Some((key, after_key, was_quoted)) = match_secret_key(bytes, idx) {
                let mut sep_idx = after_key;
                while sep_idx < bytes.len() && matches!(bytes[sep_idx], b' ' | b'\t') {
                    sep_idx += 1;
                }

                if sep_idx < bytes.len() && matches!(bytes[sep_idx], b'=' | b':') {
                    let mut val_start = sep_idx + 1;
                    while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
                        val_start += 1;
                    }

                    if val_start < bytes.len() && !matches!(bytes[val_start], b'\r' | b'\n') {
                        let is_header_colon = !was_quoted && bytes[sep_idx] == b':';

                        // 情况 0：整行整值脱敏的标准敏感 HTTP 头（Authorization / Proxy-Authorization / Cookie / Set-Cookie）
                        if is_header_colon && is_full_line_sensitive_header_key(key) {
                            let enclosing_close = detect_enclosing_delimiter(bytes, idx);
                            let val_end =
                                consume_full_line_header_value(bytes, val_start, enclosing_close);
                            if val_end > val_start {
                                if match_redacted_placeholder(bytes, val_start)
                                    .is_some_and(|ph_len| val_end == val_start + ph_len)
                                {
                                    out.push_str(&input[idx..val_end]);
                                    idx = val_end;
                                    continue;
                                }
                                out.push_str(&input[idx..val_start]);
                                out.push_str("[REDACTED]");
                                idx = val_end;
                                continue;
                            }
                        }

                        // 情况 A：转义双引号包裹的值 \"...\"
                        if bytes[val_start..].starts_with(b"\\\"") {
                            let mut scan = val_start + 2;
                            let mut closed = false;
                            while scan < bytes.len() {
                                if matches!(bytes[scan], b'\n' | b'\r') {
                                    break;
                                }
                                if bytes[scan..].starts_with(b"\\\"") {
                                    scan += 2;
                                    closed = true;
                                    break;
                                }
                                if bytes[scan] == b'\\'
                                    && scan + 1 < bytes.len()
                                    && bytes[scan + 1] < 0x80
                                {
                                    scan += 2;
                                } else {
                                    scan += 1;
                                }
                            }
                            out.push_str(&input[idx..val_start]);
                            out.push_str("\\\"[REDACTED]");
                            if closed {
                                out.push_str("\\\"");
                            }
                            idx = scan;
                            continue;
                        }

                        // 情况 B：普通单/双引号包裹的值 "..." 或 '...'
                        if matches!(bytes[val_start], b'"' | b'\'') {
                            let quote = bytes[val_start];
                            let mut scan = val_start + 1;
                            let mut closed = false;
                            while scan < bytes.len() {
                                if matches!(bytes[scan], b'\n' | b'\r') {
                                    break;
                                }
                                if bytes[scan] == b'\\'
                                    && scan + 1 < bytes.len()
                                    && bytes[scan + 1] < 0x80
                                {
                                    scan += 2;
                                } else if bytes[scan] == quote {
                                    scan += 1;
                                    closed = true;
                                    break;
                                } else {
                                    scan += 1;
                                }
                            }
                            out.push_str(&input[idx..val_start]);
                            out.push(quote as char);
                            out.push_str("[REDACTED]");
                            if closed {
                                out.push(quote as char);
                            }
                            idx = scan;
                            continue;
                        }

                        // 情况 B1：敏感连字符 / X-* HTTP 头（X-Auth-Token / X-Api-Key / X-Access-Token / *-Token / *-Auth* / *-Key / *-Secret* / *-Credential* / *-Password*）
                        // 在冒号后整值脱敏（含 SharedKey demo:YWJjZA== 等含冒号多词元值与多参数认证头，同时捕获占位符后的残余凭据）
                        if is_header_colon && is_sensitive_http_header_key(key) {
                            let enclosing_close = detect_enclosing_delimiter(bytes, idx);
                            let val_end = consume_sensitive_http_header_value(
                                bytes,
                                val_start,
                                enclosing_close,
                            );
                            if val_end > val_start {
                                if match_redacted_placeholder(bytes, val_start)
                                    .is_some_and(|ph_len| val_end == val_start + ph_len)
                                {
                                    out.push_str(&input[idx..val_end]);
                                    idx = val_end;
                                    continue;
                                }
                                out.push_str(&input[idx..val_start]);
                                out.push_str("[REDACTED]");
                                idx = val_end;
                                continue;
                            }
                        }

                        // 情况 B2：非 HTTP 头键值识别已有完整脱敏占位符（[REDACTED] / [REDACTED_TOKEN] / [REDACTED_KEY]），确保重复脱敏严格幂等
                        if let Some(ph_len) = match_redacted_placeholder(bytes, val_start) {
                            out.push_str(&input[idx..val_start + ph_len]);
                            idx = val_start + ph_len;
                            continue;
                        }

                        // 情况 C：非 HTTP 头无引号值（支持 `=` 赋值场景的认证方案 + 含冒号/Base64 凭据与多参数方案）
                        let mut val_end = val_start;
                        while val_end < bytes.len() && !is_unquoted_value_delimiter(bytes[val_end])
                        {
                            val_end += 1;
                        }
                        if val_end > val_start {
                            let first_tok = &bytes[val_start..val_end];
                            let is_auth_key = is_authorization_header_key(key);
                            let is_multi_param = is_multi_param_auth_scheme(first_tok);
                            let is_scheme_prefix = is_auth_scheme_prefix(first_tok);

                            if is_auth_key && is_multi_param {
                                let enclosing = detect_enclosing_delimiter(bytes, idx);
                                val_end =
                                    consume_full_line_header_value(bytes, val_start, enclosing);
                            } else if is_auth_key || is_scheme_prefix {
                                let mut next = val_end;
                                while next < bytes.len() && matches!(bytes[next], b' ' | b'\t') {
                                    next += 1;
                                }
                                if next > val_end
                                    && next < bytes.len()
                                    && !matches!(bytes[next], b'\r' | b'\n')
                                {
                                    let enclosing = detect_enclosing_delimiter(bytes, idx);
                                    if let Some(ph_len) = match_redacted_placeholder(bytes, next) {
                                        val_end = next + ph_len;
                                    } else if matches!(bytes[next], b'"' | b'\'') {
                                        let hits_enclosing =
                                            enclosing == EnclosingBoundary::Byte(bytes[next]);
                                        let looks_like_closing = next + 1 >= bytes.len()
                                            || matches!(
                                                bytes[next + 1],
                                                b',' | b'}'
                                                    | b']'
                                                    | b')'
                                                    | b'\r'
                                                    | b'\n'
                                                    | b' '
                                                    | b'\t'
                                            );
                                        if !hits_enclosing && !looks_like_closing {
                                            val_end = scan_header_quoted_token(bytes, next);
                                        }
                                    } else if !is_colon_header_or_label_at(bytes, next)
                                        && !is_spaced_kv_assignment_at(bytes, next)
                                    {
                                        let mut second_end = next;
                                        while second_end < bytes.len()
                                            && !is_unquoted_value_delimiter(bytes[second_end])
                                        {
                                            second_end += 1;
                                        }
                                        let second_tok = &bytes[next..second_end];
                                        if second_end > next && !is_kv_assignment_token(second_tok)
                                        {
                                            val_end = second_end;
                                        }
                                    }
                                }
                            }
                        }

                        if val_end > val_start {
                            out.push_str(&input[idx..val_start]);
                            out.push_str("[REDACTED]");
                            idx = val_end;
                            continue;
                        }
                    }
                }
            }
        }

        let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}
