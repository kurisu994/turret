use super::keys::{is_sensitive_url_query_key, percent_decode_ascii_lossy};

fn is_url_userinfo_terminator(byte: u8) -> bool {
    matches!(
        byte,
        b'/' | b'?'
            | b'#'
            | b'"'
            | b'\''
            | b'<'
            | b'>'
            | b' '
            | b'\t'
            | b'\r'
            | b'\n'
            | b')'
            | b']'
            | b'}'
            | b','
    )
}

fn is_url_token_terminator(byte: u8) -> bool {
    matches!(
        byte,
        b'"' | b'\''
            | b'<'
            | b'>'
            | b' '
            | b'\t'
            | b'\r'
            | b'\n'
            | b')'
            | b']'
            | b'}'
            | b','
            | b'('
            | b'['
            | b'{'
    )
}

/// 判定是否为显式本地文件系统路径（不按 SCP `[user@]host:path` 规则解析）
fn is_explicit_local_fs_path(raw: &str) -> bool {
    if raw.starts_with('/')
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with("\\\\")
        || raw.starts_with(".\\")
        || raw.starts_with("..\\")
    {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// 对 URL 的 `?query` / `#fragment` 尾部执行统一敏感查询键脱敏（与列表脱敏共用 `is_sensitive_url_query_key`）
fn redact_url_query_and_fragment(suffix: &str) -> String {
    let mut rebuilt = String::with_capacity(suffix.len() + 16);
    let mut seg_start = 0usize;
    let bytes = suffix.as_bytes();
    while seg_start < bytes.len() {
        if matches!(bytes[seg_start], b'?' | b'#' | b'&' | b';') {
            rebuilt.push(bytes[seg_start] as char);
            seg_start += 1;
            continue;
        }
        let mut seg_end = seg_start;
        while seg_end < bytes.len() && !matches!(bytes[seg_end], b'?' | b'#' | b'&' | b';') {
            seg_end += 1;
        }
        let part = &suffix[seg_start..seg_end];
        if let Some((k, _v)) = part.split_once('=') {
            if is_sensitive_url_query_key(k) {
                rebuilt.push_str(k);
                rebuilt.push_str("=[REDACTED]");
            } else {
                rebuilt.push_str(part);
            }
        } else {
            rebuilt.push_str(part);
        }
        seg_start = seg_end;
    }
    rebuilt
}

/// 对无 `://` 的文本片段中出现的 SCP 嵌入密码（`user:pass@host:path`）及 URL 风格 `?query`/`#fragment` 敏感参数执行脱敏
fn redact_scp_and_query_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        if is_url_token_terminator(bytes[idx]) {
            let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            idx += ch.len_utf8();
            continue;
        }
        let tok_start = idx;
        while idx < bytes.len() && !is_url_token_terminator(bytes[idx]) {
            idx += 1;
        }
        let token = &input[tok_start..idx];
        if token.contains("://") {
            out.push_str(token);
            continue;
        }

        let mut working = token.to_string();

        // 1. 若词元包含 `?` 或 `#`（如无 scheme 路径或 SCP 附带查询串），脱敏其中的敏感查询键
        if let Some(q_pos) = working.find(['?', '#']) {
            let prefix = &working[..q_pos];
            let suffix = &working[q_pos..];
            let redacted_suffix = redact_url_query_and_fragment(suffix);
            if redacted_suffix != suffix {
                working = format!("{prefix}{redacted_suffix}");
            }
        }

        // 2. 脱敏无 `://` SCP 风格嵌入密码（保留正常无密码 `git@github.com:org/repo.git`）
        if !is_explicit_local_fs_path(&working) {
            let before_delim_end = working.find(['/', '?', '#']).unwrap_or(working.len());
            let before_delim = &working[..before_delim_end];
            if let Some(at_pos) = before_delim.rfind('@') {
                let userinfo = &before_delim[..at_pos];
                let after_at = &before_delim[at_pos + 1..];
                if after_at.contains(':')
                    && (userinfo.contains(':') || percent_decode_ascii_lossy(userinfo).contains(':'))
                {
                    working = format!("***:***@{}", &working[at_pos + 1..]);
                }
            }
        }

        out.push_str(&working);
    }

    out
}

pub(super) fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = input[cursor..].find("://") {
        let scheme_end = cursor + rel + 3;
        out.push_str(&input[cursor..scheme_end]);

        let bytes = input.as_bytes();
        let mut authority_end = scheme_end;
        while authority_end < bytes.len() && !is_url_userinfo_terminator(bytes[authority_end]) {
            authority_end += 1;
        }

        // 在 authority 区间内取最后一个 `@`，兼容密码本身包含 `@` 字符或 `%3A` 编码冒号的 URL 凭据
        let authority = &bytes[scheme_end..authority_end];
        let after_authority_start = if let Some(last_at_rel) = authority.iter().rposition(|&b| b == b'@')
        {
            let at = scheme_end + last_at_rel;
            let userinfo = &input[scheme_end..at];
            if userinfo.contains(':') || percent_decode_ascii_lossy(userinfo).contains(':') {
                out.push_str("***:***@");
            } else if !userinfo.is_empty() {
                out.push_str("***@");
            } else {
                out.push('@');
            }
            out.push_str(&input[at + 1..authority_end]);
            authority_end
        } else {
            out.push_str(&input[scheme_end..authority_end]);
            authority_end
        };

        // 继续扫描紧随其后的 URL 路径、查询字符串与片段，统一脱敏所有敏感查询参数（含 sig/auth/sas/pwd 等）
        let mut token_end = after_authority_start;
        while token_end < bytes.len() && !is_url_token_terminator(bytes[token_end]) {
            token_end += 1;
        }
        let rest = &input[after_authority_start..token_end];
        if let Some(q_pos) = rest.find(['?', '#']) {
            out.push_str(&rest[..q_pos]);
            out.push_str(&redact_url_query_and_fragment(&rest[q_pos..]));
        } else {
            out.push_str(rest);
        }
        cursor = token_end;
    }

    out.push_str(&input[cursor..]);
    redact_scp_and_query_tokens(&out)
}
