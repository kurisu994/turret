//! SVG 实体/CSS 规范化与安全规则判定。

use super::MAX_SVG_ENTITY_SCAN_WINDOW;

/// 线性复杂度解码常见 XML 命名/数字实体（P1-03：单次 `;` 扫描限定 64 字节窗口，彻底消除二次复杂度）
pub(super) fn decode_xml_entities_for_audit(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'&' {
            let search_end = (idx + 1 + MAX_SVG_ENTITY_SCAN_WINDOW).min(bytes.len());
            if let Some(rel_semi) = bytes[idx + 1..search_end]
                .iter()
                .position(|&b| b == b';')
                .filter(|&pos| pos > 0 && pos <= 16)
            {
                let entity = &input[idx + 1..idx + 1 + rel_semi];
                let decoded = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else if entity.eq_ignore_ascii_case("amp") {
                    Some('&')
                } else if entity.eq_ignore_ascii_case("lt") {
                    Some('<')
                } else if entity.eq_ignore_ascii_case("gt") {
                    Some('>')
                } else if entity.eq_ignore_ascii_case("quot") {
                    Some('"')
                } else if entity.eq_ignore_ascii_case("apos") {
                    Some('\'')
                } else {
                    None
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    idx += rel_semi + 2;
                    continue;
                }
            }
        }
        if let Some(ch) = input[idx..].chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// 剥除 CSS `/*...*/` 注释并解码反斜杠转义（防止 `u/*x*/rl(...)` 或 `\75rl(...)` 绕过安全审计）
pub(super) fn normalize_css_for_audit(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        // 剥除 CSS 块注释
        if bytes[idx] == b'/' && idx + 1 < bytes.len() && bytes[idx + 1] == b'*' {
            if let Some(rel_end) = input[idx + 2..].find("*/") {
                idx += 2 + rel_end + 2;
                continue;
            }
            break;
        }
        // 解码 CSS 反斜杠转义（1~6 位十六进制 + 可选单个空白，或普通单字符转义）
        if bytes[idx] == b'\\' && idx + 1 < bytes.len() {
            let mut hex_end = idx + 1;
            let max_hex_end = (idx + 7).min(bytes.len());
            while hex_end < max_hex_end && bytes[hex_end].is_ascii_hexdigit() {
                hex_end += 1;
            }
            if hex_end > idx + 1 {
                if let Ok(code) = u32::from_str_radix(&input[idx + 1..hex_end], 16) {
                    if let Some(ch) = char::from_u32(code) {
                        out.push(ch);
                    }
                }
                idx = hex_end;
                if idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                    if bytes[idx] == b'\r' && idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
                continue;
            }
            idx += 1;
            if let Some(ch) = input[idx..].chars().next() {
                out.push(ch);
                idx += ch.len_utf8();
            }
            continue;
        }
        if let Some(ch) = input[idx..].chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

pub(super) fn contains_disallowed_uri_scheme(decoded_value: &str) -> bool {
    let compact: String = decoded_value
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace() && !ch.is_control())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    compact.contains("javascript:")
        || compact.contains("vbscript:")
        || compact.contains("livescript:")
        || compact.contains("file:")
        || compact.contains("data:")
        || compact.contains("blob:")
        || compact.contains("filesystem:")
        || compact.contains("ws:")
        || compact.contains("wss:")
        || compact.contains("about:")
}

/// 检测文本中是否包含指向外部资源（非 `#id` 内部片段）的 CSS `url(...)` 或危险 CSS 构造
pub(super) fn contains_external_css_url(decoded_text: &str) -> bool {
    let normalized = normalize_css_for_audit(decoded_text);
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("@import")
        || lower.contains("@namespace")
        || lower.contains("expression(")
        || lower.contains("behavior:")
        || lower.contains("-moz-binding")
        || lower.contains("image-set(")
    {
        return true;
    }

    let bytes = lower.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        let Some(rel) = lower[idx..].find("url") else {
            break;
        };
        let pos = idx + rel;
        let boundary_ok = pos == 0
            || (!bytes[pos - 1].is_ascii_alphanumeric()
                && bytes[pos - 1] != b'_'
                && bytes[pos - 1] != b'-');
        idx = pos + 3;
        if !boundary_ok {
            continue;
        }
        let mut scan = idx;
        while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
            scan += 1;
        }
        if scan >= bytes.len() || bytes[scan] != b'(' {
            continue;
        }
        let inner_start = scan + 1;
        let Some(rel_close) = lower[inner_start..].find(')') else {
            return true;
        };
        let target = lower[inner_start..inner_start + rel_close]
            .trim()
            .trim_matches(|ch| matches!(ch, '"' | '\''))
            .trim();
        if !target.is_empty() && !target.starts_with('#') {
            return true;
        }
        idx = inner_start + rel_close + 1;
    }

    false
}

pub(super) fn contains_external_url_scheme(decoded_value: &str) -> bool {
    let lower = decoded_value.to_ascii_lowercase();
    let trimmed = lower.trim();
    lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("ftp://")
        || trimmed.starts_with("//")
        || lower.contains(" //")
}

pub(super) fn is_allowed_xml_namespace_uri(value: &str) -> bool {
    let trimmed = value.trim();
    matches!(
        trimmed,
        "http://www.w3.org/2000/svg"
            | "https://www.w3.org/2000/svg"
            | "http://www.w3.org/1999/xlink"
            | "https://www.w3.org/1999/xlink"
            | "http://www.w3.org/XML/1998/namespace"
            | "http://www.w3.org/2000/xmlns/"
            | "http://www.w3.org/2001/xml-events"
            | "http://www.w3.org/1999/xhtml"
            | "http://purl.org/dc/elements/1.1/"
            | "http://creativecommons.org/ns#"
            | "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
            | "http://www.inkscape.org/namespaces/inkscape"
            | "http://sodipodi.sourceforge.net/DTD/sodipodi-0.dtd"
            | "http://www.serif.com/"
            | "http://ns.adobe.com/AdobeIllustrator/10.0/"
            | "http://ns.adobe.com/AdobeSVGViewerExtensions/3.0/"
    )
}

pub(super) fn is_event_handler_attr(attr_name_lower: &str) -> bool {
    let local = attr_name_lower
        .rsplit(':')
        .next()
        .unwrap_or(attr_name_lower);
    attr_name_lower == "ev:event"
        || (local.len() >= 3
            && local.starts_with("on")
            && local[2..].bytes().all(|b| b.is_ascii_alphabetic()))
}

pub(super) fn is_reference_attr(attr_name_lower: &str) -> bool {
    let local = attr_name_lower
        .rsplit(':')
        .next()
        .unwrap_or(attr_name_lower);
    matches!(
        local,
        "href"
            | "src"
            | "action"
            | "formaction"
            | "poster"
            | "background"
            | "cite"
            | "data"
            | "ping"
            | "srcset"
    )
}

pub(super) fn is_disallowed_svg_element(local_tag_name: &str) -> bool {
    matches!(
        local_tag_name,
        "script"
            | "foreignobject"
            | "iframe"
            | "embed"
            | "object"
            | "applet"
            | "handler"
            | "animate"
            | "set"
            | "animatetransform"
            | "animatemotion"
            | "animatecolor"
            | "mpath"
            | "discard"
            | "feimage"
            | "audio"
            | "video"
            | "canvas"
            | "link"
            | "meta"
            | "base"
            | "form"
            | "input"
            | "button"
            | "textarea"
    )
}
