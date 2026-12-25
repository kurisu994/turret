use super::*;

/// 受限二进制图片预览协议名称（不新增 IPC 命令）
pub const TURRET_PREVIEW_SCHEME: &str = "turret-preview";

/// `turret-preview` 受限预览协议解析响应结构（供 Tauri 协议处理器与非 GUI 集成测试共用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewProtocolResponse {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub(crate) fn is_trusted_preview_origin(origin: &str) -> bool {
    let trimmed = origin.trim().trim_end_matches('/');
    matches!(
        trimmed,
        "tauri://localhost"
            | "http://tauri.localhost"
            | "https://tauri.localhost"
            | "http://localhost:1420"
            | "http://127.0.0.1:1420"
    )
}

pub(crate) fn decode_hex_nibble_byte(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn percent_decode_strict(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("查询参数包含截断的百分号编码".to_string());
            }
            let hi = decode_hex_nibble_byte(bytes[i + 1])
                .ok_or_else(|| "查询参数百分号编码包含非法十六进制字符".to_string())?;
            let lo = decode_hex_nibble_byte(bytes[i + 2])
                .ok_or_else(|| "查询参数百分号编码包含非法十六进制字符".to_string())?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return Err("查询参数不允许包含 NUL 字节".to_string());
            }
            out.push(decoded);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err("查询参数不允许包含 NUL 字节".to_string());
            }
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "查询参数解码后不是有效 UTF-8 文本".to_string())
}

pub(crate) fn extract_preview_query(uri: &str) -> Result<&str, String> {
    let without_fragment = uri.split('#').next().unwrap_or(uri);
    let (before_query, query) = without_fragment
        .split_once('?')
        .ok_or_else(|| "预览请求缺少必填查询参数".to_string())?;

    let path = if let Some((scheme, rest)) = before_query.split_once("://") {
        let (authority, path_part) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if scheme.eq_ignore_ascii_case(TURRET_PREVIEW_SCHEME) {
            if !authority.is_empty()
                && !authority.eq_ignore_ascii_case("localhost")
                && !authority.eq_ignore_ascii_case("turret-preview.localhost")
            {
                return Err(format!("不支持的预览协议主机: '{authority}'"));
            }
        } else if (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && authority.eq_ignore_ascii_case("turret-preview.localhost")
        {
            // Windows WebView2 映射的本地自定义协议主机
        } else {
            return Err(format!(
                "不支持的预览请求协议或来源: '{scheme}://{authority}'"
            ));
        }
        path_part
    } else if before_query.starts_with('/') {
        before_query
    } else {
        return Err("非法预览请求 URI 格式".to_string());
    };

    if path != "/image" {
        return Err(format!("不支持的预览路径（仅允许 /image）: '{path}'"));
    }
    Ok(query)
}

pub(crate) fn parse_preview_diff_basis(raw: &str) -> Result<ipc::DiffBasis, String> {
    match raw {
        "Unstaged" => Ok(ipc::DiffBasis::Unstaged),
        "Staged" => Ok(ipc::DiffBasis::Staged),
        "Commit" => Ok(ipc::DiffBasis::Commit),
        other => Err(format!("非法的 diff basis 参数: '{other}'")),
    }
}

pub(crate) fn build_preview_error_response(
    status: u16,
    message: &str,
    trusted_origin: Option<&str>,
) -> PreviewProtocolResponse {
    let mut headers = vec![
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Cache-Control".to_string(), "no-store".to_string()),
        (
            "Content-Security-Policy".to_string(),
            "default-src 'none'; sandbox".to_string(),
        ),
    ];
    if let Some(origin) = trusted_origin {
        headers.push((
            "Access-Control-Allow-Origin".to_string(),
            origin.to_string(),
        ));
        headers.push(("Vary".to_string(), "Origin".to_string()));
    }
    PreviewProtocolResponse {
        status,
        content_type: "text/plain; charset=utf-8".to_string(),
        headers,
        body: ipc::sanitize_diagnostic(message).into_bytes(),
    }
}

/// 解析并响应 `turret-preview` 受限二进制预览协议请求（校验 Origin、方法、路径、查询参数、repoId、basis、版本、侧别、指纹与句柄身份）
pub fn resolve_turret_preview_uri(
    method: &str,
    uri: &str,
    origin: Option<&str>,
) -> PreviewProtocolResponse {
    let trusted_origin = match origin.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_origin) => {
            if is_trusted_preview_origin(raw_origin) {
                Some(raw_origin)
            } else {
                return build_preview_error_response(403, "拒绝来自不受信任源的图片预览访问", None);
            }
        }
        None => None,
    };

    if method.eq_ignore_ascii_case("OPTIONS") {
        let Some(origin_val) = trusted_origin else {
            return build_preview_error_response(403, "预检请求缺少受信任 Origin 头", None);
        };
        return PreviewProtocolResponse {
            status: 204,
            content_type: "text/plain; charset=utf-8".to_string(),
            headers: vec![
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("Cache-Control".to_string(), "no-store".to_string()),
                (
                    "Access-Control-Allow-Origin".to_string(),
                    origin_val.to_string(),
                ),
                (
                    "Access-Control-Allow-Methods".to_string(),
                    "GET, OPTIONS".to_string(),
                ),
                ("Vary".to_string(), "Origin".to_string()),
            ],
            body: Vec::new(),
        };
    }

    if !method.eq_ignore_ascii_case("GET") {
        return build_preview_error_response(
            400,
            "turret-preview 协议仅允许 GET 请求",
            trusted_origin,
        );
    }

    let query = match extract_preview_query(uri) {
        Ok(parsed) => parsed,
        Err(err) => return build_preview_error_response(400, &err, trusted_origin),
    };

    let mut params: HashMap<String, String> = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((raw_k, raw_v)) = pair.split_once('=') else {
            return build_preview_error_response(
                400,
                "查询参数格式非法（缺少 '=' 分隔符）",
                trusted_origin,
            );
        };
        let key = match percent_decode_strict(raw_k) {
            Ok(k) if !k.is_empty() => k,
            Ok(_) => {
                return build_preview_error_response(400, "查询参数键名不能为空", trusted_origin)
            }
            Err(err) => return build_preview_error_response(400, &err, trusted_origin),
        };
        let value = match percent_decode_strict(raw_v) {
            Ok(v) => v,
            Err(err) => return build_preview_error_response(400, &err, trusted_origin),
        };
        if params.insert(key, value).is_some() {
            return build_preview_error_response(
                400,
                "查询参数包含重复键名，已拒绝",
                trusted_origin,
            );
        }
    }

    let require_param = |name: &str| -> Result<String, PreviewProtocolResponse> {
        params
            .get(name)
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .ok_or_else(|| {
                build_preview_error_response(
                    400,
                    &format!("预览请求缺少必填查询参数 '{name}'"),
                    trusted_origin,
                )
            })
    };

    let handle = match require_param("handle") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let repo_id = match require_param("repoId") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let basis_raw = match require_param("basis") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let basis = match parse_preview_diff_basis(&basis_raw) {
        Ok(v) => v,
        Err(err) => return build_preview_error_response(400, &err, trusted_origin),
    };
    let state_version_raw = match require_param("stateVersion") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let state_version = match state_version_raw.parse::<u64>() {
        Ok(v) if v > 0 => v,
        _ => {
            return build_preview_error_response(
                400,
                "查询参数 stateVersion 必须为正整数",
                trusted_origin,
            )
        }
    };
    let index_version_raw = match require_param("indexVersion") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let index_version = match index_version_raw.parse::<u64>() {
        Ok(v) if v > 0 => v,
        _ => {
            return build_preview_error_response(
                400,
                "查询参数 indexVersion 必须为正整数",
                trusted_origin,
            )
        }
    };
    let side = match require_param("side") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let fingerprint = match require_param("fingerprint") {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    match crate::git::reader::resolve_image_preview_handle_strict(
        &handle,
        &repo_id,
        basis,
        state_version,
        index_version,
        &side,
        &fingerprint,
    ) {
        Ok(payload) => {
            let mut headers = vec![
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("Cache-Control".to_string(), "no-store".to_string()),
                (
                    "Content-Security-Policy".to_string(),
                    "default-src 'none'; sandbox".to_string(),
                ),
            ];
            if let Some(origin_val) = trusted_origin {
                headers.push((
                    "Access-Control-Allow-Origin".to_string(),
                    origin_val.to_string(),
                ));
                headers.push(("Vary".to_string(), "Origin".to_string()));
            }
            PreviewProtocolResponse {
                status: 200,
                content_type: payload.mime_type,
                headers,
                body: payload.bytes,
            }
        }
        Err(err) => {
            let reason = err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str);
            let status = match reason {
                Some("invalid_preview_params") => 400,
                Some("preview_forbidden_mismatch") | Some("preview_size_exceeded") => 403,
                Some("preview_not_found_or_expired") | Some("preview_version_mismatch") => 404,
                _ => match err.code {
                    ipc::AppErrorCode::InvalidInput => 400,
                    ipc::AppErrorCode::StaleState => 404,
                    _ => 403,
                },
            };
            build_preview_error_response(status, &err.message, trusted_origin)
        }
    }
}

pub(crate) fn handle_turret_preview_protocol_request(
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    let method = request.method().as_str();
    let uri = request.uri().to_string();
    let origin = request
        .headers()
        .get(tauri::http::header::ORIGIN)
        .and_then(|val| val.to_str().ok());
    let resolved = resolve_turret_preview_uri(method, &uri, origin);

    let mut builder = tauri::http::Response::builder()
        .status(resolved.status)
        .header(
            tauri::http::header::CONTENT_TYPE,
            resolved.content_type.as_str(),
        );
    for (name, value) in &resolved.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder.body(resolved.body).unwrap_or_else(|_| {
        let mut fallback = tauri::http::Response::new(Vec::new());
        *fallback.status_mut() = tauri::http::StatusCode::INTERNAL_SERVER_ERROR;
        fallback
    })
}
