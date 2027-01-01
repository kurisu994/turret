pub(super) fn is_word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || (!bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_')
}

pub(super) fn is_key_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// 判定完整键名（支持下划线环境变量名、连字符 HTTP 自定义认证头与驼峰 JSON 字段名）是否属于敏感凭据键
pub(crate) fn is_sensitive_key_name(raw_key: &[u8]) -> bool {
    const EXACT_KEYS: &[&str] = &[
        "access_token",
        "accesstoken",
        "access-token",
        "refresh_token",
        "refreshtoken",
        "refresh-token",
        "client_secret",
        "clientsecret",
        "client-secret",
        "private_key",
        "privatekey",
        "private-key",
        "api_key",
        "apikey",
        "api-key",
        "api_secret",
        "apisecret",
        "api-secret",
        "auth_token",
        "authtoken",
        "auth-token",
        "auth_key",
        "authkey",
        "auth-key",
        "session_token",
        "sessiontoken",
        "session-token",
        "bearer_token",
        "bearer-token",
        "authorization",
        "proxy-authorization",
        "proxy_authorization",
        "password",
        "passwd",
        "secret",
        "secret_key",
        "secretkey",
        "secret-key",
        "token",
        "credential",
        "credentials",
        "cookie",
        "set-cookie",
        "set_cookie",
        "x-api-key",
        "x_api_key",
        "x-auth-token",
        "x_auth_token",
        "x-access-token",
        "x_access_token",
        "x-secret-key",
        "x_secret_key",
        "x-token",
        "x_token",
        "x-auth",
        "x_auth",
        "x-credential",
        "x_credential",
        "x-password",
        "x_password",
    ];

    const SENSITIVE_SUFFIXES: &[&str] = &[
        "api_key",
        "api-key",
        "apikey",
        "api_secret",
        "api-secret",
        "apisecret",
        "access_token",
        "access-token",
        "accesstoken",
        "refresh_token",
        "refresh-token",
        "refreshtoken",
        "auth_token",
        "auth-token",
        "authtoken",
        "auth_key",
        "auth-key",
        "authkey",
        "access_key",
        "access-key",
        "accesskey",
        "secret_key",
        "secret-key",
        "secretkey",
        "private_key",
        "private-key",
        "privatekey",
        "client_secret",
        "client-secret",
        "clientsecret",
        "session_token",
        "session-token",
        "authorization",
        "credential",
        "credentials",
        "password",
        "passwd",
        "secret",
        "token",
    ];

    if raw_key.is_empty() || raw_key.len() > 128 {
        return false;
    }
    let lowered: String = raw_key
        .iter()
        .map(|&b| (b as char).to_ascii_lowercase())
        .collect();
    if EXACT_KEYS.contains(&lowered.as_str()) {
        return true;
    }
    for &suffix in SENSITIVE_SUFFIXES {
        if let Some(prefix) = lowered.strip_suffix(suffix) {
            if !prefix.is_empty() && (prefix.ends_with('_') || prefix.ends_with('-')) {
                return true;
            }
        }
    }

    // 独立分隔片段匹配：全面覆盖环境变量风格键名（如 OPENAI_API_KEY_PROD、MY_SECRET_V2、DB_PASSWD_1）
    // 与连字符自定义认证头（如 X-Api-Key-Staging、X-Custom-Secret-Header），避免误伤 tokenize / keyboard 等普通词
    if !lowered.contains('_') && !lowered.contains('-') {
        return false;
    }

    const SENSITIVE_SEGMENTS: &[&str] = &[
        "secret",
        "secrets",
        "password",
        "passwords",
        "passwd",
        "credential",
        "credentials",
        "apikey",
        "apisecret",
        "authtoken",
        "accesstoken",
        "refreshtoken",
        "secretkey",
        "privatekey",
        "accesskey",
        "authkey",
        "authorization",
    ];
    const SENSITIVE_ADJACENT_PAIRS: &[(&str, &str)] = &[
        ("api", "key"),
        ("api", "secret"),
        ("auth", "token"),
        ("auth", "key"),
        ("access", "token"),
        ("access", "key"),
        ("refresh", "token"),
        ("secret", "key"),
        ("private", "key"),
        ("signing", "key"),
        ("encryption", "key"),
        ("master", "key"),
        ("client", "key"),
        ("service", "key"),
        ("client", "secret"),
        ("session", "token"),
        ("bearer", "token"),
    ];
    const NON_SECRET_TOKEN_METRIC_SUFFIXES: &[&str] = &[
        "count", "len", "length", "size", "limit", "max", "min", "budget", "index", "offset",
        "ttl", "timeout", "type", "kind",
    ];

    let segments: Vec<&str> = lowered
        .split(['_', '-'])
        .filter(|seg| !seg.is_empty())
        .collect();
    if segments.is_empty() {
        return false;
    }

    if segments.iter().any(|seg| {
        SENSITIVE_SEGMENTS.contains(seg)
            || seg.starts_with("credential")
            || seg.starts_with("password")
            || seg.starts_with("passwd")
            || (seg.starts_with("secret") && *seg != "secretary")
    }) {
        return true;
    }

    if segments
        .windows(2)
        .any(|pair| SENSITIVE_ADJACENT_PAIRS.contains(&(pair[0], pair[1])))
    {
        return true;
    }

    // 连字符敏感 HTTP 头名模式覆盖 `*-Auth*`（排除 author/authored/authority 等普通词）与 `*-Key`
    if lowered.contains('-') {
        if segments.iter().any(|seg| {
            *seg == "auth"
                || *seg == "authn"
                || *seg == "authz"
                || (seg.starts_with("auth") && !seg.starts_with("author"))
        }) {
            return true;
        }
        if segments
            .last()
            .is_some_and(|&last| last == "key" || last == "keys")
        {
            return true;
        }
    }

    if segments
        .iter()
        .any(|&seg| seg == "token" || seg == "tokens")
    {
        let last_is_metric = segments
            .last()
            .is_some_and(|last| NON_SECRET_TOKEN_METRIC_SUFFIXES.contains(last));
        if !last_is_metric {
            return true;
        }
    }

    false
}

pub(super) fn is_authorization_header_key(raw_key: &[u8]) -> bool {
    if raw_key.eq_ignore_ascii_case(b"authorization")
        || raw_key.eq_ignore_ascii_case(b"proxy-authorization")
        || raw_key.eq_ignore_ascii_case(b"proxy_authorization")
    {
        return true;
    }
    let lowered: String = raw_key
        .iter()
        .map(|&b| (b as char).to_ascii_lowercase())
        .collect();
    lowered.ends_with("-authorization") || lowered.ends_with("_authorization")
}

/// 判定是否为 HTTP 整行整值脱敏敏感头（`Authorization:`、`Proxy-Authorization:`、`Cookie:`、`Set-Cookie:` 等）
pub(super) fn is_full_line_sensitive_header_key(raw_key: &[u8]) -> bool {
    is_authorization_header_key(raw_key)
        || raw_key.eq_ignore_ascii_case(b"cookie")
        || raw_key.eq_ignore_ascii_case(b"set-cookie")
        || raw_key.eq_ignore_ascii_case(b"set_cookie")
}

/// 将 URL 编码字符串中的 ASCII `%XX` 百分号序列轻量解码（用于识别 `access%5Ftoken` 或 `%3A` 等编码绕过）
pub(crate) fn percent_decode_ascii_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 判定 URL 查询参数/片段键名是否属于敏感认证参数（与 `is_sensitive_key_name` 同源，
/// 并统一覆盖 `auth`/`sig`/`signature`/`pwd`/`pass`/`pat`/`jwt`/`sas`/`oauth` 等 URL 专用认证键，
/// 供列表脱敏、请求校验与同步诊断输出共享同一套规则）
pub(crate) fn is_sensitive_url_query_key(raw_key: &str) -> bool {
    let decoded = percent_decode_ascii_lossy(raw_key.trim());
    let trimmed = decoded.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if is_sensitive_key_name(trimmed.as_bytes()) {
        return true;
    }
    let lowered = trimmed.to_ascii_lowercase();
    const URL_EXACT_AUTH_KEYS: &[&str] = &[
        "auth",
        "authn",
        "authz",
        "sig",
        "signature",
        "pwd",
        "pass",
        "pat",
        "jwt",
        "bearer",
        "access_key",
        "accesskey",
        "access-key",
        "sas",
        "oauth",
        "x-amz-signature",
        "x-amz-credential",
        "x-amz-security-token",
        "x-goog-signature",
        "x-goog-credential",
    ];
    if URL_EXACT_AUTH_KEYS.contains(&lowered.as_str()) {
        return true;
    }
    const URL_AUTH_SUFFIXES: &[&str] = &[
        "sig",
        "signature",
        "auth",
        "authn",
        "authz",
        "pwd",
        "pass",
        "pat",
        "jwt",
    ];
    for &suffix in URL_AUTH_SUFFIXES {
        if let Some(prefix) = lowered.strip_suffix(suffix) {
            if !prefix.is_empty() && (prefix.ends_with('_') || prefix.ends_with('-')) {
                return true;
            }
        }
    }
    false
}

/// 判定是否为敏感 HTTP 请求/响应头（覆盖 `Authorization`/`Proxy-Authorization`/`Cookie`/`Set-Cookie`/`X-*` 及连字符敏感头）
pub(super) fn is_sensitive_http_header_key(raw_key: &[u8]) -> bool {
    if is_full_line_sensitive_header_key(raw_key) {
        return true;
    }
    let starts_with_x_header = raw_key.len() > 2
        && raw_key[0].eq_ignore_ascii_case(&b'x')
        && matches!(raw_key[1], b'-' | b'_');
    starts_with_x_header || raw_key.contains(&b'-')
}
