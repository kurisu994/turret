//! 前后端 IPC 契约数据结构、诊断脱敏边界与异步引导命令

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::platform::{self, AuthMode, PathResolutionMode, PlatformTarget};
use crate::thresholds;

pub use crate::ipc_m11::*;

/// 冷启动 Git 版本探测超时上限（毫秒），避免阻塞应用冷启动首帧
pub const GIT_PROBE_TIMEOUT_MS: u64 = 1_500;

/// 统一默认主窗口布局常量（与前端和共享契约金样同源）
pub const DEFAULT_LAYOUT_VERSION: u32 = 1;
pub const DEFAULT_LAYOUT_WIDTH: u32 = 1_280;
pub const DEFAULT_LAYOUT_HEIGHT: u32 = 800;
pub const DEFAULT_SIDEBAR_WIDTH: u32 = 240;
pub const DEFAULT_RIGHT_PANEL_WIDTH: u32 = 480;
pub const DEFAULT_WORKING_COPY_COMPOSER_RATIO: f64 = 0.28;

/// 三栏比例默认契约与最小窗口防裁切约束（240 / 560 / 480 -> 0.1875 / 0.4375 / 0.375）
pub const DEFAULT_SIDEBAR_RATIO: f64 = 0.1875;
pub const DEFAULT_MIDDLE_RATIO: f64 = 0.4375;
pub const DEFAULT_RIGHT_RATIO: f64 = 0.375;
pub const MIN_WINDOW_WIDTH: u32 = 900;
pub const MIN_SIDEBAR_WIDTH: u32 = 160;
pub const MIN_MIDDLE_WIDTH: u32 = 280;
pub const MIN_RIGHT_PANEL_WIDTH: u32 = 260;
pub const SPLITTER_TOTAL_WIDTH: u32 = 2;

/// 细分结构化 IPC 错误码
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum AppErrorCode {
    NotImplemented,
    ExternalLock,
    StaleState,
    RepoConflict,
    AuthFailed,
    HookFailed,
    GitCliFailed,
    Cancelled,
    InvalidInput,
    IoError,
    SerializationError,
    Internal,
}

/// 跨边界统一错误响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    pub code: AppErrorCode,
    pub message: String,
    pub retryable: bool,
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_state_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_index_version: Option<u64>,
}

/// 对错误消息与 stderr 诊断文本执行统一凭据脱敏（屏蔽 Bearer/Basic、URL 凭据、环境变量/自定义认证头键值对、JSON 凭据与常见令牌前缀）
pub fn sanitize_diagnostic(raw: &str) -> String {
    let step1 = redact_url_credentials(raw);
    let step2 = redact_auth_schemes(&step1);
    let step3 = redact_kv_secrets(&step2);
    redact_token_prefixes(&step3)
}

/// 对嵌套结构化错误详情（`serde_json::Value`）执行递归脱敏：
/// 1. 任意字符串值均经过 `sanitize_diagnostic`；
/// 2. 对象的敏感键（含下划线环境变量名与自定义认证头名）对应的字符串值统一替换为 `[REDACTED]`。
pub fn sanitize_json_value(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => serde_json::Value::String(sanitize_diagnostic(&text)),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(sanitize_json_value).collect())
        }
        serde_json::Value::Object(map) => {
            let mut sanitized = serde_json::Map::with_capacity(map.len());
            for (key, val) in map {
                let is_secret_field = is_sensitive_key_name(key.as_bytes());
                let next_val = if is_secret_field {
                    match val {
                        serde_json::Value::Null => serde_json::Value::Null,
                        serde_json::Value::Bool(b) => serde_json::Value::Bool(b),
                        serde_json::Value::String(s) if s.is_empty() => {
                            serde_json::Value::String(String::new())
                        }
                        serde_json::Value::String(_) | serde_json::Value::Number(_) => {
                            serde_json::Value::String("[REDACTED]".to_string())
                        }
                        other => sanitize_json_value(other),
                    }
                } else {
                    sanitize_json_value(val)
                };
                sanitized.insert(key, next_val);
            }
            serde_json::Value::Object(sanitized)
        }
        other => other,
    }
}

fn is_url_userinfo_terminator(byte: u8) -> bool {
    matches!(
        byte,
        b'/' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b' ' | b'\t' | b'\r' | b'\n'
    )
}

fn redact_url_credentials(input: &str) -> String {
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

fn is_word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || (!bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_')
}

fn is_key_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// 判定完整键名（支持下划线环境变量名、连字符 HTTP 自定义认证头与驼峰 JSON 字段名）是否属于敏感凭据键
fn is_sensitive_key_name(raw_key: &[u8]) -> bool {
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

fn is_authorization_header_key(raw_key: &[u8]) -> bool {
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
fn is_full_line_sensitive_header_key(raw_key: &[u8]) -> bool {
    is_authorization_header_key(raw_key)
        || raw_key.eq_ignore_ascii_case(b"cookie")
        || raw_key.eq_ignore_ascii_case(b"set-cookie")
        || raw_key.eq_ignore_ascii_case(b"set_cookie")
}

/// 判定是否为敏感 HTTP 请求/响应头（覆盖 `Authorization`/`Proxy-Authorization`/`Cookie`/`Set-Cookie`/`X-*` 及连字符敏感头）
fn is_sensitive_http_header_key(raw_key: &[u8]) -> bool {
    if is_full_line_sensitive_header_key(raw_key) {
        return true;
    }
    let starts_with_x_header = raw_key.len() > 2
        && raw_key[0].eq_ignore_ascii_case(&b'x')
        && matches!(raw_key[1], b'-' | b'_');
    starts_with_x_header || raw_key.contains(&b'-')
}

/// 识别起始位置处的完整脱敏占位符，保证重复调用 `sanitize_diagnostic` 严格幂等且绝不残留多余 `]`
fn match_redacted_placeholder(bytes: &[u8], start: usize) -> Option<usize> {
    const PLACEHOLDERS: &[&[u8]] = &[b"[REDACTED_TOKEN]", b"[REDACTED_KEY]", b"[REDACTED]"];
    for &placeholder in PLACEHOLDERS {
        if bytes[start..].starts_with(placeholder) {
            return Some(placeholder.len());
        }
    }
    None
}

/// 判定认证方案是否为多参数形式（如 `Digest` / `AWS4-HMAC-SHA256` / `OAuth` / `Hawk` 等），需整值脱敏至行尾
fn is_multi_param_auth_scheme(tok: &[u8]) -> bool {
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
fn is_auth_scheme_prefix(tok: &[u8]) -> bool {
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
fn is_kv_assignment_token(tok: &[u8]) -> bool {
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
fn is_colon_header_or_label_at(bytes: &[u8], start: usize) -> bool {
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
fn is_spaced_kv_assignment_at(bytes: &[u8], start: usize) -> bool {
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
enum EnclosingBoundary {
    None,
    Byte(u8),
    EscapedDoubleQuote,
}

/// 检测当前键起始位置 `idx` 是否处于未闭合括号、外层双/单引号或转义双引号 `\"...\"` 字符串内
fn detect_enclosing_delimiter(bytes: &[u8], idx: usize) -> EnclosingBoundary {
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
fn consume_full_line_header_value(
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
fn scan_header_quoted_token(bytes: &[u8], start: usize) -> usize {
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
fn consume_sensitive_http_header_value(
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

fn redact_auth_schemes(input: &str) -> String {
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

fn redact_kv_secrets(input: &str) -> String {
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

fn is_token_body_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn redact_token_prefixes(input: &str) -> String {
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

impl AppError {
    /// 构造未实现功能的显式错误，附带功能名与计划波次
    pub fn not_implemented(feature: impl Into<String>, planned_wave: impl Into<String>) -> Self {
        let feature = feature.into();
        let planned_wave = planned_wave.into();
        Self {
            code: AppErrorCode::NotImplemented,
            message: format!(
                "Feature '{feature}' is not implemented yet (planned for wave {planned_wave})"
            ),
            retryable: false,
            details: Some(serde_json::json!({
                "feature": feature,
                "plannedWave": planned_wave,
            })),
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造外部进程持有 Git 锁的可重试错误
    pub fn external_lock(message: impl Into<String>, lock_path: Option<String>) -> Self {
        Self {
            code: AppErrorCode::ExternalLock,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: lock_path
                .map(|path| sanitize_json_value(serde_json::json!({ "lockPath": path }))),
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造预期版本过期错误并附带最新版本号
    pub fn stale_state(
        message: impl Into<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        Self {
            code: AppErrorCode::StaleState,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: None,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造仓库冲突阻塞错误
    pub fn repo_conflict(
        message: impl Into<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        Self {
            code: AppErrorCode::RepoConflict,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造凭据或远端认证失败错误（经脱敏边界）
    pub fn auth_failed(message: impl Into<String>, stderr: Option<String>) -> Self {
        let sanitized_stderr = stderr.map(|s| sanitize_diagnostic(&s));
        Self {
            code: AppErrorCode::AuthFailed,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: sanitized_stderr.map(|s| serde_json::json!({ "stderr": s })),
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造本地 Git Hook 失败错误（经脱敏边界并可附带重扫版本）
    pub fn hook_failed(
        message: impl Into<String>,
        exit_code: Option<i32>,
        stderr: Option<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        let sanitized_stderr = stderr.map(|s| sanitize_diagnostic(&s));
        let details = if exit_code.is_some() || sanitized_stderr.is_some() {
            Some(serde_json::json!({
                "exitCode": exit_code,
                "stderr": sanitized_stderr,
            }))
        } else {
            None
        };
        Self {
            code: AppErrorCode::HookFailed,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造参数校验错误
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::InvalidInput,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造 Git CLI 执行失败错误（强制经过诊断脱敏边界，并可附带操作 ID 与重扫版本）
    pub fn git_error(
        message: impl Into<String>,
        exit_code: Option<i32>,
        stderr: Option<String>,
        operation_id: Option<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        let sanitized_message = sanitize_diagnostic(&message.into());
        let sanitized_stderr = stderr.map(|s| sanitize_diagnostic(&s));
        let details = if exit_code.is_some() || sanitized_stderr.is_some() {
            Some(serde_json::json!({
                "exitCode": exit_code,
                "stderr": sanitized_stderr,
            }))
        } else {
            None
        };
        Self {
            code: AppErrorCode::GitCliFailed,
            message: sanitized_message,
            retryable: false,
            details,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造操作被用户取消的可重试状态错误（并可附带重扫版本）
    pub fn cancelled(
        operation_id: Option<String>,
        message: impl Into<String>,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        Self {
            code: AppErrorCode::Cancelled,
            message: sanitize_diagnostic(&message.into()),
            retryable: true,
            details: None,
            operation_id,
            latest_state_version,
            latest_index_version,
        }
    }

    /// 构造本地文件系统 IO 错误
    pub fn io_error(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::IoError,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造序列化或反序列化错误
    pub fn serialization_error(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::SerializationError,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 构造内部不可预期错误
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self {
            code: AppErrorCode::Internal,
            message: sanitize_diagnostic(&message.into()),
            retryable: false,
            details: None,
            operation_id: None,
            latest_state_version: None,
            latest_index_version: None,
        }
    }

    /// 为失败/取消终态补充重扫后的最新仓库版本
    pub fn with_latest_versions(
        mut self,
        latest_state_version: Option<u64>,
        latest_index_version: Option<u64>,
    ) -> Self {
        self.latest_state_version = latest_state_version;
        self.latest_index_version = latest_index_version;
        self
    }

    /// 附加经递归凭据脱敏的结构化错误详情
    pub fn with_sanitized_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(sanitize_json_value(details));
        self
    }

    /// 对当前 `AppError` 的消息与嵌套 `details` 执行统一脱敏兜底
    pub fn sanitize(mut self) -> Self {
        self.message = sanitize_diagnostic(&self.message);
        self.details = self.details.map(sanitize_json_value);
        self
    }
}

/// 仓库 HEAD 引用状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HeadKind {
    Normal,
    Unborn,
    Detached,
}

/// 仓库正在进行的合并/变基等状态机类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum RepoOperationKind {
    None,
    Merging,
    Rebasing,
    CherryPicking,
    Reverting,
}

/// 单侧文件变更状态（Index 与 Worktree 分别独立表达）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum FileChangeStatus {
    Unmodified,
    Untracked,
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Conflicted,
}

/// 工作区单文件状态条目（区分暂存区状态与工作区状态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStatusEntry {
    pub repo_path: String,
    pub display_path: String,
    pub index_status: FileChangeStatus,
    pub worktree_status: FileChangeStatus,
    pub old_path: Option<String>,
    pub is_conflicted: bool,
}

/// 后端计算的仓库可用操作权限集合（hasStagedChanges 与 canCommit 显式分离）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedActions {
    pub has_staged_changes: bool,
    pub can_commit: bool,
    pub can_stage: bool,
    pub can_unstage: bool,
    pub can_continue_operation: bool,
    pub can_skip_operation: bool,
    pub can_abort_operation: bool,
    pub can_create_branch_at_head: bool,
}

/// 单仓库状态快照（携带单调递增版本号用于前端防乱序）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSnapshot {
    pub repo_id: String,
    pub worktree_path: String,
    pub git_dir_path: String,
    pub state_version: u64,
    pub index_version: u64,
    pub head_kind: HeadKind,
    pub head_branch: Option<String>,
    pub head_oid: Option<String>,
    pub operation_kind: RepoOperationKind,
    pub operation_step: Option<u32>,
    pub operation_total: Option<u32>,
    pub conflict_count: u32,
    pub conflicted_paths: Vec<String>,
    #[serde(default)]
    pub files: Vec<FileStatusEntry>,
    pub allowed_actions: AllowedActions,
}

/// 应用窗口类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowKind {
    Main,
    Bookmarks,
}

/// 按当前视口宽度解析出的三栏精确像素宽度（三栏与分隔线之和严格等于视口宽度，防 900px 窗口裁切）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutColumnWidths {
    pub sidebar_width: u32,
    pub middle_width: u32,
    pub right_width: u32,
    pub splitter_width: u32,
}

/// 窗口与三栏/提交面板分割比例持久化快照
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutSnapshot {
    pub version: u32,
    pub repo_id: Option<String>,
    pub window_kind: WindowKind,
    pub display_id: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub sidebar_width: u32,
    pub right_panel_width: u32,
    pub sidebar_ratio: f64,
    pub middle_ratio: f64,
    pub right_ratio: f64,
    pub working_copy_composer_ratio: f64,
    /// 可选单调写入序号（用于拦截乱序晚到的旧保存请求；None 表示兼容未启用序号的旧调用且不序列化）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_sequence: Option<u64>,
    /// 可选写入方实例标识（用于多窗口乐观并发控制；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_id: Option<String>,
    /// 可选单调写入代次（跨窗口接管时必须严格递增；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_epoch: Option<u64>,
    /// 可选读取基线写入方标识（声明本次保存基于的已确认磁盘版本 writerId；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_writer_id: Option<String>,
    /// 可选读取基线写入代次（声明本次保存基于的已确认磁盘版本 writeEpoch；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_epoch: Option<u64>,
    /// 可选读取基线写入序号（声明本次保存基于的已确认磁盘版本 writeSequence；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_sequence: Option<u64>,
}

impl LayoutSnapshot {
    /// 生成主窗口默认布局快照（与共享契约常量同源）
    pub fn default_main() -> Self {
        Self {
            version: DEFAULT_LAYOUT_VERSION,
            repo_id: None,
            window_kind: WindowKind::Main,
            display_id: None,
            x: 0,
            y: 0,
            width: DEFAULT_LAYOUT_WIDTH,
            height: DEFAULT_LAYOUT_HEIGHT,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            right_panel_width: DEFAULT_RIGHT_PANEL_WIDTH,
            sidebar_ratio: DEFAULT_SIDEBAR_RATIO,
            middle_ratio: DEFAULT_MIDDLE_RATIO,
            right_ratio: DEFAULT_RIGHT_RATIO,
            working_copy_composer_ratio: DEFAULT_WORKING_COPY_COMPOSER_RATIO,
            write_sequence: None,
            writer_id: None,
            write_epoch: None,
            expected_base_writer_id: None,
            expected_base_epoch: None,
            expected_base_sequence: None,
        }
    }

    /// 校验三栏比例是否均为有限正数且归一化后之和接近 1.0
    pub fn has_valid_column_ratios(&self) -> bool {
        let valid_values = self.sidebar_ratio.is_finite()
            && self.middle_ratio.is_finite()
            && self.right_ratio.is_finite()
            && self.sidebar_ratio > 0.0
            && self.middle_ratio > 0.0
            && self.right_ratio > 0.0;
        if !valid_values {
            return false;
        }
        let sum = self.sidebar_ratio + self.middle_ratio + self.right_ratio;
        (sum - 1.0).abs() <= 1e-6
    }

    /// 对三栏比例执行安全校验与归一化；遇到非有限或非正值时回退到默认比例
    pub fn normalized_column_ratios(&self) -> (f64, f64, f64) {
        if self.sidebar_ratio.is_finite()
            && self.middle_ratio.is_finite()
            && self.right_ratio.is_finite()
            && self.sidebar_ratio > 0.0
            && self.middle_ratio > 0.0
            && self.right_ratio > 0.0
        {
            let sum = self.sidebar_ratio + self.middle_ratio + self.right_ratio;
            if sum.is_finite() && sum > 0.0 {
                return (
                    self.sidebar_ratio / sum,
                    self.middle_ratio / sum,
                    self.right_ratio / sum,
                );
            }
        }
        (
            DEFAULT_SIDEBAR_RATIO,
            DEFAULT_MIDDLE_RATIO,
            DEFAULT_RIGHT_RATIO,
        )
    }

    /// 根据视口宽度按比例换算三栏像素宽度并施加最小宽度钳位（`viewport_width >= 900` 时绝不裁切右栏）
    pub fn resolve_column_widths(&self, viewport_width: u32) -> LayoutColumnWidths {
        let (r_side, _r_mid, r_right) = self.normalized_column_ratios();
        let splitter_width = SPLITTER_TOTAL_WIDTH.min(viewport_width);
        let available = viewport_width.saturating_sub(splitter_width);
        let min_total = MIN_SIDEBAR_WIDTH + MIN_MIDDLE_WIDTH + MIN_RIGHT_PANEL_WIDTH;

        if available < min_total {
            let side = ((available as f64) * r_side).round() as u32;
            let side = side.min(available);
            let right = ((available as f64) * r_right).round() as u32;
            let right = right.min(available.saturating_sub(side));
            let middle = available.saturating_sub(side).saturating_sub(right);
            return LayoutColumnWidths {
                sidebar_width: side,
                middle_width: middle,
                right_width: right,
                splitter_width,
            };
        }

        let extra = available - min_total;
        let raw_side = ((available as f64) * r_side).round() as u32;
        let raw_right = ((available as f64) * r_right).round() as u32;
        let want_side = raw_side.saturating_sub(MIN_SIDEBAR_WIDTH);
        let want_right = raw_right.saturating_sub(MIN_RIGHT_PANEL_WIDTH);

        let (side_extra, right_extra) = if want_side + want_right <= extra {
            (want_side, want_right)
        } else {
            let total_want = (want_side + want_right) as f64;
            let scaled_side = ((extra as f64) * (want_side as f64) / total_want).round() as u32;
            let scaled_side = scaled_side.min(extra);
            let scaled_right = extra - scaled_side;
            (scaled_side, scaled_right)
        };
        let mid_extra = extra - side_extra - right_extra;

        LayoutColumnWidths {
            sidebar_width: MIN_SIDEBAR_WIDTH + side_extra,
            middle_width: MIN_MIDDLE_WIDTH + mid_extra,
            right_width: MIN_RIGHT_PANEL_WIDTH + right_extra,
            splitter_width,
        }
    }
}

/// Diff 内容展现类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffKind {
    Text,
    Image,
    ModeOnly,
    RenameOnly,
    Binary,
}

/// Diff 比较基准
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffBasis {
    Unstaged,
    Staged,
    Commit,
}

/// 大体积 Diff 触发摘要模式的阈值原因
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffTruncatedReason {
    MaxLines,
    MaxBytes,
    MaxLineChars,
}

/// 文本 Diff 行类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffLineKind {
    Context,
    Addition,
    Deletion,
    NoNewline,
}

/// 文本 Diff 单行结构（含原始旧新行号与稳定 hunkId）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub hunk_id: String,
    pub old_line_number: Option<u32>,
    pub new_line_number: Option<u32>,
    pub content: String,
}

/// 分块切片定位元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffChunkSlice {
    pub hunk_id: String,
    pub hunk_index: u32,
    pub chunk_index: u32,
    pub total_chunks: u32,
    pub offset_lines: usize,
    pub offset_bytes: usize,
    pub line_count: usize,
    pub byte_size: usize,
}

/// 单侧图片预览元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSideMetadata {
    pub fingerprint: String,
    pub preview_handle: Option<String>,
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub format: String,
}

/// 图片 Diff 两侧对比元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDiffMetadata {
    pub old_side: Option<ImageSideMetadata>,
    pub new_side: Option<ImageSideMetadata>,
}

/// 向前端公开的 Diff 体积保护阈值配置
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffThresholds {
    pub max_diff_lines: usize,
    pub max_diff_bytes: usize,
    pub max_diff_line_chars: usize,
    pub diff_chunk_max_lines: usize,
    pub diff_chunk_max_bytes: usize,
}

/// 请求单文件或单 Hunk Diff 的入参
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRequest {
    pub repo_id: String,
    pub repo_path: String,
    pub basis: DiffBasis,
    pub ignore_whitespace: bool,
    pub state_version: u64,
    pub index_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_oid: Option<String>,
}

/// 单文件 Diff 响应（含行号、hunkId、分块定位及图片两侧预览元数据）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffResponse {
    pub repo_id: String,
    pub repo_path: String,
    pub display_path: String,
    pub basis: DiffBasis,
    pub kind: DiffKind,
    pub state_version: u64,
    pub index_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub ignore_whitespace: bool,
    pub source_fingerprint: String,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub max_line_chars: usize,
    pub summary_only: bool,
    pub truncated_reasons: Vec<DiffTruncatedReason>,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub hunk_count: u32,
    pub chunk_index: u32,
    pub total_chunks: u32,
    pub offset_lines: usize,
    pub offset_bytes: usize,
    #[serde(default)]
    pub lines: Vec<DiffLine>,
    #[serde(default)]
    pub chunks: Vec<DiffChunkSlice>,
    pub content_text: Option<String>,
    pub image_diff: Option<ImageDiffMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_oid: Option<String>,
}

/// 暂存指定路径请求 DTO（绑定操作标识与写前预期版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagePathsRequest {
    pub repo_id: String,
    pub paths: Vec<String>,
    pub operation_id: String,
    pub expected_state_version: u64,
    pub expected_index_version: u64,
}

/// 取消暂存指定路径请求 DTO（绑定操作标识与写前预期版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnstagePathsRequest {
    pub repo_id: String,
    pub paths: Vec<String>,
    pub operation_id: String,
    pub expected_state_version: u64,
    pub expected_index_version: u64,
}

/// 执行 Git 提交请求 DTO（绑定操作标识与写前预期版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitRequest {
    pub repo_id: String,
    pub subject: String,
    pub body: String,
    pub amend: bool,
    pub no_verify: bool,
    pub operation_id: String,
    pub expected_state_version: u64,
    pub expected_index_version: u64,
}

/// AI 生成提交模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiCommitMode {
    Normal,
    Amend,
}

/// AI 生成 Commit Message 请求 DTO（冻结 1:1 requestId/operationId、草稿修订号与可选配置版本/端点绑定）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiGenerateCommitRequest {
    pub repo_id: String,
    pub request_id: String,
    pub operation_id: String,
    pub index_version: u64,
    pub commit_mode: AiCommitMode,
    pub base_oid: Option<String>,
    pub draft_revision: u64,
    /// 可选绑定的已确认 AI 配置版本号（生产生成入口校验与当前进程级 active 一致；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_version: Option<u64>,
    /// 可选绑定的预期 AI 端点 Base URL（与当前进程级 active 端点一致；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_url: Option<String>,
    /// 可选绑定的预期 AI 模型名称（与当前进程级 active 模型一致；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_model: Option<String>,
}

/// IPC 连通性探测请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingRequest {
    pub nonce: String,
}

/// IPC 连通性探测响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResponse {
    pub pong: String,
    pub nonce: String,
    pub server_time_ms: u64,
    pub platform: PlatformTarget,
}

/// 应用启动引导信息
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppBootstrapResponse {
    pub app_name: String,
    pub app_version: String,
    pub platform: PlatformTarget,
    pub arch: String,
    pub app_data_dir: String,
    pub default_layout: LayoutSnapshot,
    pub diff_thresholds: DiffThresholds,
    pub git_available: bool,
    pub git_version: Option<String>,
}

/// Tauri Channel 流式帧联合体
/// 关联规则：每次流式任务绑定唯一的 `(requestId, operationId)` 组合，
/// 所有 `Delta` / `Completed` / `Failed` / `Cancelled` 帧必须同时携带两者且保持 `seq` 严格递增。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IpcStreamFrame {
    #[serde(rename_all = "camelCase")]
    Progress {
        operation_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        seq: u64,
        phase: String,
        percent: Option<u8>,
        message: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Delta {
        request_id: String,
        operation_id: String,
        seq: u64,
        chunk: String,
    },
    #[serde(rename_all = "camelCase")]
    Completed {
        request_id: String,
        operation_id: String,
        seq: u64,
        state_version: u64,
    },
    #[serde(rename_all = "camelCase")]
    Failed {
        request_id: String,
        operation_id: String,
        seq: u64,
        error: AppError,
    },
    #[serde(rename_all = "camelCase")]
    Cancelled {
        request_id: String,
        operation_id: String,
        seq: u64,
    },
}

/// 带仓库与版本上下文的通用事件信封
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcEventEnvelope<T = serde_json::Value> {
    pub event_name: String,
    pub repo_id: Option<String>,
    pub state_version: Option<u64>,
    pub seq: u64,
    pub payload: T,
}

async fn probe_git_version_async(target: PlatformTarget) -> (bool, Option<String>) {
    let env_state = crate::env_fix::EnvFixState::shared().clone();
    let runner = crate::env_fix::ProcessRunner::new(env_state.clone());
    let std_cmd = build_git_version_probe_command(&env_state, target);

    match runner
        .run_command(
            std_cmd,
            None,
            Some(Duration::from_millis(GIT_PROBE_TIMEOUT_MS)),
        )
        .await
    {
        Ok(output) if output.success => {
            let text = output.stdout_lossy().trim().to_string();
            let version = if text.is_empty() { None } else { Some(text) };
            (true, version)
        }
        _ => (false, None),
    }
}

fn build_git_version_probe_command(
    env_state: &crate::env_fix::EnvFixState,
    target: PlatformTarget,
) -> std::process::Command {
    let program = env_state.resolve_git_program_os(None);
    let spec = platform::build_git_command_spec(
        target,
        None,
        &["--version"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let os_spec = platform::OsCommandSpec {
        program,
        args: spec
            .args
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect(),
        cwd: None,
        policy: spec.policy,
    };
    platform::build_std_command_os(&os_spec)
}

/// IPC 基础连通性探测命令
pub fn ping(request: PingRequest) -> Result<PingResponse, AppError> {
    let server_time_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);

    Ok(PingResponse {
        pong: "pong".to_string(),
        nonce: request.nonce,
        server_time_ms,
        platform: platform::current_platform(),
    })
}

/// 可测试的异步引导核心逻辑：显式要求合法的应用数据目录，绝不静默回退到相对路径 `.turret-data`
pub async fn app_bootstrap_with_data_dir(
    app_data_dir: Result<PathBuf, String>,
) -> Result<AppBootstrapResponse, AppError> {
    let resolved_dir = app_data_dir.map_err(|err| {
        AppError::io_error(format!(
            "Failed to resolve application data directory: {err}"
        ))
    })?;

    if resolved_dir.as_os_str().is_empty() {
        return Err(AppError::io_error(
            "Resolved application data directory path is empty",
        ));
    }

    crate::env_fix::EnvFixState::shared().ensure_background_refresh(Duration::from_secs(5));

    let target = platform::current_platform();
    let (git_available, git_version) = probe_git_version_async(target).await;

    Ok(AppBootstrapResponse {
        app_name: "Turret".to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        platform: target,
        arch: std::env::consts::ARCH.to_string(),
        app_data_dir: resolved_dir.to_string_lossy().into_owned(),
        default_layout: LayoutSnapshot::default_main(),
        diff_thresholds: thresholds::current_diff_thresholds(),
        git_available,
        git_version,
    })
}

/// 应用冷启动基础环境与默认配置引导命令（异步非阻塞主线程，含超时 Git 探测）
pub async fn app_bootstrap(app: tauri::AppHandle) -> Result<AppBootstrapResponse, AppError> {
    let app_data_dir = app.path().app_data_dir().map_err(|err| err.to_string());
    app_bootstrap_with_data_dir(app_data_dir).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_diagnostic_redacts_all_credential_patterns() {
        let samples = [
            "fatal: unable to access 'https://alice:s3cr3tPass@github.com/org/repo.git/': 403",
            "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def",
            "http header Basic dXNlcjpwYXNz failed",
            "remote error token=tok_live_123456 and password=\"p@ss!word\" and api_key: secret_val",
            "OpenAI key sk-proj-1234567890abcdef rejected",
            "GitHub token ghp_1234567890abcdefghij1234 and github_pat_11ABCDEF1234567890",
        ];

        let sensitive_literals = [
            "s3cr3tPass",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def",
            "dXNlcjpwYXNz",
            "tok_live_123456",
            "p@ss!word",
            "secret_val",
            "sk-proj-1234567890abcdef",
            "ghp_1234567890abcdefghij1234",
            "github_pat_11ABCDEF1234567890",
        ];

        for sample in samples {
            let err = AppError::git_error(
                sample,
                Some(128),
                Some(sample.to_string()),
                Some("op-git-sanitize".to_string()),
                Some(11),
                Some(4),
            );
            assert_eq!(err.code, AppErrorCode::GitCliFailed);
            assert_eq!(err.operation_id.as_deref(), Some("op-git-sanitize"));
            assert_eq!(err.latest_state_version, Some(11));
            assert_eq!(err.latest_index_version, Some(4));
            let stderr_text = err
                .details
                .as_ref()
                .and_then(|d| d.get("stderr"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            for secret in sensitive_literals {
                assert!(
                    !err.message.contains(secret),
                    "Secret {secret} leaked in err.message: {}",
                    err.message
                );
                assert!(
                    !stderr_text.contains(secret),
                    "Secret {secret} leaked in stderr: {stderr_text}"
                );
            }
        }
    }

    #[test]
    fn sanitize_diagnostic_redacts_json_credentials_and_spaced_assignments() {
        let json_payload = r#"{"token": "tok_json_1", "password" : "pw_json_2", "apiKey": "ak_json_3", "api_key" : 'ak_json_4', "secret": "sec_json_5", "clientSecret": "cs_json_6", "authorization": "Bearer jwt_json_7", "accessToken": "at_json_8", "refreshToken": "rt_json_9", \"token\": \"tok_esc_10\"}"#;
        let cleaned_json = sanitize_diagnostic(json_payload);
        for secret in [
            "tok_json_1",
            "pw_json_2",
            "ak_json_3",
            "ak_json_4",
            "sec_json_5",
            "cs_json_6",
            "jwt_json_7",
            "at_json_8",
            "rt_json_9",
            "tok_esc_10",
        ] {
            assert!(
                !cleaned_json.contains(secret),
                "JSON secret {secret} leaked in: {cleaned_json}"
            );
        }

        let spaced = "token = tok_eq_1 password = \"pw_eq_2\" api_key = ak_eq_3 apiKey : 'ak_colon_4' secret = sec_eq_5 authorization = Token auth_eq_6 tokenizer = safe_word token_count = 7";
        let cleaned_spaced = sanitize_diagnostic(spaced);
        for secret in [
            "tok_eq_1",
            "pw_eq_2",
            "ak_eq_3",
            "ak_colon_4",
            "sec_eq_5",
            "auth_eq_6",
        ] {
            assert!(
                !cleaned_spaced.contains(secret),
                "Spaced assignment secret {secret} leaked in: {cleaned_spaced}"
            );
        }
        assert!(cleaned_spaced.contains("tokenizer = safe_word"));
        assert!(cleaned_spaced.contains("token_count = 7"));
    }

    #[test]
    fn sanitize_diagnostic_redacts_env_vars_custom_headers_at_url_and_nested_details() {
        let raw = concat!(
            "OPENAI_API_KEY=opaque_value_42 ",
            "GITHUB_TOKEN=opaque_value_42 ",
            "CUSTOM_SERVICE_SECRET=\"quoted secret 99\" ",
            "X-API-Key: custom_x_api_key_88 ",
            "X-Auth-Token: custom_x_auth_77 ",
            "X-Custom-Token: custom_hdr_66 ",
            "Proxy-Authorization: Basic cHJveHk6c2VjcmV0 ",
            "https://alice:p@ss!w0rd@git.example.com/org/repo.git ",
            "sk-live-abcdef123456"
        );
        let cleaned = sanitize_diagnostic(raw);
        for leaked in [
            "opaque_value_42",
            "quoted secret 99",
            "custom_x_api_key_88",
            "custom_x_auth_77",
            "custom_hdr_66",
            "cHJveHk6c2VjcmV0",
            "p@ss!w0rd",
            "sk-live-abcdef123456",
        ] {
            assert!(
                !cleaned.contains(leaked),
                "Sensitive value '{leaked}' leaked in: {cleaned}"
            );
        }

        let err = AppError::internal_error("failed with OPENAI_API_KEY=env_secret_123")
            .with_sanitized_details(serde_json::json!({
                "nested": {
                    "OPENAI_API_KEY": "nested_key_456",
                    "X-API-Key": "nested_hdr_789",
                    "headers": [
                        "Authorization: Bearer nested_bearer_001",
                        "GITHUB_TOKEN=nested_gh_002"
                    ],
                    "safeCount": 3,
                    "tokenizer": "safe_tok"
                }
            }));
        let err_json = serde_json::to_string(&err).expect("serialize sanitized AppError");
        for leaked in [
            "env_secret_123",
            "nested_key_456",
            "nested_hdr_789",
            "nested_bearer_001",
            "nested_gh_002",
        ] {
            assert!(
                !err_json.contains(leaked),
                "Nested detail secret '{leaked}' leaked in: {err_json}"
            );
        }
        assert!(err_json.contains("safe_tok"));
    }

    #[test]
    fn layout_snapshot_resolves_column_widths_without_overflow_at_900px() {
        let layout = LayoutSnapshot::default_main();
        assert!(layout.has_valid_column_ratios());
        assert_eq!(layout.sidebar_ratio, 0.1875);
        assert_eq!(layout.middle_ratio, 0.4375);
        assert_eq!(layout.right_ratio, 0.375);
        const {
            assert!(
                MIN_SIDEBAR_WIDTH + MIN_MIDDLE_WIDTH + MIN_RIGHT_PANEL_WIDTH + SPLITTER_TOTAL_WIDTH
                    <= 880
            );
        }

        for width in [900_u32, 1024, 1280, 1440] {
            let cols = layout.resolve_column_widths(width);
            assert!(cols.sidebar_width >= MIN_SIDEBAR_WIDTH);
            assert!(cols.middle_width >= MIN_MIDDLE_WIDTH);
            assert!(cols.right_width >= MIN_RIGHT_PANEL_WIDTH);
            assert_eq!(
                cols.sidebar_width + cols.middle_width + cols.right_width + cols.splitter_width,
                width
            );
        }
    }

    #[test]
    fn app_error_git_error_and_cancelled_carry_rescan_versions() {
        let git_err = AppError::git_error(
            "git commit failed",
            Some(128),
            Some("fatal: lock".to_string()),
            Some("op-commit-7".to_string()),
            Some(22),
            Some(11),
        );
        assert_eq!(git_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(git_err.operation_id.as_deref(), Some("op-commit-7"));
        assert_eq!(git_err.latest_state_version, Some(22));
        assert_eq!(git_err.latest_index_version, Some(11));

        let cancel_err = AppError::cancelled(
            Some("op-cancel-8".to_string()),
            "cancelled by user",
            Some(23),
            Some(12),
        );
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(cancel_err.operation_id.as_deref(), Some("op-cancel-8"));
        assert_eq!(cancel_err.latest_state_version, Some(23));
        assert_eq!(cancel_err.latest_index_version, Some(12));
    }

    #[test]
    fn app_bootstrap_with_data_dir_rejects_missing_dir_without_relative_fallback() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime must initialize");
        rt.block_on(async {
            let err = app_bootstrap_with_data_dir(Err("platform dir unavailable".to_string()))
                .await
                .expect_err("missing app_data_dir must fail explicitly");
            assert_eq!(err.code, AppErrorCode::IoError);
            assert!(!err.message.contains(".turret-data"));

            let ok = app_bootstrap_with_data_dir(Ok(std::env::temp_dir()))
                .await
                .expect("valid app_data_dir should succeed");
            assert_eq!(ok.app_name, "Turret");
            assert_eq!(ok.default_layout, LayoutSnapshot::default_main());
        });
    }

    #[test]
    fn probe_git_version_command_preserves_controlled_git_env_and_strips_others() {
        let env_state = crate::env_fix::EnvFixState::shared();
        let cmd = build_git_version_probe_command(env_state, platform::current_platform());
        assert!(cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
        }));
        assert!(cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_ASKPASS") && v == Some(std::ffi::OsStr::new(""))
        }));
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == std::ffi::OsStr::new("GIT_DIR") && v.is_none()));
    }

    #[test]
    fn sanitize_diagnostic_redacts_env_style_variants_and_hyphen_headers_without_false_positives() {
        let raw = concat!(
            "OPENAI_API_KEY=env_val_01 ",
            "OPENAI_API_KEY_PROD=env_val_02 ",
            "MY_SECRET_V2=env_val_03 ",
            "GITHUB_TOKEN_BACKUP=env_val_04 ",
            "DB_PASSWORD_PRIMARY=env_val_05 ",
            "SVC_PASSWD_2=env_val_06 ",
            "CLOUD_CREDENTIAL_STAGING=env_val_07 ",
            "X-Api-Key: hdr_val_08 ",
            "X-Auth-Token: hdr_val_09 ",
            "X-Custom-Secret-Header: hdr_val_10 ",
            "X-Api-Key-Prod: hdr_val_11 ",
            "X-Auth-Token: Token hdr_scheme_val_12 ",
            "tokenize=safe_tokenize_val ",
            "keyboard=us_qwerty ",
            "keyboard_layout=colemak ",
            "token_count=42 ",
            "MAX_TOKEN_LIMIT=8192"
        );
        let cleaned = sanitize_diagnostic(raw);

        for secret in [
            "env_val_01",
            "env_val_02",
            "env_val_03",
            "env_val_04",
            "env_val_05",
            "env_val_06",
            "env_val_07",
            "hdr_val_08",
            "hdr_val_09",
            "hdr_val_10",
            "hdr_val_11",
            "hdr_scheme_val_12",
        ] {
            assert!(
                !cleaned.contains(secret),
                "Secret '{secret}' leaked in sanitized diagnostic: {cleaned}"
            );
        }

        for safe in [
            "tokenize=safe_tokenize_val",
            "keyboard=us_qwerty",
            "keyboard_layout=colemak",
            "token_count=42",
            "MAX_TOKEN_LIMIT=8192",
        ] {
            assert!(
                cleaned.contains(safe),
                "Safe text '{safe}' was falsely redacted in: {cleaned}"
            );
        }
    }

    #[test]
    fn layout_snapshot_optional_writer_fields_preserve_default_golden_json() {
        let default_json =
            serde_json::to_value(LayoutSnapshot::default_main()).expect("serialize default layout");
        let obj = default_json.as_object().expect("layout JSON object");
        assert!(!obj.contains_key("writeSequence"));
        assert!(!obj.contains_key("writerId"));
        assert!(!obj.contains_key("writeEpoch"));
        assert!(!obj.contains_key("expectedBaseWriterId"));
        assert!(!obj.contains_key("expectedBaseEpoch"));
        assert!(!obj.contains_key("expectedBaseSequence"));

        // 旧版不含基线字段的 JSON 必须向后兼容反序列化为 None
        let legacy_decoded: LayoutSnapshot =
            serde_json::from_value(default_json).expect("deserialize legacy default layout");
        assert_eq!(legacy_decoded, LayoutSnapshot::default_main());

        let mut versioned = LayoutSnapshot::default_main();
        versioned.write_sequence = Some(3);
        versioned.writer_id = Some("win-main-1".to_string());
        versioned.write_epoch = Some(2);
        versioned.expected_base_writer_id = Some("win-main-0".to_string());
        versioned.expected_base_epoch = Some(1);
        versioned.expected_base_sequence = Some(2);
        let encoded = serde_json::to_value(&versioned).expect("serialize versioned layout");
        assert_eq!(encoded["writeSequence"], serde_json::json!(3));
        assert_eq!(encoded["writerId"], serde_json::json!("win-main-1"));
        assert_eq!(encoded["writeEpoch"], serde_json::json!(2));
        assert_eq!(
            encoded["expectedBaseWriterId"],
            serde_json::json!("win-main-0")
        );
        assert_eq!(encoded["expectedBaseEpoch"], serde_json::json!(1));
        assert_eq!(encoded["expectedBaseSequence"], serde_json::json!(2));

        let decoded: LayoutSnapshot =
            serde_json::from_value(encoded).expect("deserialize versioned layout");
        assert_eq!(decoded, versioned);
    }

    #[test]
    fn ai_generate_commit_request_optional_binding_fields_preserve_backward_compatibility() {
        let legacy_json = serde_json::json!({
            "repoId": "repo-1",
            "requestId": "ai-req-legacy",
            "operationId": "op-ai-legacy",
            "indexVersion": 3,
            "commitMode": "normal",
            "baseOid": "0123456789abcdef0123456789abcdef01234567",
            "draftRevision": 1
        });
        let legacy_req: AiGenerateCommitRequest =
            serde_json::from_value(legacy_json.clone()).expect("deserialize legacy ai request");
        assert_eq!(legacy_req.config_version, None);
        assert_eq!(legacy_req.expected_base_url, None);
        assert_eq!(legacy_req.expected_model, None);
        assert_eq!(
            serde_json::to_value(&legacy_req).expect("re-serialize legacy ai request"),
            legacy_json
        );

        let bound_req = AiGenerateCommitRequest {
            repo_id: "repo-1".to_string(),
            request_id: "ai-req-bound".to_string(),
            operation_id: "op-ai-bound".to_string(),
            index_version: 5,
            commit_mode: AiCommitMode::Amend,
            base_oid: Some("abcdef0123456789abcdef0123456789abcdef01".to_string()),
            draft_revision: 2,
            config_version: Some(7),
            expected_base_url: Some("https://private.example.com/v1".to_string()),
            expected_model: Some("custom-model-v2".to_string()),
        };
        let encoded = serde_json::to_value(&bound_req).expect("serialize bound ai request");
        assert_eq!(encoded["configVersion"], serde_json::json!(7));
        assert_eq!(
            encoded["expectedBaseUrl"],
            serde_json::json!("https://private.example.com/v1")
        );
        assert_eq!(
            encoded["expectedModel"],
            serde_json::json!("custom-model-v2")
        );
        let roundtrip: AiGenerateCommitRequest =
            serde_json::from_value(encoded).expect("deserialize bound ai request");
        assert_eq!(roundtrip, bound_req);
    }

    #[test]
    fn sanitize_diagnostic_redacts_shared_key_colon_headers_hyphen_patterns_and_is_idempotent() {
        let exact_cases = [
            (
                "X-Auth-Token: SharedKey demo:YWJjZA==",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "x-auth-token: sharedkey demo:YWJjZA==",
                "x-auth-token: [REDACTED]",
            ),
            (
                "Authorization: SharedKey account:YWJjZA==",
                "Authorization: [REDACTED]",
            ),
            (
                "Proxy-Authorization: SharedKey proxyacct:YWJjZA==",
                "Proxy-Authorization: [REDACTED]",
            ),
            (
                "X-Auth-Token: SharedKeyLite liteacct:YWJjZA==",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "X-Auth-Token: SharedKey demo:YWJjZA== extra_sig:9988==",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "X-Auth-Token: [REDACTED] demo:YWJjZA==",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "X-Api-Key: SharedKey apiacct:c2VjcmV0PQ==",
                "X-Api-Key: [REDACTED]",
            ),
            (
                "X-Access-Token: CustomScheme acc:dG9rZW4=",
                "X-Access-Token: [REDACTED]",
            ),
            (
                "X-Custom-Secret: SharedKey svc:c2VjcmV0X3ZhbA==",
                "X-Custom-Secret: [REDACTED]",
            ),
            (
                "X-Service-Credential: CustomScheme cred_user:Y3JlZF9wYXNz== extra_part",
                "X-Service-Credential: [REDACTED]",
            ),
            (
                "X-Custom-Key: MyKeyScheme kid:a2V5X3ZhbA==",
                "X-Custom-Key: [REDACTED]",
            ),
            (
                "X-Service-Auth: SharedKey tenant:YXV0aF92YWw=",
                "X-Service-Auth: [REDACTED]",
            ),
            (
                "X-User-Password: my secret:p@ss&w0rd==",
                "X-User-Password: [REDACTED]",
            ),
            (
                "X-Auth-Token: Basic dXNlcjpwYXNz==",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "X-Auth-Token: Digest username=\"alice\", realm=\"api\", nonce=\"abc123\", response=\"deadbeef\"",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "X-Auth-Token: AWS4-HMAC-SHA256 Credential=AKIA1234/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=cafebabe",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                r#"{"error": "X-Auth-Token: SharedKey demo:YWJjZA==", "ok": true}"#,
                r#"{"error": "X-Auth-Token: [REDACTED]", "ok": true}"#,
            ),
            (
                r#"{"error": "Authorization: SharedKey account:YWJjZA==", "ok": true}"#,
                r#"{"error": "Authorization: [REDACTED]", "ok": true}"#,
            ),
            (
                r#"{"error": "X-Auth-Token: Digest username=\"alice\", response=\"deadbeef\"", "ok": true}"#,
                r#"{"error": "X-Auth-Token: [REDACTED]", "ok": true}"#,
            ),
            (
                r#"\"error\": \"X-Auth-Token: SharedKey demo:YWJjZA==\", \"ok\": true"#,
                r#"\"error\": \"X-Auth-Token: [REDACTED]\", \"ok\": true"#,
            ),
            (
                r#"X-Auth-Token: Digest username=\"alice\", response=\"deadbeef\""#,
                "X-Auth-Token: [REDACTED]",
            ),
            (
                r#"{"error": "token=Basic ", "ok": true}"#,
                r#"{"error": "token=[REDACTED] ", "ok": true}"#,
            ),
            (
                "failed (X-Auth-Token: SharedKey demo:YWJjZA==) status=401",
                "failed (X-Auth-Token: [REDACTED]) status=401",
            ),
            (
                "headers=[X-Auth-Token: SharedKey demo:YWJjZA==, X-Safe: ok]",
                "headers=[X-Auth-Token: [REDACTED], X-Safe: ok]",
            ),
            (
                "X-Auth-Token: SharedKey demo:YWJjZA==\nCo-authored-by: Alice <alice@example.com>\nX-Safe-Header: visible_ok",
                "X-Auth-Token: [REDACTED]\nCo-authored-by: Alice <alice@example.com>\nX-Safe-Header: visible_ok",
            ),
        ];

        let forbidden_fragments = [
            "demo:YWJjZA==",
            "account:YWJjZA==",
            "YWJjZA==",
            "demo:",
            "account:",
            "proxyacct",
            "liteacct",
            "extra_sig",
            "9988==",
            "apiacct",
            "c2VjcmV0PQ==",
            "dG9rZW4=",
            "c2VjcmV0X3ZhbA==",
            "cred_user",
            "Y3JlZF9wYXNz==",
            "extra_part",
            "a2V5X3ZhbA==",
            "YXV0aF92YWw=",
            "p@ss&w0rd==",
            "dXNlcjpwYXNz==",
            "deadbeef",
            "AKIA1234",
            "cafebabe",
        ];

        for (raw, expected) in exact_cases {
            let pass1 = sanitize_diagnostic(raw);
            let pass2 = sanitize_diagnostic(&pass1);
            let pass3 = sanitize_diagnostic(&pass2);

            assert_eq!(pass1, expected, "first redaction pass mismatch for {raw:?}");
            assert_eq!(
                pass2, pass1,
                "second redaction pass must be strictly idempotent for {raw:?}"
            );
            assert_eq!(
                pass3, pass1,
                "third redaction pass must be strictly idempotent for {raw:?}"
            );
            assert!(
                !pass1.contains("[REDACTED][REDACTED]") && !pass1.contains("[REDACTED] [REDACTED]"),
                "placeholder inflation detected in {pass1:?}"
            );
            for secret in forbidden_fragments {
                assert!(
                    !pass1.contains(secret),
                    "secret fragment {secret:?} leaked in {pass1:?} from {raw:?}"
                );
            }
        }

        // 结构化 JSON 嵌套对象同样覆盖自定义连字符敏感头键与含冒号认证头日志字符串
        let nested = sanitize_json_value(serde_json::json!({
            "X-Custom-Key": "kid:secret_key_val==",
            "X-Service-Auth": "SharedKey tenant:auth_secret==",
            "X-Service-Credential": "CustomScheme user:cred_secret==",
            "X-Custom-Secret": "svc:custom_secret==",
            "logs": [
                "X-Auth-Token: SharedKey demo:YWJjZA==",
                "Authorization: SharedKey account:YWJjZA=="
            ],
            "Co-authored-by": "Alice <alice@example.com>"
        }));
        let nested_str = serde_json::to_string(&nested).expect("serialize sanitized nested json");
        for leaked in [
            "secret_key_val==",
            "auth_secret==",
            "cred_secret==",
            "custom_secret==",
            "demo:YWJjZA==",
            "account:YWJjZA==",
            "YWJjZA==",
        ] {
            assert!(
                !nested_str.contains(leaked),
                "nested json leaked {leaked:?}: {nested_str}"
            );
        }
        assert!(nested_str.contains("Alice <alice@example.com>"));
    }

    #[test]
    fn sanitize_diagnostic_redacts_http_headers_base64_padding_multiparam_and_is_strictly_idempotent(
    ) {
        let samples = [
            "X-Auth-Token: Token YWJjZA==",
            "x-auth-token: token YWJjZA==",
            "X-Api-Key: Token YWJjZA==",
            "X-Api-Key: ApiKey c2VjcmV0PQ==",
            "X-Api-Key: CustomScheme YWJjZA==",
            "X-Api-Key: part1_secret; extra=part2_secret",
            "Authorization: Token YWJjZA==",
            "authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig==",
            "Authorization: Digest username=\"alice\", realm=\"api\", nonce=\"abc123\", response=\"deadbeef\"",
            "Authorization: AWS4-HMAC-SHA256 Credential=AKIA1234/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=cafebabe",
            "Proxy-Authorization: Basic dXNlcjpwYXNz==",
            "Cookie: session=YWJjZA==; csrftoken=csrf_secret_99",
            "Set-Cookie: sid=YWJjZA==; Path=/; HttpOnly; Secure",
            "X-Auth-Token: Token YWJjZA==\nX-Api-Key: raw_key_val\nCookie: a=1; b=2\nX-Safe-Header: visible_ok",
            "token=tok_val_1 api_key=key_val_2 [token=bracketed_3] (Bearer bearer_4)",
            "https://alice:p@ss==@example.com/v1 Basic dXNlcjpwYXNz== sk-proj-1234567890abcdef",
        ];

        let forbidden_secrets = [
            "YWJjZA==",
            "c2VjcmV0PQ==",
            "part1_secret",
            "part2_secret",
            "eyJhbGciOiJIUzI1NiJ9.payload.sig==",
            "deadbeef",
            "AKIA1234",
            "cafebabe",
            "dXNlcjpwYXNz==",
            "csrf_secret_99",
            "raw_key_val",
            "tok_val_1",
            "key_val_2",
            "bracketed_3",
            "bearer_4",
            "p@ss==",
            "sk-proj-1234567890abcdef",
        ];

        for raw in samples {
            let once = sanitize_diagnostic(raw);
            let twice = sanitize_diagnostic(&once);
            let thrice = sanitize_diagnostic(&twice);

            assert_eq!(
                twice, once,
                "sanitize_diagnostic must be strictly idempotent for {raw:?}: once={once:?}, twice={twice:?}"
            );
            assert_eq!(thrice, once, "third pass must remain identical for {raw:?}");
            assert!(
                !once.contains("[REDACTED]]")
                    || raw.contains('[') && once.contains("[[REDACTED]]")
                    || raw.contains("[token=") && once.contains("[token=[REDACTED]]"),
                "unexpected trailing bracket artifact in {once:?} from {raw:?}"
            );

            for secret in forbidden_secrets {
                assert!(
                    !once.contains(secret),
                    "secret {secret:?} leaked in {once:?} from {raw:?}"
                );
            }
        }

        // 显式核对关键整值脱敏与多行隔离
        assert_eq!(
            sanitize_diagnostic("X-Auth-Token: Token YWJjZA=="),
            "X-Auth-Token: [REDACTED]"
        );
        assert_eq!(
            sanitize_diagnostic("Authorization: Token YWJjZA=="),
            "Authorization: [REDACTED]"
        );
        assert_eq!(
            sanitize_diagnostic("Cookie: session=YWJjZA==; csrftoken=xyz"),
            "Cookie: [REDACTED]"
        );
        assert_eq!(
            sanitize_diagnostic("Set-Cookie: sid=YWJjZA==; Path=/; HttpOnly"),
            "Set-Cookie: [REDACTED]"
        );
        assert_eq!(
            sanitize_diagnostic("X-Auth-Token: Token YWJjZA==\nX-Safe: ok"),
            "X-Auth-Token: [REDACTED]\nX-Safe: ok"
        );
        assert_eq!(sanitize_diagnostic("token=[REDACTED]"), "token=[REDACTED]");
        assert_eq!(
            sanitize_diagnostic("[token=secret123]"),
            "[token=[REDACTED]]"
        );
        assert_eq!(
            sanitize_diagnostic(&sanitize_diagnostic("[token=secret123]")),
            "[token=[REDACTED]]"
        );
    }

    #[test]
    fn diff_request_and_response_optional_commit_parent_fields_preserve_m10_golden_json() {
        let legacy_req = DiffRequest {
            repo_id: "repo-1".to_string(),
            repo_path: "src/lib.rs".to_string(),
            basis: DiffBasis::Unstaged,
            ignore_whitespace: true,
            state_version: 4,
            index_version: 2,
            request_id: Some("diff-req-1".to_string()),
            hunk_index: Some(0),
            chunk_index: Some(0),
            commit_oid: None,
            parent_oid: None,
        };
        let encoded_req = serde_json::to_value(&legacy_req).expect("serialize legacy DiffRequest");
        let req_obj = encoded_req.as_object().expect("DiffRequest JSON object");
        assert!(!req_obj.contains_key("commitOid"));
        assert!(!req_obj.contains_key("parentOid"));
        let decoded_req: DiffRequest =
            serde_json::from_value(encoded_req).expect("deserialize legacy DiffRequest");
        assert_eq!(decoded_req, legacy_req);

        let commit_req = DiffRequest {
            basis: DiffBasis::Commit,
            commit_oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
            parent_oid: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
            ..legacy_req
        };
        let encoded_commit_req =
            serde_json::to_value(&commit_req).expect("serialize commit DiffRequest");
        assert_eq!(
            encoded_commit_req["commitOid"],
            serde_json::json!("cccccccccccccccccccccccccccccccccccccccc")
        );
        assert_eq!(
            encoded_commit_req["parentOid"],
            serde_json::json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        let decoded_commit_req: DiffRequest =
            serde_json::from_value(encoded_commit_req).expect("deserialize commit DiffRequest");
        assert_eq!(decoded_commit_req, commit_req);

        let root_req_json = serde_json::json!({
            "repoId": "repo-1",
            "repoPath": "README.md",
            "basis": "Commit",
            "ignoreWhitespace": false,
            "stateVersion": 11,
            "indexVersion": 4,
            "requestId": "commit-diff-req-root",
            "hunkIndex": 0,
            "chunkIndex": 0,
            "commitOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "parentOid": null
        });
        let root_req: DiffRequest =
            serde_json::from_value(root_req_json).expect("deserialize root commit DiffRequest");
        assert_eq!(
            root_req.commit_oid.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(root_req.parent_oid, None);

        let legacy_res = DiffResponse {
            repo_id: "repo-1".to_string(),
            repo_path: "src/main.ts".to_string(),
            display_path: "src/main.ts".to_string(),
            basis: DiffBasis::Unstaged,
            kind: DiffKind::Text,
            state_version: 5,
            index_version: 3,
            request_id: Some("diff-req-text-1".to_string()),
            ignore_whitespace: false,
            source_fingerprint: "sha256:text-sample".to_string(),
            total_lines: 0,
            total_bytes: 0,
            max_line_chars: 0,
            summary_only: false,
            truncated_reasons: Vec::new(),
            old_mode: Some("100644".to_string()),
            new_mode: Some("100644".to_string()),
            old_path: None,
            new_path: None,
            hunk_count: 0,
            chunk_index: 0,
            total_chunks: 1,
            offset_lines: 0,
            offset_bytes: 0,
            lines: Vec::new(),
            chunks: Vec::new(),
            content_text: None,
            image_diff: None,
            commit_oid: None,
            parent_oid: None,
        };
        let encoded_res = serde_json::to_value(&legacy_res).expect("serialize legacy DiffResponse");
        let res_obj = encoded_res.as_object().expect("DiffResponse JSON object");
        assert!(!res_obj.contains_key("commitOid"));
        assert!(!res_obj.contains_key("parentOid"));
        let decoded_res: DiffResponse =
            serde_json::from_value(encoded_res).expect("deserialize legacy DiffResponse");
        assert_eq!(decoded_res, legacy_res);
    }
}
