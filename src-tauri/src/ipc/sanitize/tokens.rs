use super::keys::is_word_boundary_before;

fn is_token_body_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

pub(super) fn redact_token_prefixes(input: &str) -> String {
    const PREFIXES: &[(&[u8], usize, &str)] = &[
        (b"github_pat_", 10, "[REDACTED_TOKEN]"),
        (b"ghp_", 10, "[REDACTED_TOKEN]"),
        (b"gho_", 10, "[REDACTED_TOKEN]"),
        (b"ghu_", 10, "[REDACTED_TOKEN]"),
        (b"ghs_", 10, "[REDACTED_TOKEN]"),
        (b"ghr_", 10, "[REDACTED_TOKEN]"),
        (b"glpat-", 10, "[REDACTED_TOKEN]"),
        (b"gldt-", 10, "[REDACTED_TOKEN]"),
        (b"glrt-", 10, "[REDACTED_TOKEN]"),
        (b"xoxb-", 10, "[REDACTED_TOKEN]"),
        (b"xoxp-", 10, "[REDACTED_TOKEN]"),
        (b"xoxa-", 10, "[REDACTED_TOKEN]"),
        (b"sk-", 8, "[REDACTED_KEY]"),
    ];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        let mut matched: Option<(usize, &str)> = None;
        if is_word_boundary_before(bytes, idx) {
            for &(prefix, min_suffix, replacement) in PREFIXES {
                if bytes.len() - idx >= prefix.len() + min_suffix
                    && &bytes[idx..idx + prefix.len()] == prefix
                {
                    let mut end = idx + prefix.len();
                    while end < bytes.len() && is_token_body_byte(bytes[end]) {
                        end += 1;
                    }
                    if end - (idx + prefix.len()) >= min_suffix {
                        matched = Some((end, replacement));
                        break;
                    }
                }
            }
        }

        if let Some((end, replacement)) = matched {
            out.push_str(replacement);
            idx = end;
            continue;
        }

        let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}
