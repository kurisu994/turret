fn is_url_userinfo_terminator(byte: u8) -> bool {
    matches!(
        byte,
        b'/' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b' ' | b'\t' | b'\r' | b'\n'
    )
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

        // 在 authority 区间内取最后一个 `@`，兼容密码本身包含 `@` 字符的 URL 凭据
        let authority = &bytes[scheme_end..authority_end];
        if let Some(last_at_rel) = authority.iter().rposition(|&b| b == b'@') {
            let at = scheme_end + last_at_rel;
            let userinfo = &input[scheme_end..at];
            if userinfo.contains(':') {
                out.push_str("***:***@");
            } else if !userinfo.is_empty() {
                out.push_str("***@");
            } else {
                out.push('@');
            }
            cursor = at + 1;
        } else {
            cursor = scheme_end;
        }
    }

    out.push_str(&input[cursor..]);
    out
}
