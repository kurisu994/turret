//! SVG 根元素、标签属性与尺寸解析。

use super::MAX_SVG_ATTRIBUTES;

/// SVG 解析与安全审计结果
pub(super) struct SvgInspection {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) unsafe_reason: Option<String>,
}

/// 跳过 SVG 前导空白、XML 声明、注释与 `<!DOCTYPE ...>`（支持嵌套 `[...]` 子集）
pub(super) fn skip_xml_prolog(mut s: &str) -> &str {
    s = s.strip_prefix('\u{FEFF}').unwrap_or(s);
    for _ in 0..64 {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("<?") {
            let Some(end) = rest.find("?>") else {
                break;
            };
            s = &rest[end + 2..];
        } else if let Some(rest) = s.strip_prefix("<!--") {
            let Some(end) = rest.find("-->") else {
                break;
            };
            s = &rest[end + 3..];
        } else if s.len() >= 9 && s.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
            let bytes = s.as_bytes();
            let mut idx = 9usize;
            let mut bracket_depth = 0usize;
            let mut quote: Option<u8> = None;
            let mut closed_end = None;
            while idx < bytes.len() {
                let b = bytes[idx];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else {
                    match b {
                        b'"' | b'\'' => quote = Some(b),
                        b'[' => bracket_depth = bracket_depth.saturating_add(1),
                        b']' => bracket_depth = bracket_depth.saturating_sub(1),
                        b'>' if bracket_depth == 0 => {
                            closed_end = Some(idx + 1);
                            break;
                        }
                        _ => {}
                    }
                }
                idx += 1;
            }
            let Some(end_idx) = closed_end else {
                break;
            };
            s = &s[end_idx..];
        } else {
            break;
        }
    }
    s.trim_start()
}

pub(super) fn has_svg_root_element(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.contains(&0) {
        return false;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(valid) => valid,
        Err(err) => {
            // 对截断前缀嗅探（例如 64 KiB 尾部切在 UTF-8 字符中间）容忍尾部半字符
            if err.error_len().is_some() || err.valid_up_to() == 0 {
                return false;
            }
            match std::str::from_utf8(&bytes[..err.valid_up_to()]) {
                Ok(prefix) => prefix,
                Err(_) => return false,
            }
        }
    };
    let after_prolog = skip_xml_prolog(text);
    let rest_bytes = after_prolog.as_bytes();
    if rest_bytes.len() < 4 || !rest_bytes[..4].eq_ignore_ascii_case(b"<svg") {
        return false;
    }
    rest_bytes
        .get(4)
        .is_some_and(|&next| next.is_ascii_whitespace() || next == b'>' || next == b'/')
}

/// 在 XML 起始标签 `<tag ...>` 中定位闭合 `>`（跳过单/双引号内部字符）
pub(super) fn find_xml_tag_close(tag_slice: &str) -> Option<usize> {
    let bytes = tag_slice.as_bytes();
    let mut idx = 1usize;
    let mut quote: Option<u8> = None;
    while idx < bytes.len() {
        let b = bytes[idx];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

/// 有界解析单个 XML 起始标签内的属性 `(name, raw_value)`（超预算立即中断，防属性炸弹）
pub(super) fn parse_xml_tag_attributes_bounded(
    attrs_region: &str,
    max_attrs: usize,
) -> Result<Vec<(String, String)>, String> {
    let bytes = attrs_region.as_bytes();
    let mut attrs = Vec::new();
    let mut idx = 0usize;

    while idx < bytes.len() {
        while idx < bytes.len()
            && (bytes[idx].is_ascii_whitespace() || bytes[idx] == b'/' || bytes[idx] == b'>')
        {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }

        if attrs.len() >= max_attrs {
            return Err(
                "SVG preview blocked by security policy: exceeded SVG attribute scan budget"
                    .to_string(),
            );
        }

        let name_start = idx;
        while idx < bytes.len()
            && !bytes[idx].is_ascii_whitespace()
            && !matches!(bytes[idx], b'=' | b'/' | b'>' | b'"' | b'\'')
        {
            idx += 1;
        }
        if idx == name_start {
            idx += 1;
            continue;
        }
        let name = attrs_region[name_start..idx].to_string();

        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'=' {
            attrs.push((name, String::new()));
            continue;
        }
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            attrs.push((name, String::new()));
            break;
        }

        let value = if matches!(bytes[idx], b'"' | b'\'') {
            let quote = bytes[idx];
            idx += 1;
            let val_start = idx;
            while idx < bytes.len() && bytes[idx] != quote {
                idx += 1;
            }
            let val = attrs_region[val_start..idx].to_string();
            if idx < bytes.len() {
                idx += 1;
            }
            val
        } else {
            let val_start = idx;
            while idx < bytes.len()
                && !bytes[idx].is_ascii_whitespace()
                && !matches!(bytes[idx], b'/' | b'>')
            {
                idx += 1;
            }
            attrs_region[val_start..idx].to_string()
        };

        attrs.push((name, value));
    }

    Ok(attrs)
}

/// 解析单个 XML 起始标签内的全部属性 `(name, raw_value)`（受全局属性预算保护）
pub(super) fn parse_xml_tag_attributes(attrs_region: &str) -> Vec<(String, String)> {
    parse_xml_tag_attributes_bounded(attrs_region, MAX_SVG_ATTRIBUTES).unwrap_or_default()
}

pub(super) fn parse_svg_length_px(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with('%') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (num_str, factor) = if let Some(v) = lower.strip_suffix("px") {
        (v, 1.0)
    } else if let Some(v) = lower.strip_suffix("pt") {
        (v, 96.0 / 72.0)
    } else if let Some(v) = lower.strip_suffix("pc") {
        (v, 16.0)
    } else if let Some(v) = lower.strip_suffix("in") {
        (v, 96.0)
    } else if let Some(v) = lower.strip_suffix("cm") {
        (v, 96.0 / 2.54)
    } else if let Some(v) = lower.strip_suffix("mm") {
        (v, 96.0 / 25.4)
    } else {
        (lower.as_str(), 1.0)
    };
    let val = num_str.trim().parse::<f64>().ok()?;
    let px = val * factor;
    if px.is_finite() && px > 0.0 && px <= 16_777_216.0 {
        Some(px)
    } else {
        None
    }
}

pub(super) fn parse_svg_viewbox(raw: &str) -> Option<(f64, f64)> {
    let nums: Vec<f64> = raw
        .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok())
        .collect::<Option<Vec<f64>>>()?;
    if nums.len() != 4 {
        return None;
    }
    let w = nums[2];
    let h = nums[3];
    let valid_dim = |v: f64| v.is_finite() && v > 0.0 && v <= 16_777_216.0;
    if valid_dim(w) && valid_dim(h) {
        Some((w, h))
    } else {
        None
    }
}

pub(super) fn f64_px_to_u32(px: f64) -> u32 {
    if !px.is_finite() || px <= 0.0 {
        return 0;
    }
    let clamped = px.round().clamp(1.0, 16_777_216.0);
    clamped as u32
}
