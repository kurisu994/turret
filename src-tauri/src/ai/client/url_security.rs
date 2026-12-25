use super::*;

/// Base URL 迭代百分号解码最大轮次（至不动点，与前端 `settings.svelte.ts` 严格对齐）
pub const MAX_BASE_URL_PERCENT_DECODE_ROUNDS: usize = 16;

/// 路径参数与凭据赋值拦截敏感键全集（ASCII 小写，大小写不敏感匹配，与前端 `settings.svelte.ts` 逐项一致）
pub const BASE_URL_CREDENTIAL_KEYS: &[&str] = &[
    "api_key",
    "api-key",
    "apikey",
    "access_token",
    "access-token",
    "accesstoken",
    "refresh_token",
    "refresh-token",
    "refreshtoken",
    "auth_token",
    "auth-token",
    "authtoken",
    "client_secret",
    "client-secret",
    "clientsecret",
    "token",
    "secret",
    "password",
    "passwd",
    "pwd",
    "key",
    "authorization",
    "auth",
    "credentials",
    "credential",
];

fn decode_url_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 校验字符串中全部百分号序列均合法且完整（`%` 后必须紧跟两位十六进制字符 `[0-9a-fA-F]{2}`）
fn validate_percent_encoding_syntax(input: &str) -> Result<(), AppError> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AppError::invalid_input(
                    "AI Base URL 包含不完整的百分号编码序列",
                ));
            }
            if decode_url_hex_nibble(bytes[i + 1]).is_none()
                || decode_url_hex_nibble(bytes[i + 2]).is_none()
            {
                return Err(AppError::invalid_input(
                    "AI Base URL 包含非法的百分号编码序列",
                ));
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    Ok(())
}

/// 执行单轮安全 ASCII 百分号解码（仅解码 `%00`–`%7F`，完整保留多字节 UTF-8 与非 ASCII 转义）
fn decode_ascii_percent_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                decode_url_hex_nibble(bytes[i + 1]),
                decode_url_hex_nibble(bytes[i + 2]),
            ) {
                let code = (hi << 4) | lo;
                if code <= 0x7F {
                    out.push(code);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).expect("ASCII percent decode preserves UTF-8")
}

/// 检查字符串是否仍包含任何可解码的 `%[0-9a-fA-F]{2}` 百分号编码序列
fn contains_percent_hex_sequence(input: &str) -> bool {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%'
            && decode_url_hex_nibble(bytes[i + 1]).is_some()
            && decode_url_hex_nibble(bytes[i + 2]).is_some()
        {
            return true;
        }
        i += 1;
    }
    false
}

/// 检查路径段中是否存在 `;...=` 形式的矩阵参数赋值
fn path_has_matrix_assignment(path: &str) -> bool {
    let mut rest = path;
    while let Some(semi_idx) = rest.find(';') {
        let after_semi = &rest[semi_idx + 1..];
        let seg_end = after_semi.find('/').unwrap_or(after_semi.len());
        if after_semi[..seg_end].contains('=') {
            return true;
        }
        rest = after_semi;
    }
    false
}

fn path_contains_credential_keyword_ci(path: &str) -> bool {
    let lowered = path.to_ascii_lowercase();
    BASE_URL_CREDENTIAL_KEYS
        .iter()
        .any(|key| lowered.contains(key))
}

/// 检查路径中是否存在 `(/|;|&|,|%|^)<凭据键>=` 赋值结构（大小写不敏感）
fn path_has_credential_assignment(path: &str) -> bool {
    let lowered = path.to_ascii_lowercase();
    let bytes = lowered.as_bytes();
    for idx in 0..bytes.len() {
        let valid_prefix = idx == 0 || matches!(bytes[idx - 1], b'/' | b';' | b'&' | b',' | b'%');
        if !valid_prefix {
            continue;
        }
        let tail = &lowered[idx..];
        for &key in BASE_URL_CREDENTIAL_KEYS {
            if let Some(after_key) = tail.strip_prefix(key) {
                let after_ws = after_key.trim_start_matches(|c: char| c.is_ascii_whitespace());
                if after_ws.starts_with('=') {
                    return true;
                }
            }
        }
    }
    false
}

/// 校验单轮解码后的 Base URL 与路径是否含注入分隔符、控制字符或路径参数凭据结构
fn check_decoded_base_url_layer(whole: &str, path: &str) -> Result<(), AppError> {
    if whole.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含百分号编码的控制字符或换行符",
        ));
    }
    if whole.contains('?') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含查询参数或编码后的查询分隔符 (? / %3F)，请勿在地址中携带凭据或参数",
        ));
    }
    if whole.contains('#') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含片段标识符或编码后的片段分隔符 (# / %23)",
        ));
    }
    if whole.contains('@') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能内嵌或编码认证凭据 (@ / %40)，请通过系统钥匙串配置 API Key",
        ));
    }
    if whole.contains('{') || whole.contains('}') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含花括号 ({ / }) 表达式",
        ));
    }
    if whole.contains('\\') {
        return Err(AppError::invalid_input("AI Base URL 不能包含反斜杠 (\\)"));
    }
    if path.contains('[') || path.contains(']') {
        return Err(AppError::invalid_input(
            "AI Base URL 路径不能包含方括号 ([ / ])",
        ));
    }
    if path.contains(';')
        && (path_has_matrix_assignment(path) || path_contains_credential_keyword_ci(path))
    {
        return Err(AppError::invalid_input(
            "AI Base URL 路径不能包含路径参数或凭据赋值结构 (; / %3B)，请通过系统钥匙串配置 API Key",
        ));
    }
    if path_has_credential_assignment(path) {
        return Err(AppError::invalid_input(
            "AI Base URL 路径不能包含凭据键值对赋值（含 %3D 编码赋值），请通过系统钥匙串配置 API Key",
        ));
    }
    Ok(())
}

/// 执行迭代百分号解码直至不动点（上限 16 轮）：
/// - 每轮解码前（第 0 轮）与解码后均校验百分号序列语法完整性及敏感分隔符/凭据键值注入；
/// - 任意非法或不完整百分号序列立即拒绝；
/// - 若达到 16 轮上限仍未收敛且仍包含任意 `%[0-9a-fA-F]{2}`，立即拒绝。
pub(super) fn detect_base_url_credential_injection(
    trimmed: &str,
    raw_path: &str,
) -> Result<(), AppError> {
    validate_percent_encoding_syntax(trimmed)?;
    validate_percent_encoding_syntax(raw_path)?;
    check_decoded_base_url_layer(trimmed, raw_path)?;

    let mut current_whole = trimmed.to_string();
    let mut current_path = raw_path.to_string();
    let mut converged = false;

    for _ in 0..MAX_BASE_URL_PERCENT_DECODE_ROUNDS {
        let next_whole = decode_ascii_percent_once(&current_whole);
        let next_path = decode_ascii_percent_once(&current_path);
        if next_whole == current_whole && next_path == current_path {
            converged = true;
            break;
        }
        current_whole = next_whole;
        current_path = next_path;
        validate_percent_encoding_syntax(&current_whole)?;
        validate_percent_encoding_syntax(&current_path)?;
        check_decoded_base_url_layer(&current_whole, &current_path)?;
    }

    // 达到最大解码轮次（16 轮）后仍未收敛到不动点且残余任何可解码的 %[0-9a-fA-F]{2}，直接拒绝
    if !converged
        && (contains_percent_hex_sequence(&current_whole)
            || contains_percent_hex_sequence(&current_path))
    {
        return Err(AppError::invalid_input(
            "AI Base URL 达到最大百分号解码轮次（16 轮）后仍未收敛，仍包含可解码的百分号编码序列，已拒绝",
        ));
    }

    Ok(())
}
