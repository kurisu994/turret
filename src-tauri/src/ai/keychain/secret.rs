use super::*;

/// 规范化并校验系统钥匙串账号名：裁剪首尾空白、统一转为 ASCII 小写，要求非空、不超过 256 字节且不含控制字符
pub fn normalize_account_name(account: &str) -> Result<String, AppError> {
    normalize_identifier(account, "钥匙串账号名称")
}

#[cfg(test)]
pub(super) fn normalize_service_name(service: &str) -> Result<String, AppError> {
    normalize_identifier(service, "钥匙串服务名称")
}

fn normalize_identifier(raw: &str, label: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!("{label}不能为空")));
    }
    if trimmed.len() > MAX_ACCOUNT_NAME_BYTES {
        let msg = format!("{label}长度超过上限（最多 {MAX_ACCOUNT_NAME_BYTES} 字节）");
        return Err(AppError::invalid_input(msg));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!("{label}不能包含控制字符")));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// 校验 API 密钥值：拒绝空串/纯空白及任意控制字符（如 `\0`、`\r`、`\n`），保障跨平台往返一致
pub(super) fn validate_secret_value(secret: &SecretString) -> Result<(), AppError> {
    let text = secret.expose_secret();
    if text.trim().is_empty() {
        return Err(AppError::invalid_input("API 密钥不能为空或纯空白"));
    }
    if text.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "API 密钥不能包含控制字符（如 NUL、换行或回车）",
        ));
    }
    Ok(())
}

/// 内存中安全包装敏感密钥的字符串类型（调试与展示输出固定脱敏，Drop 时挥发清零）
#[derive(Clone)]
pub struct SecretString {
    bytes: Vec<u8>,
}

impl SecretString {
    /// 从字符串构造安全密钥包装对象
    pub fn new(secret: impl Into<String>) -> Self {
        Self {
            bytes: secret.into().into_bytes(),
        }
    }

    /// 显式暴露底层明文切片（仅限真正发起鉴权或写入系统凭据的受控边界调用）
    pub fn expose_secret(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("SecretString always stores valid UTF-8")
    }

    /// 返回密钥底层 UTF-8 字节视图
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// 判断密钥内容是否为空
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// 返回密钥内容的 UTF-8 字节长度
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        if self.bytes.len() != other.bytes.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&a, &b) in self.bytes.iter().zip(other.bytes.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl Eq for SecretString {}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.bytes);
    }
}

/// 对系统凭据诊断文本执行多层脱敏：
/// 1. 精确擦除已知密钥明文；
/// 2. 擦除各类含引号/转义引号/空白的凭据键值对（如 `TURRET_KC_SECRET="opaqueExample"`）与 `-w`/`--password` 标志值；
/// 3. 经由全局 `sanitize_diagnostic` 擦除 URL 凭据、Bearer/Basic 与常见令牌前缀。
pub fn sanitize_keychain_diagnostic(raw: &str, known_secrets: &[&str]) -> String {
    let mut scrubbed = raw.to_string();
    for secret in known_secrets {
        if !secret.is_empty() {
            scrubbed = scrubbed.replace(secret, "[REDACTED]");
            let trimmed = secret.trim();
            if !trimmed.is_empty() && trimmed != *secret {
                scrubbed = scrubbed.replace(trimmed, "[REDACTED]");
            }
        }
    }
    let step1 = redact_secret_kv_pairs(&scrubbed);
    let step2 = redact_cli_password_flags(&step1);
    sanitize_diagnostic(&step2)
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn is_sensitive_key_name(raw_key: &[u8]) -> bool {
    const SENSITIVE_SUFFIXES: &[&str] = &[
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "token",
        "credential",
        "credentials",
        "authorization",
    ];

    if raw_key.is_empty() {
        return false;
    }
    let lowered: String = raw_key
        .iter()
        .map(|&b| (b as char).to_ascii_lowercase())
        .collect();
    for &suffix in SENSITIVE_SUFFIXES {
        if lowered == suffix {
            return true;
        }
        if let Some(prefix) = lowered.strip_suffix(suffix) {
            if prefix.ends_with('_') || prefix.ends_with('-') {
                return true;
            }
        }
    }
    false
}

fn parse_key_token(bytes: &[u8], idx: usize) -> Option<(&[u8], usize)> {
    // 1. 转义双引号键：\"TURRET_KC_SECRET\"
    if bytes[idx..].starts_with(b"\\\"") {
        let key_start = idx + 2;
        let mut key_end = key_start;
        while key_end < bytes.len() && is_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        if key_end > key_start && bytes[key_end..].starts_with(b"\\\"") {
            return Some((&bytes[key_start..key_end], key_end + 2));
        }
        return None;
    }

    // 2. 普通单/双引号键："TURRET_KC_SECRET" / 'api_key'
    if matches!(bytes[idx], b'"' | b'\'') && (idx == 0 || bytes[idx - 1] != b'\\') {
        let quote = bytes[idx];
        let key_start = idx + 1;
        let mut key_end = key_start;
        while key_end < bytes.len() && is_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        if key_end > key_start && key_end < bytes.len() && bytes[key_end] == quote {
            return Some((&bytes[key_start..key_end], key_end + 1));
        }
        return None;
    }

    // 3. 无引号标识符键：TURRET_KC_SECRET / OPENAI_API_KEY
    if bytes[idx].is_ascii_alphanumeric() && (idx == 0 || !is_ident_byte(bytes[idx - 1])) {
        let mut key_end = idx;
        while key_end < bytes.len() && is_ident_byte(bytes[key_end]) {
            key_end += 1;
        }
        return Some((&bytes[idx..key_end], key_end));
    }

    None
}

fn is_unquoted_value_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(byte, b'&' | b';' | b',' | b'}' | b']' | b')' | b'"' | b'\'')
}

/// 从 `val_start` 消费一个可能带转义引号、双引号、单引号或无引号的敏感值片段
fn consume_secret_value(
    bytes: &[u8],
    val_start: usize,
) -> Option<(usize, &'static str, &'static str)> {
    if val_start >= bytes.len() || matches!(bytes[val_start], b'\n' | b'\r') {
        return None;
    }

    // 形式 A：转义双引号包裹的值 \"...\"（内部允许 \\\" / \\\\）
    if bytes[val_start..].starts_with(b"\\\"") {
        let mut scan = val_start + 2;
        let mut closed = false;
        while scan < bytes.len() {
            if matches!(bytes[scan], b'\n' | b'\r') {
                break;
            }
            if bytes[scan..].starts_with(b"\\\\\\\"") {
                scan += 4;
            } else if bytes[scan..].starts_with(b"\\\\") {
                scan += 2;
            } else if bytes[scan..].starts_with(b"\\\"") {
                scan += 2;
                closed = true;
                break;
            } else if bytes[scan] == b'\\' && scan + 1 < bytes.len() && bytes[scan + 1] < 0x80 {
                scan += 2;
            } else {
                scan += 1;
            }
        }
        return Some((scan, "\\\"", if closed { "\\\"" } else { "" }));
    }

    // 形式 B：普通双引号或单引号包裹的值 "..." / '...'（可含空白与转义字符）
    if matches!(bytes[val_start], b'"' | b'\'') {
        let quote = bytes[val_start];
        let delim = if quote == b'"' { "\"" } else { "'" };
        let mut scan = val_start + 1;
        let mut closed = false;
        while scan < bytes.len() {
            if matches!(bytes[scan], b'\n' | b'\r') {
                break;
            }
            if bytes[scan] == b'\\' && scan + 1 < bytes.len() && bytes[scan + 1] < 0x80 {
                scan += 2;
            } else if bytes[scan] == quote {
                scan += 1;
                closed = true;
                break;
            } else {
                scan += 1;
            }
        }
        return Some((scan, delim, if closed { delim } else { "" }));
    }

    // 形式 C：无引号值，消费至空白或分隔符
    let mut scan = val_start;
    while scan < bytes.len() && !is_unquoted_value_delimiter(bytes[scan]) {
        scan += 1;
    }
    (scan > val_start).then_some((scan, "", ""))
}

fn redact_secret_kv_pairs(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] < 0x80 {
            if let Some((key_bytes, after_key)) = parse_key_token(bytes, idx) {
                if is_sensitive_key_name(key_bytes) {
                    let mut sep_idx = after_key;
                    while sep_idx < bytes.len() && matches!(bytes[sep_idx], b' ' | b'\t') {
                        sep_idx += 1;
                    }
                    if sep_idx < bytes.len() && matches!(bytes[sep_idx], b'=' | b':') {
                        let mut val_start = sep_idx + 1;
                        while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
                            val_start += 1;
                        }
                        if let Some((val_end, open_delim, close_delim)) =
                            consume_secret_value(bytes, val_start)
                        {
                            out.push_str(&input[idx..val_start]);
                            out.push_str(open_delim);
                            out.push_str("[REDACTED]");
                            out.push_str(close_delim);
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

fn redact_cli_password_flags(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        let boundary_before = idx == 0
            || bytes[idx - 1].is_ascii_whitespace()
            || matches!(bytes[idx - 1], b'(' | b'[' | b'"' | b'\'');
        let matched_flag_len = if boundary_before {
            if bytes[idx..].starts_with(b"-w")
                && idx + 2 < bytes.len()
                && matches!(bytes[idx + 2], b' ' | b'\t')
            {
                Some(2usize)
            } else if bytes[idx..].starts_with(b"--password")
                && idx + 10 < bytes.len()
                && matches!(bytes[idx + 10], b' ' | b'\t')
            {
                Some(10usize)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(flag_len) = matched_flag_len {
            let mut val_start = idx + flag_len;
            while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
                val_start += 1;
            }
            let is_quoted_or_value = val_start < bytes.len()
                && (bytes[val_start..].starts_with(b"\\\"")
                    || matches!(bytes[val_start], b'"' | b'\'')
                    || (!bytes[val_start].is_ascii_whitespace() && bytes[val_start] != b'-'));
            if is_quoted_or_value {
                if let Some((val_end, open_delim, close_delim)) =
                    consume_secret_value(bytes, val_start)
                {
                    out.push_str(&input[idx..val_start]);
                    out.push_str(open_delim);
                    out.push_str("[REDACTED]");
                    out.push_str(close_delim);
                    idx = val_end;
                    continue;
                }
            }
        }

        let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}

/// 仅接受严格受控的 `os_status=<i32>` 格式，彻底阻断任何系统诊断原文透传
pub(super) fn extract_safe_status_code(detail: &str) -> Option<i32> {
    let trimmed = detail.trim();
    let num_part = trimmed.strip_prefix("os_status=")?;
    if num_part.is_empty() {
        return None;
    }
    num_part.parse::<i32>().ok()
}
