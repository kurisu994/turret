//! SVG 安全审计与有界解析入口。

use super::{
    contains_disallowed_uri_scheme, contains_external_css_url, contains_external_url_scheme,
    decode_xml_entities_for_audit, f64_px_to_u32, find_xml_tag_close, is_allowed_xml_namespace_uri,
    is_disallowed_svg_element, is_event_handler_attr, is_reference_attr, normalize_css_for_audit,
    parse_svg_length_px, parse_svg_viewbox, parse_xml_tag_attributes,
    parse_xml_tag_attributes_bounded, skip_xml_prolog, SvgInspection, MAX_SVG_ATTRIBUTES,
    MAX_SVG_AUDIT_BYTES, MAX_SVG_ELEMENTS, MAX_SVG_STYLE_BLOCKS, MAX_SVG_STYLE_TOTAL_BYTES,
};

/// 严格线性复杂度安全审计 SVG 全文（P1-02 + P1-03）：
/// 拦截任意 `<!DOCTYPE`/`<!ENTITY`/DTD 声明、脚本/动画/动态元素、事件属性、`javascript:`/`data:` 非安全 URI、外链 CSS 与扫描超限
pub(super) fn audit_svg_security(text: &str) -> Option<String> {
    if text.len() > MAX_SVG_AUDIT_BYTES {
        return Some(
            "SVG preview blocked by security policy: SVG exceeds audit byte budget".to_string(),
        );
    }

    // `to_ascii_lowercase` 严格保持每个 UTF-8 字符的字节长度不变，索引与 `text` 一一对应
    let lower_full = text.to_ascii_lowercase();
    if lower_full.contains("<!doctype") {
        return Some(
            "SVG preview blocked by security policy: disallowed <!DOCTYPE> declaration".to_string(),
        );
    }
    if lower_full.contains("<!entity") {
        return Some(
            "SVG preview blocked by security policy: disallowed <!ENTITY> declaration".to_string(),
        );
    }
    if lower_full.contains("<!element")
        || lower_full.contains("<!attlist")
        || lower_full.contains("<!notation")
    {
        return Some(
            "SVG preview blocked by security policy: disallowed DTD declaration".to_string(),
        );
    }
    if lower_full.contains("<?xml-stylesheet") {
        return Some(
            "SVG preview blocked by security policy: disallowed <?xml-stylesheet?> external stylesheet"
                .to_string(),
        );
    }

    let bytes = text.as_bytes();
    let mut idx = 0usize;
    let mut elements_seen = 0usize;
    let mut attrs_seen = 0usize;
    let mut style_blocks_seen = 0usize;
    let mut style_bytes_seen = 0usize;

    while idx < bytes.len() {
        let Some(rel_lt) = text[idx..].find('<') else {
            break;
        };
        let tag_start = idx + rel_lt;
        let rest = &text[tag_start..];
        let rest_lower = &lower_full[tag_start..];

        // 注释必须正常闭合
        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                return Some(
                    "SVG preview blocked by security policy: unclosed XML comment".to_string(),
                );
            };
            idx = tag_start + end + 3;
            continue;
        }

        // CDATA 必须正常闭合，且内部同样执行脚本与外链审计
        if rest_lower.starts_with("<![cdata[") {
            let Some(end) = rest.find("]]>") else {
                return Some(
                    "SVG preview blocked by security policy: unclosed CDATA section".to_string(),
                );
            };
            let cdata_body = decode_xml_entities_for_audit(&rest[9..end]);
            let cdata_lower = cdata_body.to_ascii_lowercase();
            if cdata_lower.contains("<script")
                || contains_disallowed_uri_scheme(&cdata_body)
                || contains_external_css_url(&cdata_body)
                || contains_external_url_scheme(&cdata_body)
            {
                return Some(
                    "SVG preview blocked by security policy: disallowed active content inside CDATA"
                        .to_string(),
                );
            }
            idx = tag_start + end + 3;
            continue;
        }

        // 仅允许标准 `<?xml ...?>` 声明，拒绝其他所有处理指令
        if rest.starts_with("<?") {
            let Some(end) = rest.find("?>") else {
                return Some(
                    "SVG preview blocked by security policy: unclosed XML processing instruction"
                        .to_string(),
                );
            };
            let is_xml_decl = rest_lower.starts_with("<?xml")
                && rest
                    .as_bytes()
                    .get(5)
                    .is_some_and(|&b| b.is_ascii_whitespace() || b == b'?');
            if !is_xml_decl {
                return Some(
                    "SVG preview blocked by security policy: disallowed XML processing instruction"
                        .to_string(),
                );
            }
            idx = tag_start + end + 2;
            continue;
        }

        // 拒绝除注释与 CDATA 外的一切 `<!...` 声明（涵盖所有 DTD 变体）
        if rest.starts_with("<!") {
            return Some(
                "SVG preview blocked by security policy: disallowed <!...> declaration".to_string(),
            );
        }

        let Some(close_rel) = find_xml_tag_close(rest) else {
            return Some("SVG preview blocked by security policy: unclosed XML tag".to_string());
        };

        elements_seen += 1;
        if elements_seen > MAX_SVG_ELEMENTS {
            return Some(
                "SVG preview blocked by security policy: exceeded SVG element scan budget"
                    .to_string(),
            );
        }

        let tag_inner = &rest[1..close_rel];
        let trimmed_inner = tag_inner.trim_start();
        let is_closing = trimmed_inner.starts_with('/');
        let name_region = trimmed_inner.trim_start_matches('/').trim_start();
        let name_end = name_region
            .find(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .unwrap_or(name_region.len());
        let raw_tag_name = &name_region[..name_end];
        let local_tag_name = raw_tag_name
            .rsplit(':')
            .next()
            .unwrap_or(raw_tag_name)
            .to_ascii_lowercase();

        if is_disallowed_svg_element(&local_tag_name) {
            return Some(format!(
                "SVG preview blocked by security policy: disallowed <{local_tag_name}> element"
            ));
        }

        if !is_closing {
            let attrs_region = &name_region[name_end..];
            let remaining_attr_budget = MAX_SVG_ATTRIBUTES.saturating_sub(attrs_seen);
            let parsed_attrs =
                match parse_xml_tag_attributes_bounded(attrs_region, remaining_attr_budget) {
                    Ok(attrs) => attrs,
                    Err(budget_err) => return Some(budget_err),
                };
            attrs_seen = attrs_seen.saturating_add(parsed_attrs.len());

            for (attr_name, raw_val) in parsed_attrs {
                let attr_lower = attr_name.to_ascii_lowercase();
                if is_event_handler_attr(&attr_lower) {
                    return Some(format!(
                        "SVG preview blocked by security policy: disallowed event attribute '{attr_lower}'"
                    ));
                }
                if attr_lower == "xml:base" {
                    return Some(
                        "SVG preview blocked by security policy: disallowed 'xml:base' attribute"
                            .to_string(),
                    );
                }

                let decoded_val = decode_xml_entities_for_audit(&raw_val);
                let normalized_css_val = normalize_css_for_audit(&decoded_val);

                if contains_disallowed_uri_scheme(&decoded_val)
                    || contains_disallowed_uri_scheme(&normalized_css_val)
                {
                    return Some(format!(
                        "SVG preview blocked by security policy: disallowed URI scheme in '{attr_lower}'"
                    ));
                }

                if attr_lower == "xmlns" || attr_lower.starts_with("xmlns:") {
                    let ns_val = decoded_val.trim();
                    if !ns_val.is_empty() && !is_allowed_xml_namespace_uri(ns_val) {
                        return Some(format!(
                            "SVG preview blocked by security policy: untrusted namespace URI in '{attr_lower}'"
                        ));
                    }
                    continue;
                }

                if is_reference_attr(&attr_lower) {
                    let trimmed_val = decoded_val.trim();
                    if !trimmed_val.is_empty() && !trimmed_val.starts_with('#') {
                        return Some(format!(
                            "SVG preview blocked by security policy: external or dynamic reference in '{attr_lower}'"
                        ));
                    }
                }

                if contains_external_css_url(&decoded_val) {
                    return Some(format!(
                        "SVG preview blocked by security policy: external or unsafe CSS in '{attr_lower}'"
                    ));
                }

                if contains_external_url_scheme(&decoded_val)
                    || contains_external_url_scheme(&normalized_css_val)
                {
                    return Some(format!(
                        "SVG preview blocked by security policy: external URL reference in '{attr_lower}'"
                    ));
                }
            }

            // 线性审计 `<style>...</style>` 内联样式块（复用 `lower_full`，绝不对剩余全文重复小写拷贝）
            if local_tag_name == "style" && !tag_inner.trim_end().ends_with('/') {
                style_blocks_seen += 1;
                if style_blocks_seen > MAX_SVG_STYLE_BLOCKS {
                    return Some(
                        "SVG preview blocked by security policy: exceeded SVG style block scan budget"
                            .to_string(),
                    );
                }
                let style_body_start = tag_start + close_rel + 1;
                let Some(body_end) = lower_full[style_body_start..].find("</style") else {
                    return Some(
                        "SVG preview blocked by security policy: unclosed <style> element"
                            .to_string(),
                    );
                };
                style_bytes_seen = style_bytes_seen.saturating_add(body_end);
                if style_bytes_seen > MAX_SVG_STYLE_TOTAL_BYTES {
                    return Some(
                        "SVG preview blocked by security policy: exceeded SVG style byte scan budget"
                            .to_string(),
                    );
                }

                let mut raw_style_body = &text[style_body_start..style_body_start + body_end];
                let trimmed_style = raw_style_body.trim();
                if trimmed_style.len() >= 12
                    && trimmed_style.as_bytes()[..9].eq_ignore_ascii_case(b"<![cdata[")
                    && trimmed_style.ends_with("]]>")
                {
                    raw_style_body = &trimmed_style[9..trimmed_style.len() - 3];
                }
                let style_body = decode_xml_entities_for_audit(raw_style_body);
                let normalized_style = normalize_css_for_audit(&style_body);
                if contains_disallowed_uri_scheme(&style_body)
                    || contains_disallowed_uri_scheme(&normalized_style)
                    || contains_external_css_url(&style_body)
                    || contains_external_url_scheme(&style_body)
                    || contains_external_url_scheme(&normalized_style)
                {
                    return Some(
                        "SVG preview blocked by security policy: disallowed external or script CSS inside <style>"
                            .to_string(),
                    );
                }

                let close_tag_start = style_body_start + body_end;
                let Some(close_tag_rel) = find_xml_tag_close(&text[close_tag_start..]) else {
                    return Some(
                        "SVG preview blocked by security policy: unclosed </style> closing tag"
                            .to_string(),
                    );
                };
                idx = close_tag_start + close_tag_rel + 1;
                continue;
            }
        }

        idx = tag_start + close_rel + 1;
    }

    None
}

/// 解析 SVG 根元素尺寸并执行完整安全审计
pub(super) fn parse_and_audit_svg(
    bytes: &[u8],
    is_prefix_only: bool,
) -> Result<SvgInspection, String> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err("invalid binary bytes in SVG".to_string());
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(valid) => valid,
        Err(err) if is_prefix_only && err.error_len().is_none() && err.valid_up_to() > 0 => {
            std::str::from_utf8(&bytes[..err.valid_up_to()])
                .map_err(|_| "invalid UTF-8 in SVG prefix".to_string())?
        }
        Err(_) => return Err("invalid UTF-8 encoding in SVG".to_string()),
    };

    let after_prolog = skip_xml_prolog(text);
    if after_prolog.len() < 4 || !after_prolog.as_bytes()[..4].eq_ignore_ascii_case(b"<svg") {
        return Err("missing <svg> root element".to_string());
    }
    let Some(open_close_idx) = find_xml_tag_close(after_prolog) else {
        return Err("unclosed <svg> opening tag".to_string());
    };

    let open_tag_inner = &after_prolog[4..open_close_idx];
    let is_self_closing = open_tag_inner.trim_end().ends_with('/');
    if !is_prefix_only && !is_self_closing {
        let lower_rest = after_prolog[open_close_idx + 1..].to_ascii_lowercase();
        if !lower_rest.contains("</svg") {
            return Err("missing </svg> closing tag".to_string());
        }
    }

    let attrs = parse_xml_tag_attributes(open_tag_inner);
    let mut width_px: Option<f64> = None;
    let mut height_px: Option<f64> = None;
    let mut viewbox_dims: Option<(f64, f64)> = None;

    for (name, raw_val) in attrs {
        if name.eq_ignore_ascii_case("width") {
            width_px = parse_svg_length_px(&raw_val);
        } else if name.eq_ignore_ascii_case("height") {
            height_px = parse_svg_length_px(&raw_val);
        } else if name.eq_ignore_ascii_case("viewBox") {
            viewbox_dims = parse_svg_viewbox(&raw_val);
        }
    }

    let (width, height) = match (width_px, height_px, viewbox_dims) {
        (Some(w), Some(h), _) => (f64_px_to_u32(w), f64_px_to_u32(h)),
        (Some(w), None, Some((vb_w, vb_h))) => {
            let scaled_h = w * (vb_h / vb_w);
            (f64_px_to_u32(w), f64_px_to_u32(scaled_h))
        }
        (None, Some(h), Some((vb_w, vb_h))) => {
            let scaled_w = h * (vb_w / vb_h);
            (f64_px_to_u32(scaled_w), f64_px_to_u32(h))
        }
        (None, None, Some((vb_w, vb_h))) => (f64_px_to_u32(vb_w), f64_px_to_u32(vb_h)),
        (Some(w), None, None) => (f64_px_to_u32(w), 0),
        (None, Some(h), None) => (0, f64_px_to_u32(h)),
        (None, None, None) => (0, 0),
    };

    let unsafe_reason = if is_prefix_only {
        None
    } else {
        audit_svg_security(text)
    };
    Ok(SvgInspection {
        width,
        height,
        unsafe_reason,
    })
}
