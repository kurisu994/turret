//! 系统凭据（macOS Keychain / Windows Credential Manager 原生 FFI）封装与短期内存缓存模块

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{compiler_fence, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, NativeKeychainError};

/// 固定的系统钥匙串 Service 标识
pub const KEYCHAIN_SERVICE: &str = "cn.turret.desktop.ai";

/// 短期内存密钥缓存默认过期时间（5 分钟）
pub const DEFAULT_SECRET_CACHE_TTL: Duration = Duration::from_secs(300);

/// 账号与服务名规范化后的最大 UTF-8 字节长度
pub const MAX_ACCOUNT_NAME_BYTES: usize = 256;

/// 并发读写发生账号代际变化时的最大有界重试次数
const MAX_READ_EPOCH_RETRIES: usize = 3;

/// 获取互斥锁并在毒化时平滑恢复，避免跨线程级联 panic
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 挥发清零字节切片，防止编译器将密钥擦除优化消除
fn zeroize_slice(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: byte 来自有效可变引用，write_volatile 防止编译器死存储消除
        unsafe {
            std::ptr::write_volatile(std::ptr::from_mut(byte), 0u8);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// 挥发清零 `Vec<u8>` 已用区间与剩余已分配容量并清空长度
fn zeroize_bytes(buf: &mut Vec<u8>) {
    zeroize_slice(buf.as_mut_slice());
    for slot in buf.spare_capacity_mut() {
        // SAFETY: slot 指向 buf 已分配容量内的独立字节槽位
        unsafe {
            std::ptr::write_volatile(slot.as_mut_ptr(), 0u8);
        }
    }
    compiler_fence(Ordering::SeqCst);
    buf.clear();
}

/// 规范化并校验系统钥匙串账号名：裁剪首尾空白、统一转为 ASCII 小写，要求非空、不超过 256 字节且不含控制字符
pub fn normalize_account_name(account: &str) -> Result<String, AppError> {
    normalize_identifier(account, "钥匙串账号名称")
}

#[cfg(test)]
fn normalize_service_name(service: &str) -> Result<String, AppError> {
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
fn validate_secret_value(secret: &SecretString) -> Result<(), AppError> {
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
fn extract_safe_status_code(detail: &str) -> Option<i32> {
    let trimmed = detail.trim();
    let num_part = trimmed.strip_prefix("os_status=")?;
    if num_part.is_empty() {
        return None;
    }
    num_part.parse::<i32>().ok()
}

/// 系统凭据后端错误分类（手动实现 `Debug` / `Display`，绝不泄露任何原始详情文本）
#[derive(Clone, PartialEq, Eq)]
pub enum KeychainBackendError {
    /// 系统钥匙串拒绝访问、未解锁或用户取消授权
    AccessDenied(String),
    /// 目标服务与账号对应的凭据条目不存在
    NotFound,
    /// 当前操作系统不支持或系统凭据服务不可用
    Unavailable(String),
    /// 进程内原生系统凭据调用或解码失败
    Io(String),
}

impl KeychainBackendError {
    /// 返回受控错误分类标识
    pub fn category(&self) -> &'static str {
        match self {
            Self::AccessDenied(_) => "AccessDenied",
            Self::NotFound => "NotFound",
            Self::Unavailable(_) => "Unavailable",
            Self::Io(_) => "Io",
        }
    }

    /// 若内部详情为受控安全数字状态码（`os_status=<i32>`），返回该状态码
    pub fn safe_status_code(&self) -> Option<i32> {
        match self {
            Self::AccessDenied(detail) | Self::Unavailable(detail) | Self::Io(detail) => {
                extract_safe_status_code(detail)
            }
            Self::NotFound => None,
        }
    }
}

impl fmt::Debug for KeychainBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("KeychainBackendError");
        ds.field("category", &self.category());
        if let Some(code) = self.safe_status_code() {
            ds.field("status_code", &code);
        }
        ds.finish()
    }
}

impl fmt::Display for KeychainBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self, self.safe_status_code()) {
            (Self::AccessDenied(_), Some(code)) => {
                write!(
                    f,
                    "系统钥匙串拒绝访问（category=AccessDenied, status={code}）"
                )
            }
            (Self::AccessDenied(_), None) => {
                f.write_str("系统钥匙串拒绝访问（category=AccessDenied）")
            }
            (Self::NotFound, _) => f.write_str("系统钥匙串中未找到对应凭据（category=NotFound）"),
            (Self::Unavailable(_), Some(code)) => {
                write!(
                    f,
                    "系统钥匙串服务不可用（category=Unavailable, status={code}）"
                )
            }
            (Self::Unavailable(_), None) => {
                f.write_str("系统钥匙串服务不可用（category=Unavailable）")
            }
            (Self::Io(_), Some(code)) => {
                write!(f, "系统钥匙串读写失败（category=Io, status={code}）")
            }
            (Self::Io(_), None) => f.write_str("系统钥匙串读写失败（category=Io）"),
        }
    }
}

impl std::error::Error for KeychainBackendError {}

fn redact_backend_error_to_controlled(err: KeychainBackendError) -> KeychainBackendError {
    let controlled = err
        .safe_status_code()
        .map(|code| format!("os_status={code}"))
        .unwrap_or_default();
    match err {
        KeychainBackendError::AccessDenied(_) => KeychainBackendError::AccessDenied(controlled),
        KeychainBackendError::NotFound => KeychainBackendError::NotFound,
        KeychainBackendError::Unavailable(_) => KeychainBackendError::Unavailable(controlled),
        KeychainBackendError::Io(_) => KeychainBackendError::Io(controlled),
    }
}

fn format_controlled_tag(category: &str, status_code: Option<i32>) -> String {
    match status_code {
        Some(code) => format!("category={category}, status={code}"),
        None => format!("category={category}"),
    }
}

/// 将系统凭据后端错误映射为统一 `AppError`（仅向上返回受控错误分类与安全数字状态码，绝不透传系统诊断原文）
pub fn map_keychain_error(err: KeychainBackendError, context: &str) -> AppError {
    let status_code = err.safe_status_code();
    match err {
        KeychainBackendError::AccessDenied(_) => {
            let tag = format_controlled_tag("AccessDenied", status_code);
            let message = format!("{context}：系统钥匙串拒绝访问，请检查系统凭据授权设置");
            AppError::auth_failed(message, Some(tag))
        }
        KeychainBackendError::NotFound => {
            let message = format!("{context}：系统钥匙串中未配置该账号的 API 密钥");
            AppError::auth_failed(message, Some("category=NotFound".to_string()))
        }
        KeychainBackendError::Unavailable(_) => {
            let tag = format_controlled_tag("Unavailable", status_code);
            let message = format!("{context}：系统钥匙串服务不可用（{tag}）");
            AppError::io_error(message)
        }
        KeychainBackendError::Io(_) => {
            let tag = format_controlled_tag("Io", status_code);
            let message = format!("{context}：系统钥匙串读写失败（{tag}）");
            AppError::io_error(message)
        }
    }
}

fn map_native_keychain_error(err: NativeKeychainError) -> KeychainBackendError {
    match err {
        NativeKeychainError::AccessDenied(code) => {
            KeychainBackendError::AccessDenied(format!("os_status={code}"))
        }
        NativeKeychainError::NotFound => KeychainBackendError::NotFound,
        NativeKeychainError::Unavailable(code) => {
            KeychainBackendError::Unavailable(format!("os_status={code}"))
        }
        NativeKeychainError::Io(code) => KeychainBackendError::Io(format!("os_status={code}")),
    }
}

fn decode_native_secret_bytes(mut raw: Vec<u8>) -> Result<SecretString, KeychainBackendError> {
    if raw.is_empty() {
        zeroize_bytes(&mut raw);
        return Err(KeychainBackendError::NotFound);
    }
    match String::from_utf8(raw) {
        Ok(text) => {
            let secret = SecretString::new(text);
            if validate_secret_value(&secret).is_err() {
                return Err(KeychainBackendError::Io(String::new()));
            }
            Ok(secret)
        }
        Err(err) => {
            let mut invalid = err.into_bytes();
            zeroize_bytes(&mut invalid);
            Err(KeychainBackendError::Io(String::new()))
        }
    }
}

/// 系统凭据后端抽象（生产使用 `OsKeychainBackend`，单测注入离线 Mock）
pub trait KeychainBackend: Send + Sync {
    /// 写入或覆盖指定 service + account 的密钥
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError>;

    /// 读取指定 service + account 的密钥
    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError>;

    /// 删除指定 service + account 的密钥
    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError>;
}

/// 生产默认跨平台系统凭据后端（进程内原生 OS FFI，零子进程、零命令行参数与环境变量明文传递）
#[derive(Clone, Default)]
pub struct OsKeychainBackend;

impl fmt::Debug for OsKeychainBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsKeychainBackend")
            .field("mode", &"in-process-native-ffi")
            .field("target_os", &std::env::consts::OS)
            .finish()
    }
}

impl OsKeychainBackend {
    /// 构造默认进程内原生系统凭据后端
    pub fn new() -> Self {
        Self
    }

    /// 返回当前运行时操作系统标识
    pub fn target_os(&self) -> &'static str {
        std::env::consts::OS
    }
}

impl KeychainBackend for OsKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        platform::os_keychain_set_secret(service, account, secret.as_bytes())
            .map_err(map_native_keychain_error)
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        let raw = platform::os_keychain_get_secret(service, account)
            .map_err(map_native_keychain_error)?;
        decode_native_secret_bytes(raw)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        platform::os_keychain_delete_secret(service, account).map_err(map_native_keychain_error)
    }
}

/// 短期内存缓存条目（到期或移出即自动触发 `SecretString` 挥发清零）
#[derive(Clone)]
struct CachedSecret {
    secret: SecretString,
    expires_at: Instant,
}

impl fmt::Debug for CachedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedSecret")
            .field("secret", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone)]
enum InFlightOutcome {
    Pending,
    Finished(Result<SecretString, KeychainBackendError>),
    Stale,
    LeaderPanicked,
}

struct InFlightSlot {
    observed_generation: (u64, u64),
    state: Mutex<InFlightOutcome>,
    done: Condvar,
    waiters: AtomicUsize,
}

impl InFlightSlot {
    fn new(observed_generation: (u64, u64)) -> Self {
        Self {
            observed_generation,
            state: Mutex::new(InFlightOutcome::Pending),
            done: Condvar::new(),
            waiters: AtomicUsize::new(0),
        }
    }

    fn complete(&self, outcome: InFlightOutcome) {
        let mut guard = lock_unpoisoned(&self.state);
        *guard = outcome;
        self.done.notify_all();
    }

    fn wait_outcome(&self) -> InFlightOutcome {
        let mut guard = lock_unpoisoned(&self.state);
        self.waiters.fetch_add(1, Ordering::SeqCst);
        while matches!(*guard, InFlightOutcome::Pending) {
            guard = self
                .done
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        guard.clone()
    }
}

struct InFlightLeaderGuard<'a> {
    manager: &'a KeychainManager,
    account: String,
    slot: Arc<InFlightSlot>,
    finished: bool,
}

impl Drop for InFlightLeaderGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // Leader 发生 panic 时强制移除 in-flight 槽并唤醒全部等待者，彻底避免死等
        {
            let mut guard = self.manager.lock_state();
            if let Some(existing) = guard.in_flight.get(&self.account) {
                if Arc::ptr_eq(existing, &self.slot) {
                    guard.in_flight.remove(&self.account);
                }
            }
        }
        self.slot.complete(InFlightOutcome::LeaderPanicked);
    }
}

struct KeychainManagerState {
    configured_accounts: HashSet<String>,
    cache: HashMap<String, CachedSecret>,
    mutation_epoch: u64,
    global_invalidation_epoch: u64,
    account_epoch: HashMap<String, u64>,
    cleared_at_epoch: HashMap<String, u64>,
    in_flight: HashMap<String, Arc<InFlightSlot>>,
}

impl KeychainManagerState {
    fn new() -> Self {
        Self {
            configured_accounts: HashSet::new(),
            cache: HashMap::new(),
            mutation_epoch: 0,
            global_invalidation_epoch: 0,
            account_epoch: HashMap::new(),
            cleared_at_epoch: HashMap::new(),
            in_flight: HashMap::new(),
        }
    }

    fn account_generation(&self, normalized_account: &str) -> (u64, u64) {
        let acct_epoch = self
            .account_epoch
            .get(normalized_account)
            .copied()
            .unwrap_or(0);
        (self.global_invalidation_epoch, acct_epoch)
    }

    fn bump_account_epoch(&mut self, normalized_account: &str) -> u64 {
        let entry = self
            .account_epoch
            .entry(normalized_account.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }

    fn was_cleared_after(&self, normalized_account: &str, observed_account_epoch: u64) -> bool {
        self.cleared_at_epoch
            .get(normalized_account)
            .is_some_and(|&cleared_ep| cleared_ep > observed_account_epoch)
    }
}

fn compute_cache_expiry(now: Instant, ttl: Duration) -> Option<Instant> {
    if ttl.is_zero() {
        return None;
    }
    now.checked_add(ttl)
}

fn cleared_during_read_error() -> AppError {
    AppError::auth_failed(
        "读取 API 密钥失败：该账号凭证已在读取期间被清除",
        Some("category=NotFound".to_string()),
    )
}

fn stale_concurrent_read_error() -> AppError {
    AppError::stale_state(
        "读取 API 密钥失败：并发变更导致凭据代际持续漂移，请重试",
        None,
        None,
        None,
    )
}

/// 系统凭据与短期内存缓存管理器（零启动密钥读取 + 首次 AI 生成按需读取 + 并发读合并 + 按账号串行写 + 短期 TTL 缓存）
pub struct KeychainManager {
    backend: Arc<dyn KeychainBackend>,
    service: String,
    cache_ttl: Duration,
    account_write_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    state: Mutex<KeychainManagerState>,
}

impl Default for KeychainManager {
    fn default() -> Self {
        Self::new_default()
    }
}

impl fmt::Debug for KeychainManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (configured_count, cached_count, mutation_epoch) = {
            let guard = self.lock_state();
            (
                guard.configured_accounts.len(),
                guard.cache.len(),
                guard.mutation_epoch,
            )
        };
        f.debug_struct("KeychainManager")
            .field("service", &self.service)
            .field("cache_ttl", &self.cache_ttl)
            .field("configured_count", &configured_count)
            .field("cached_count", &cached_count)
            .field("mutation_epoch", &mutation_epoch)
            .finish()
    }
}

impl KeychainManager {
    /// 获取进程级全局共享 `KeychainManager` 实例（构造过程严格零钥匙串访问）
    pub fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<KeychainManager>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(Self::new_default()))
    }

    /// 使用生产默认进程内原生 `OsKeychainBackend`、固定 `KEYCHAIN_SERVICE` 与默认 5 分钟 TTL 构造管理器
    pub fn new_default() -> Self {
        let backend = Arc::new(OsKeychainBackend::new());
        Self::with_backend(backend, DEFAULT_SECRET_CACHE_TTL)
    }

    /// 使用自定义凭据后端与缓存 TTL 构造管理器（生产固定绑定 `KEYCHAIN_SERVICE`，绝不触发初始钥匙串读取）
    pub fn with_backend(backend: Arc<dyn KeychainBackend>, cache_ttl: Duration) -> Self {
        Self {
            backend,
            service: KEYCHAIN_SERVICE.to_string(),
            cache_ttl,
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        }
    }

    /// 测试专用：允许指定自定义 Service 名称构造管理器（生产入口严禁替换固定 `KEYCHAIN_SERVICE`）
    #[cfg(test)]
    pub(crate) fn with_backend_and_service(
        backend: Arc<dyn KeychainBackend>,
        service: impl Into<String>,
        cache_ttl: Duration,
    ) -> Result<Self, AppError> {
        let normalized_service = normalize_service_name(&service.into())?;
        Ok(Self {
            backend,
            service: normalized_service,
            cache_ttl,
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        })
    }

    /// 返回当前管理器绑定的系统钥匙串 Service 名称
    pub fn service(&self) -> &str {
        &self.service
    }

    /// 返回短期内存密钥缓存有效期
    pub fn cache_ttl(&self) -> Duration {
        self.cache_ttl
    }

    /// 返回当前仍驻留在短期内存缓存中的账号数量（非敏感统计，不触碰后端或触发清理）
    pub fn cached_account_count(&self) -> usize {
        self.lock_state().cache.len()
    }

    #[cfg(test)]
    fn in_flight_waiter_count(&self, account: &str) -> usize {
        let Ok(normalized) = normalize_account_name(account) else {
            return 0;
        };
        let guard = self.lock_state();
        guard
            .in_flight
            .get(&normalized)
            .map_or(0, |slot| slot.waiters.load(Ordering::SeqCst))
    }

    fn lock_state(&self) -> MutexGuard<'_, KeychainManagerState> {
        lock_unpoisoned(&self.state)
    }

    fn account_write_lock(&self, normalized_account: &str) -> Arc<Mutex<()>> {
        let mut locks = lock_unpoisoned(&self.account_write_locks);
        Arc::clone(
            locks
                .entry(normalized_account.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn purge_expired_locked(state: &mut KeychainManagerState, now: Instant) -> usize {
        let expired_keys: Vec<String> = state
            .cache
            .iter()
            .filter(|(_, entry)| now >= entry.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired_keys.len();
        for key in expired_keys {
            // 移出并立即 Drop CachedSecret -> SecretString::drop 挥发清零
            drop(state.cache.remove(&key));
        }
        count
    }

    /// 清理全表所有已过期短期缓存条目并立即挥发清零，返回本次清理的条目数
    pub fn purge_expired(&self) -> usize {
        self.purge_expired_at(Instant::now())
    }

    /// 按指定时钟时刻清理全表所有已过期短期缓存条目并立即挥发清零，返回本次清理的条目数
    pub fn purge_expired_at(&self, now: Instant) -> usize {
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, now)
    }

    /// 从非敏感应用元数据灌入已配置账号集合（严格零系统钥匙串访问，不触发授权弹窗）
    pub fn seed_configured_accounts(&self, accounts: impl IntoIterator<Item = String>) {
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        for account in accounts {
            if let Ok(normalized) = normalize_account_name(&account) {
                guard.cleared_at_epoch.remove(&normalized);
                guard.configured_accounts.insert(normalized);
            }
        }
    }

    /// 查询指定账号是否已配置密钥：
    /// - 优先命中本地内存缓存（`configured_accounts` 或未过期 `cache`），避免重复读取系统钥匙串；
    /// - 未命中内存缓存时探测底层 `KeychainBackend`（支持应用重启/跨 `KeychainManager` 实例恢复凭据状态）：
    ///   - 命中时写入内存缓存并返回 `Ok(true)`（绝不返回明文）；
    ///   - 底层返回 `NotFound` 时返回 `Ok(false)`；
    ///   - 底层返回 `AccessDenied` / `Unavailable` / `Io` 时返回对应受控错误。
    pub fn is_configured(&self, account: &str) -> Result<bool, AppError> {
        self.is_configured_at(account, Instant::now())
    }

    fn is_configured_at(&self, account: &str, now: Instant) -> Result<bool, AppError> {
        let normalized = normalize_account_name(account)?;

        for attempt in 0..=MAX_READ_EPOCH_RETRIES {
            let observed_gen = {
                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, now);
                if guard.configured_accounts.contains(&normalized) {
                    return Ok(true);
                }
                if guard.cache.contains_key(&normalized) {
                    guard.configured_accounts.insert(normalized.clone());
                    return Ok(true);
                }
                guard.account_generation(&normalized)
            };

            let backend_res = self.backend.get_secret(&self.service, &normalized);

            let mut guard = self.lock_state();
            Self::purge_expired_locked(&mut guard, now);
            let current_gen = guard.account_generation(&normalized);
            if current_gen != observed_gen {
                let cleared = guard.was_cleared_after(&normalized, observed_gen.1);
                let now_configured = guard.configured_accounts.contains(&normalized)
                    || guard.cache.contains_key(&normalized);
                drop(guard);
                drop(backend_res);
                if cleared {
                    return Ok(false);
                }
                if now_configured {
                    return Ok(true);
                }
                if attempt < MAX_READ_EPOCH_RETRIES {
                    continue;
                }
                return Err(stale_concurrent_read_error());
            }

            match backend_res {
                Ok(secret) => {
                    guard.configured_accounts.insert(normalized.clone());
                    guard.cleared_at_epoch.remove(&normalized);
                    if let Some(expires_at) = compute_cache_expiry(now, self.cache_ttl) {
                        guard
                            .cache
                            .insert(normalized.clone(), CachedSecret { secret, expires_at });
                    }
                    return Ok(true);
                }
                Err(KeychainBackendError::NotFound) => {
                    guard.configured_accounts.remove(&normalized);
                    guard.cache.remove(&normalized);
                    return Ok(false);
                }
                Err(err) => {
                    drop(guard);
                    let controlled = redact_backend_error_to_controlled(err);
                    return Err(map_keychain_error(controlled, "查询 API 密钥状态失败"));
                }
            }
        }

        Err(stale_concurrent_read_error())
    }

    /// 按账号串行写入或更新 API 密钥，标记已配置并立即使该账号短期缓存与在途旧读失效
    pub fn set_api_key(&self, account: &str, secret: SecretString) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        validate_secret_value(&secret)?;

        let write_lock = self.account_write_lock(&normalized);
        let _write_guard = lock_unpoisoned(&write_lock);

        self.backend
            .set_secret(&self.service, &normalized, &secret)
            .map_err(|err| {
                let controlled = redact_backend_error_to_controlled(err);
                map_keychain_error(controlled, "保存 API 密钥失败")
            })?;

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        guard.bump_account_epoch(&normalized);
        guard.cleared_at_epoch.remove(&normalized);
        guard.cache.remove(&normalized);
        guard.in_flight.remove(&normalized);
        guard.configured_accounts.insert(normalized);
        Ok(())
    }

    /// 按账号串行清除 API 密钥（系统钥匙串不存在时视为幂等成功），同步清除已配置标记与短期缓存
    pub fn clear_api_key(&self, account: &str) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        let write_lock = self.account_write_lock(&normalized);
        let _write_guard = lock_unpoisoned(&write_lock);

        let backend_result = self.backend.delete_secret(&self.service, &normalized);

        match backend_result {
            Ok(()) | Err(KeychainBackendError::NotFound) => {
                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, Instant::now());
                guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
                let next_epoch = guard.bump_account_epoch(&normalized);
                guard.configured_accounts.remove(&normalized);
                guard.cache.remove(&normalized);
                guard.in_flight.remove(&normalized);
                guard.cleared_at_epoch.insert(normalized, next_epoch);
                Ok(())
            }
            Err(err) => {
                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, Instant::now());
                guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
                guard.bump_account_epoch(&normalized);
                guard.cache.remove(&normalized);
                guard.in_flight.remove(&normalized);
                drop(guard);
                let controlled = redact_backend_error_to_controlled(err);
                Err(map_keychain_error(controlled, "清除 API 密钥失败"))
            }
        }
    }

    /// 立即失效指定账号或全部账号的短期内存密钥缓存（触发底层 `SecretString` 挥发清零）
    pub fn invalidate_cache(&self, account: Option<&str>) {
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        match account {
            Some(raw) => {
                if let Ok(normalized) = normalize_account_name(raw) {
                    guard.bump_account_epoch(&normalized);
                    guard.cache.remove(&normalized);
                    guard.in_flight.remove(&normalized);
                }
            }
            None => {
                guard.global_invalidation_epoch = guard.global_invalidation_epoch.wrapping_add(1);
                guard.cache.clear();
                guard.in_flight.clear();
            }
        }
    }

    /// 仅在 AI 真正发起生成时按需读取 API 密钥（优先命中未过期缓存，并发首次读合并并复核账号代际）
    pub fn read_api_key_for_generation(&self, account: &str) -> Result<SecretString, AppError> {
        self.read_api_key_for_generation_at(account, Instant::now())
    }

    /// 指定时钟时刻按需读取 API 密钥（供确定性验证 TTL 缓存命中、并发读合并与代际复核）
    pub fn read_api_key_for_generation_at(
        &self,
        account: &str,
        now: Instant,
    ) -> Result<SecretString, AppError> {
        let normalized = normalize_account_name(account)?;

        for attempt in 0..=MAX_READ_EPOCH_RETRIES {
            enum ReadPlan {
                Hit(SecretString),
                Lead {
                    observed_gen: (u64, u64),
                    slot: Arc<InFlightSlot>,
                },
                Follow {
                    observed_gen: (u64, u64),
                    slot: Arc<InFlightSlot>,
                },
            }

            let plan = {
                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, now);
                if let Some(entry) = guard.cache.get(&normalized) {
                    ReadPlan::Hit(entry.secret.clone())
                } else {
                    let observed_gen = guard.account_generation(&normalized);
                    if let Some(existing) = guard.in_flight.get(&normalized) {
                        if existing.observed_generation == observed_gen {
                            ReadPlan::Follow {
                                observed_gen,
                                slot: Arc::clone(existing),
                            }
                        } else {
                            let slot = Arc::new(InFlightSlot::new(observed_gen));
                            guard
                                .in_flight
                                .insert(normalized.clone(), Arc::clone(&slot));
                            ReadPlan::Lead { observed_gen, slot }
                        }
                    } else {
                        let slot = Arc::new(InFlightSlot::new(observed_gen));
                        guard
                            .in_flight
                            .insert(normalized.clone(), Arc::clone(&slot));
                        ReadPlan::Lead { observed_gen, slot }
                    }
                }
            };

            match plan {
                ReadPlan::Hit(secret) => return Ok(secret),
                ReadPlan::Lead { observed_gen, slot } => {
                    let mut leader_guard = InFlightLeaderGuard {
                        manager: self,
                        account: normalized.clone(),
                        slot: Arc::clone(&slot),
                        finished: false,
                    };

                    let backend_res = self.backend.get_secret(&self.service, &normalized);

                    // 后端调用未发生 panic，后续由本分支负责清理槽位与唤醒等待者
                    leader_guard.finished = true;

                    enum LeaderDisposition {
                        Return(Result<SecretString, AppError>),
                        Retry,
                    }

                    let (slot_outcome, disposition) = {
                        let mut guard = self.lock_state();
                        Self::purge_expired_locked(&mut guard, now);
                        if let Some(existing) = guard.in_flight.get(&normalized) {
                            if Arc::ptr_eq(existing, &slot) {
                                guard.in_flight.remove(&normalized);
                            }
                        }

                        let current_gen = guard.account_generation(&normalized);
                        if current_gen != observed_gen {
                            // 读期间发生写入/清除/缓存失效：绝不缓存且绝不向调用方返回旧密钥
                            let cleared = guard.was_cleared_after(&normalized, observed_gen.1);
                            drop(backend_res);
                            if cleared {
                                (
                                    InFlightOutcome::Stale,
                                    LeaderDisposition::Return(Err(cleared_during_read_error())),
                                )
                            } else if attempt < MAX_READ_EPOCH_RETRIES {
                                (InFlightOutcome::Stale, LeaderDisposition::Retry)
                            } else {
                                (
                                    InFlightOutcome::Stale,
                                    LeaderDisposition::Return(Err(stale_concurrent_read_error())),
                                )
                            }
                        } else {
                            match backend_res {
                                Ok(secret) => {
                                    guard.configured_accounts.insert(normalized.clone());
                                    guard.cleared_at_epoch.remove(&normalized);
                                    if let Some(expires_at) =
                                        compute_cache_expiry(now, self.cache_ttl)
                                    {
                                        guard.cache.insert(
                                            normalized.clone(),
                                            CachedSecret {
                                                secret: secret.clone(),
                                                expires_at,
                                            },
                                        );
                                    }
                                    let shared = InFlightOutcome::Finished(Ok(secret.clone()));
                                    (shared, LeaderDisposition::Return(Ok(secret)))
                                }
                                Err(KeychainBackendError::NotFound) => {
                                    guard.configured_accounts.remove(&normalized);
                                    guard.cache.remove(&normalized);
                                    let shared = InFlightOutcome::Finished(Err(
                                        KeychainBackendError::NotFound,
                                    ));
                                    let app_err = map_keychain_error(
                                        KeychainBackendError::NotFound,
                                        "读取 API 密钥失败",
                                    );
                                    (shared, LeaderDisposition::Return(Err(app_err)))
                                }
                                Err(err) => {
                                    let controlled = redact_backend_error_to_controlled(err);
                                    let shared = InFlightOutcome::Finished(Err(controlled.clone()));
                                    let app_err =
                                        map_keychain_error(controlled, "读取 API 密钥失败");
                                    (shared, LeaderDisposition::Return(Err(app_err)))
                                }
                            }
                        }
                    };

                    slot.complete(slot_outcome);

                    match disposition {
                        LeaderDisposition::Return(res) => return res,
                        LeaderDisposition::Retry => continue,
                    }
                }
                ReadPlan::Follow { observed_gen, slot } => {
                    let outcome = slot.wait_outcome();
                    let (current_gen, cleared) = {
                        let mut guard = self.lock_state();
                        Self::purge_expired_locked(&mut guard, now);
                        (
                            guard.account_generation(&normalized),
                            guard.was_cleared_after(&normalized, observed_gen.1),
                        )
                    };

                    if current_gen != observed_gen || matches!(outcome, InFlightOutcome::Stale) {
                        drop(outcome);
                        if cleared {
                            return Err(cleared_during_read_error());
                        }
                        if attempt < MAX_READ_EPOCH_RETRIES {
                            continue;
                        }
                        return Err(stale_concurrent_read_error());
                    }

                    match outcome {
                        InFlightOutcome::Finished(Ok(secret)) => return Ok(secret),
                        InFlightOutcome::Finished(Err(err)) => {
                            let controlled = redact_backend_error_to_controlled(err);
                            return Err(map_keychain_error(controlled, "读取 API 密钥失败"));
                        }
                        InFlightOutcome::LeaderPanicked => {
                            if attempt < MAX_READ_EPOCH_RETRIES {
                                continue;
                            }
                            return Err(AppError::io_error(
                                "读取 API 密钥失败：并发凭据读取任务异常中止",
                            ));
                        }
                        InFlightOutcome::Pending | InFlightOutcome::Stale => {
                            if attempt < MAX_READ_EPOCH_RETRIES {
                                continue;
                            }
                            return Err(stale_concurrent_read_error());
                        }
                    }
                }
            }
        }

        Err(stale_concurrent_read_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Barrier;

    use crate::ipc::AppErrorCode;

    type OnGetHook = Box<dyn Fn(usize) + Send + Sync>;

    #[derive(Default)]
    struct MockKeychainState {
        entries: HashMap<(String, String), SecretString>,
        forced_get_error: Option<KeychainBackendError>,
        forced_set_error: Option<KeychainBackendError>,
        forced_delete_error: Option<KeychainBackendError>,
        on_get_barrier: Option<Arc<Barrier>>,
        on_get_after_barrier: Option<Arc<Barrier>>,
        on_set_barrier: Option<Arc<Barrier>>,
        on_set_after_barrier: Option<Arc<Barrier>>,
        panic_on_next_get: bool,
        on_get_hook: Option<OnGetHook>,
    }

    struct MockKeychainBackend {
        state: Mutex<MockKeychainState>,
        get_calls: AtomicUsize,
        set_calls: AtomicUsize,
        delete_calls: AtomicUsize,
    }

    impl MockKeychainBackend {
        fn new() -> Self {
            Self {
                state: Mutex::new(MockKeychainState::default()),
                get_calls: AtomicUsize::new(0),
                set_calls: AtomicUsize::new(0),
                delete_calls: AtomicUsize::new(0),
            }
        }

        fn insert_raw(&self, service: &str, account: &str, secret: &str) {
            let mut guard = self.state.lock().unwrap();
            let key = (service.to_string(), account.to_string());
            guard.entries.insert(key, SecretString::new(secret));
        }

        fn has_entry(&self, service: &str, account: &str) -> bool {
            let guard = self.state.lock().unwrap();
            guard
                .entries
                .contains_key(&(service.to_string(), account.to_string()))
        }

        fn set_forced_get_error(&self, err: Option<KeychainBackendError>) {
            self.state.lock().unwrap().forced_get_error = err;
        }

        fn set_forced_set_error(&self, err: Option<KeychainBackendError>) {
            self.state.lock().unwrap().forced_set_error = err;
        }

        fn set_forced_delete_error(&self, err: Option<KeychainBackendError>) {
            self.state.lock().unwrap().forced_delete_error = err;
        }

        fn set_get_barriers(&self, enter: Arc<Barrier>, resume: Arc<Barrier>) {
            let mut guard = self.state.lock().unwrap();
            guard.on_get_barrier = Some(enter);
            guard.on_get_after_barrier = Some(resume);
        }

        fn set_set_barriers(&self, enter: Arc<Barrier>, resume: Arc<Barrier>) {
            let mut guard = self.state.lock().unwrap();
            guard.on_set_barrier = Some(enter);
            guard.on_set_after_barrier = Some(resume);
        }

        fn set_panic_on_next_get(&self, should_panic: bool) {
            self.state.lock().unwrap().panic_on_next_get = should_panic;
        }

        fn set_on_get_hook(&self, hook: OnGetHook) {
            self.state.lock().unwrap().on_get_hook = Some(hook);
        }

        fn get_calls(&self) -> usize {
            self.get_calls.load(Ordering::SeqCst)
        }

        fn set_calls(&self) -> usize {
            self.set_calls.load(Ordering::SeqCst)
        }

        fn delete_calls(&self) -> usize {
            self.delete_calls.load(Ordering::SeqCst)
        }
    }

    impl KeychainBackend for MockKeychainBackend {
        fn set_secret(
            &self,
            service: &str,
            account: &str,
            secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            self.set_calls.fetch_add(1, Ordering::SeqCst);
            let (enter_barrier, resume_barrier) = {
                let mut guard = self.state.lock().unwrap();
                (
                    guard.on_set_barrier.take(),
                    guard.on_set_after_barrier.take(),
                )
            };

            if let Some(enter) = enter_barrier {
                enter.wait();
            }
            if let Some(resume) = resume_barrier {
                resume.wait();
            }

            let mut guard = self.state.lock().unwrap();
            if let Some(err) = guard.forced_set_error.clone() {
                return Err(err);
            }
            let key = (service.to_string(), account.to_string());
            guard.entries.insert(key, secret.clone());
            Ok(())
        }

        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            let call_num = self.get_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let (enter_barrier, resume_barrier, should_panic, result) = {
                let mut guard = self.state.lock().unwrap();
                let enter = guard.on_get_barrier.take();
                let resume = guard.on_get_after_barrier.take();
                let do_panic = std::mem::take(&mut guard.panic_on_next_get);
                let res = if let Some(err) = guard.forced_get_error.clone() {
                    Err(err)
                } else {
                    let key = (service.to_string(), account.to_string());
                    guard
                        .entries
                        .get(&key)
                        .cloned()
                        .ok_or(KeychainBackendError::NotFound)
                };
                (enter, resume, do_panic, res)
            };

            if let Some(enter) = enter_barrier {
                enter.wait();
            }
            if let Some(resume) = resume_barrier {
                resume.wait();
            }
            if should_panic {
                panic!("simulated backend panic inside get_secret");
            }
            {
                let guard = self.state.lock().unwrap();
                if let Some(hook) = guard.on_get_hook.as_ref() {
                    hook(call_num);
                }
            }
            result
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
            self.delete_calls.fetch_add(1, Ordering::SeqCst);
            let mut guard = self.state.lock().unwrap();
            if let Some(err) = guard.forced_delete_error.clone() {
                return Err(err);
            }
            let key = (service.to_string(), account.to_string());
            match guard.entries.remove(&key) {
                Some(_) => Ok(()),
                None => Err(KeychainBackendError::NotFound),
            }
        }
    }

    fn wait_for_waiters(manager: &KeychainManager, account: &str, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while manager.in_flight_waiter_count(account) < expected {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {expected} in-flight waiters on {account}"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn constants_and_account_normalization_enforce_bounds_case_and_control_chars() {
        assert_eq!(KEYCHAIN_SERVICE, "cn.turret.desktop.ai");
        assert_eq!(DEFAULT_SECRET_CACHE_TTL, Duration::from_secs(300));
        assert_eq!(MAX_ACCOUNT_NAME_BYTES, 256);

        let default_manager = KeychainManager::default();
        assert_eq!(default_manager.service(), KEYCHAIN_SERVICE);
        assert_eq!(default_manager.cache_ttl(), DEFAULT_SECRET_CACHE_TTL);

        // 账号名称统一裁剪空白并转为 ASCII 小写（确保跨平台与缓存身份完全一致）
        let normalized = normalize_account_name("  OpenAI-Default  ").unwrap();
        assert_eq!(normalized, "openai-default");
        assert_eq!(normalize_account_name("OPENAI").unwrap(), "openai");

        let exact_limit = "A".repeat(MAX_ACCOUNT_NAME_BYTES);
        assert_eq!(
            normalize_account_name(&exact_limit).unwrap(),
            "a".repeat(MAX_ACCOUNT_NAME_BYTES)
        );

        let too_long = "a".repeat(MAX_ACCOUNT_NAME_BYTES + 1);
        let too_long_err = normalize_account_name(&too_long).unwrap_err();
        assert_eq!(too_long_err.code, AppErrorCode::InvalidInput);

        let assert_invalid = |raw: &str| {
            let err = normalize_account_name(raw).unwrap_err();
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "expected InvalidInput for account {raw:?}"
            );
        };
        assert_invalid("");
        assert_invalid("   ");
        assert_invalid("\t\r\n ");
        assert_invalid("acct\0null");
        assert_invalid("acct\nnewline");
        assert_invalid("acct\rcr");
        assert_invalid("acct\x1besc");
        assert_invalid("acct\u{0085}nel");
        assert_invalid("acct\u{009f}ctrl");

        let backend = Arc::new(MockKeychainBackend::new());
        let custom = KeychainManager::with_backend_and_service(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            "  CN.Turret.Custom  ",
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(custom.service(), "cn.turret.custom");
        assert_eq!(custom.cache_ttl(), Duration::from_secs(60));

        let bad_service = KeychainManager::with_backend_and_service(
            backend,
            "bad\nservice",
            Duration::from_secs(60),
        )
        .unwrap_err();
        assert_eq!(bad_service.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn secret_string_redacts_debug_display_zeroizes_and_validates_native_bytes() {
        let raw_token = "sk-test-never-leak-1234567890";
        let secret = SecretString::new(raw_token);
        assert_eq!(secret.expose_secret(), raw_token);
        assert_eq!(secret.len(), raw_token.len());
        assert!(!secret.is_empty());
        assert_eq!(secret, SecretString::from(raw_token));
        assert_ne!(secret, SecretString::from("sk-test-different-9876543210"));

        let debug_text = format!("{secret:?}");
        let display_text = format!("{secret}");
        assert_eq!(debug_text, "[REDACTED]");
        assert_eq!(display_text, "[REDACTED]");
        assert!(!debug_text.contains(raw_token));
        assert!(!display_text.contains(raw_token));

        let mut buffer = raw_token.as_bytes().to_vec();
        zeroize_slice(&mut buffer);
        assert!(buffer.iter().all(|&b| b == 0));

        let mut owned = raw_token.as_bytes().to_vec();
        owned.reserve(16);
        zeroize_bytes(&mut owned);
        assert!(owned.is_empty());

        let backend = Arc::new(MockKeychainBackend::new());
        backend.insert_raw(KEYCHAIN_SERVICE, "openai", raw_token);
        let manager = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);
        let _ = manager
            .read_api_key_for_generation_at("openai", Instant::now())
            .unwrap();
        let manager_debug = format!("{manager:?}");
        assert!(!manager_debug.contains(raw_token));

        let decoded = decode_native_secret_bytes(b"sk-native-ok-123456".to_vec()).unwrap();
        assert_eq!(decoded.expose_secret(), "sk-native-ok-123456");
        assert_eq!(
            decode_native_secret_bytes(Vec::new()),
            Err(KeychainBackendError::NotFound)
        );
        assert!(matches!(
            decode_native_secret_bytes(b"sk-with-newline\n".to_vec()),
            Err(KeychainBackendError::Io(_))
        ));
        assert!(matches!(
            decode_native_secret_bytes(vec![0xff, 0xfe]),
            Err(KeychainBackendError::Io(_))
        ));
    }

    #[test]
    fn startup_and_settings_configuration_checks_never_read_keychain() {
        let backend = Arc::new(MockKeychainBackend::new());
        backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-live-secret-0001");
        let manager = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );

        manager.seed_configured_accounts([
            "  OpenAI  ".to_string(),
            "Anthropic".to_string(),
            "".to_string(),
            "bad\0account".to_string(),
        ]);

        assert!(manager.is_configured("openai").unwrap());
        assert!(manager.is_configured("  OPENAI ").unwrap());
        assert!(manager.is_configured("anthropic").unwrap());
        assert_eq!(backend.get_calls(), 0);
        assert_eq!(backend.set_calls(), 0);
        assert_eq!(backend.delete_calls(), 0);

        // 未命中本地已配置缓存的账号按需探测底层后端：NotFound 返回 Ok(false)
        assert!(!manager.is_configured("gemini").unwrap());
        assert_eq!(backend.get_calls(), 1);
        assert_eq!(backend.set_calls(), 0);
        assert_eq!(backend.delete_calls(), 0);
    }

    #[test]
    fn on_demand_read_caches_within_ttl_refreshes_and_purges_expired_entries() {
        let backend = Arc::new(MockKeychainBackend::new());
        backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-first-key-111111");
        backend.insert_raw(KEYCHAIN_SERVICE, "anthropic", "sk-anth-key-111111");
        let ttl = Duration::from_secs(300);
        let manager =
            KeychainManager::with_backend(Arc::clone(&backend) as Arc<dyn KeychainBackend>, ttl);

        let t0 = Instant::now();
        let first = manager
            .read_api_key_for_generation_at("  OpenAI ", t0)
            .unwrap();
        assert_eq!(first.expose_secret(), "sk-first-key-111111");
        assert_eq!(backend.get_calls(), 1);
        assert!(manager.is_configured("openai").unwrap());

        // 稍晚缓存另一账号，验证到期清理仅清除已过期条目并保留未过期条目
        let _ = manager
            .read_api_key_for_generation_at("anthropic", t0 + Duration::from_secs(100))
            .unwrap();
        assert_eq!(manager.cached_account_count(), 2);

        // 后端密钥轮换，但在 TTL 窗口内仍应命中短期内存缓存而不触发钥匙串读取
        backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-rotated-key-222222");
        let cached_edge = manager
            .read_api_key_for_generation_at("OPENAI", t0 + Duration::from_secs(299))
            .unwrap();
        assert_eq!(cached_edge.expose_secret(), "sk-first-key-111111");
        assert_eq!(backend.get_calls(), 2);

        // 达到 openai TTL 边界后，主动调用 purge_expired_at 立即清理 openai 并挥发清零
        let purged = manager.purge_expired_at(t0 + Duration::from_secs(300));
        assert_eq!(purged, 1);
        assert_eq!(manager.cached_account_count(), 1);

        // 再次读取 openai 必须从后端获取轮换后的最新密钥
        let refreshed = manager
            .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(300))
            .unwrap();
        assert_eq!(refreshed.expose_secret(), "sk-rotated-key-222222");
        assert_eq!(backend.get_calls(), 3);

        // 超过两者 TTL 后全表清理归零
        let purged_all = manager.purge_expired_at(t0 + Duration::from_secs(700));
        assert_eq!(purged_all, 2);
        assert_eq!(manager.cached_account_count(), 0);

        // TTL 为 0 时不缓存，每次读取都直达后端
        let zero_ttl_manager = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            Duration::ZERO,
        );
        let _ = zero_ttl_manager
            .read_api_key_for_generation_at("openai", t0)
            .unwrap();
        let _ = zero_ttl_manager
            .read_api_key_for_generation_at("openai", t0)
            .unwrap();
        assert_eq!(backend.get_calls(), 5);
        assert_eq!(zero_ttl_manager.cached_account_count(), 0);
    }

    #[test]
    fn set_clear_invalidate_enforce_case_normalization_and_reject_control_chars() {
        let backend = Arc::new(MockKeychainBackend::new());
        backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-old-value-111111");
        backend.insert_raw(KEYCHAIN_SERVICE, "anthropic", "sk-anth-value-111111");
        let manager = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );

        let t0 = Instant::now();
        let initial_openai = manager
            .read_api_key_for_generation_at("OpenAI", t0)
            .unwrap();
        assert_eq!(initial_openai.expose_secret(), "sk-old-value-111111");

        // 同账号不同大小写读取直接命中缓存
        let case_hit = manager
            .read_api_key_for_generation_at("OPENAI", t0 + Duration::from_secs(5))
            .unwrap();
        assert_eq!(case_hit.expose_secret(), "sk-old-value-111111");
        assert_eq!(backend.get_calls(), 1);

        let initial_anth = manager
            .read_api_key_for_generation_at("anthropic", t0)
            .unwrap();
        assert_eq!(initial_anth.expose_secret(), "sk-anth-value-111111");
        assert_eq!(backend.get_calls(), 2);

        // P2-06：拒绝空串、纯空白及任意控制字符（\0 / \r / \n / \t / ESC）且不触碰后端
        for bad_secret in [
            "",
            "   ",
            "abc\0def",
            "sk-trailing-lf\n",
            "sk-trailing-cr\r",
            "sk-crlf\r\n",
            "sk-tab\tkey",
            "sk-esc\x1bkey",
        ] {
            let err = manager
                .set_api_key("openai", SecretString::new(bad_secret))
                .unwrap_err();
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "expected InvalidInput for secret {bad_secret:?}"
            );
        }
        assert_eq!(backend.set_calls(), 0);

        // set_api_key 成功后立即失效该账号缓存（大小写无关），不影响其他账号缓存
        manager
            .set_api_key("OpenAI", SecretString::new("sk-new-value-222222"))
            .unwrap();
        assert_eq!(backend.set_calls(), 1);
        assert!(manager.is_configured("openai").unwrap());
        assert!(manager.is_configured("OPENAI").unwrap());

        let anth_cached = manager
            .read_api_key_for_generation_at("anthropic", t0 + Duration::from_secs(10))
            .unwrap();
        assert_eq!(anth_cached.expose_secret(), "sk-anth-value-111111");
        assert_eq!(backend.get_calls(), 2);

        let openai_updated = manager
            .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(10))
            .unwrap();
        assert_eq!(openai_updated.expose_secret(), "sk-new-value-222222");
        assert_eq!(backend.get_calls(), 3);

        // P1-26e：缓存 OpenAI 后用小写 openai 清除必须必然命中并彻底失效
        manager.clear_api_key("openai").unwrap();
        assert_eq!(backend.delete_calls(), 1);
        assert!(!manager.is_configured("OpenAI").unwrap());
        assert!(!manager.is_configured("openai").unwrap());

        // 重复清除保持幂等成功
        manager.clear_api_key("OPENAI").unwrap();
        assert_eq!(backend.delete_calls(), 2);

        // 清除后按需读取必须返回 AuthFailed，绝不命中旧缓存
        let missing_err = manager
            .read_api_key_for_generation_at("OpenAI", t0 + Duration::from_secs(20))
            .unwrap_err();
        assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
        assert!(!manager.is_configured("openai").unwrap());
    }

    #[test]
    fn controlled_errors_debug_display_and_diagnostic_sanitization_never_leak_secrets() {
        let backend = Arc::new(MockKeychainBackend::new());
        let manager = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        manager.seed_configured_accounts(["openai".to_string()]);

        // 验证 OsKeychainBackend 手动 Debug 输出无敏感字段且标识进程内原生 FFI
        let os_debug = format!("{:?}", OsKeychainBackend::new());
        assert!(os_debug.contains("in-process-native-ffi"));
        assert!(!os_debug.contains("powershell"));
        assert!(!os_debug.contains("/usr/bin/security"));

        // 模拟携带引号值、空白、-w 参数与多种令牌格式的原始错误：
        // Debug / Display / AppError JSON 均只暴露受控错误分类与安全数字状态码，零原文透传！
        let raw_secret = "opaqueExampleSecret99";
        let spaced_secret = "spaced secret value 42";
        let leaked_sk = "sk-live-secret1234567890";
        let noisy_detail =
            format!("TURRET_KC_SECRET=\"{raw_secret}\" -w \"{spaced_secret}\" token={leaked_sk}");
        let err_obj = KeychainBackendError::AccessDenied(noisy_detail);
        let err_debug = format!("{err_obj:?}");
        let err_display = format!("{err_obj}");
        for text in [&err_debug, &err_display] {
            assert!(!text.contains(raw_secret));
            assert!(!text.contains(spaced_secret));
            assert!(!text.contains(leaked_sk));
            assert!(text.contains("AccessDenied"));
        }

        backend.set_forced_get_error(Some(err_obj));
        let app_err = manager
            .read_api_key_for_generation_at("openai", Instant::now())
            .unwrap_err();
        assert_eq!(app_err.code, AppErrorCode::AuthFailed);
        assert!(app_err.retryable);
        // 拒绝授权不应误清本地已配置状态，允许用户解锁后重试
        assert!(manager.is_configured("openai").unwrap());

        let serialized = serde_json::to_string(&app_err).unwrap();
        assert!(!serialized.contains(raw_secret));
        assert!(!serialized.contains(spaced_secret));
        assert!(!serialized.contains(leaked_sk));
        assert!(serialized.contains("category=AccessDenied"));

        // set_api_key 与 clear_api_key 的后端错误同样只返回受控分类，绝不透传原始详情
        let set_secret_plain = "custom-provider-raw-secret-42";
        let set_noisy = format!("TURRET_KC_SECRET=\"{set_secret_plain}\" denied");
        backend.set_forced_set_error(Some(KeychainBackendError::AccessDenied(set_noisy)));
        let set_err = manager
            .set_api_key("openai", SecretString::new(set_secret_plain))
            .unwrap_err();
        assert_eq!(set_err.code, AppErrorCode::AuthFailed);
        let set_json = serde_json::to_string(&set_err).unwrap();
        assert!(!set_json.contains(set_secret_plain));
        assert!(set_json.contains("category=AccessDenied"));
        backend.set_forced_set_error(None);

        let del_noisy = format!("delete failed with -w \"{spaced_secret}\"");
        backend.set_forced_delete_error(Some(KeychainBackendError::Io(del_noisy)));
        let del_err = manager.clear_api_key("openai").unwrap_err();
        assert_eq!(del_err.code, AppErrorCode::IoError);
        assert!(!del_err.message.contains(spaced_secret));
        assert!(del_err.message.contains("category=Io"));
        backend.set_forced_delete_error(None);

        // 安全数字状态码（os_status=<i32>）应完整保留到受控输出
        let coded = map_native_keychain_error(NativeKeychainError::AccessDenied(-25308));
        assert_eq!(coded.category(), "AccessDenied");
        assert_eq!(coded.safe_status_code(), Some(-25308));
        assert!(format!("{coded:?}").contains("-25308"));
        let coded_app = map_keychain_error(coded, "读取 API 密钥失败");
        assert_eq!(coded_app.code, AppErrorCode::AuthFailed);
        assert!(serde_json::to_string(&coded_app)
            .unwrap()
            .contains("category=AccessDenied, status=-25308"));

        let unavail_coded = map_native_keychain_error(NativeKeychainError::Unavailable(-25291));
        let unavail_app = map_keychain_error(unavail_coded, "读取 API 密钥失败");
        assert_eq!(unavail_app.code, AppErrorCode::IoError);
        assert!(unavail_app
            .message
            .contains("category=Unavailable, status=-25291"));

        let io_coded = map_native_keychain_error(NativeKeychainError::Io(5));
        let io_app = map_keychain_error(io_coded, "保存 API 密钥失败");
        assert_eq!(io_app.code, AppErrorCode::IoError);
        assert!(io_app.message.contains("category=Io, status=5"));

        // 专项校验 sanitize_keychain_diagnostic 对引号、转义引号、空白、-w 与非标准密钥的彻底擦除
        let cases = [
            ("TURRET_KC_SECRET=\"opaqueExample\"", "opaqueExample"),
            (
                "TURRET_KC_SECRET='opaque with spaces'",
                "opaque with spaces",
            ),
            (
                "TURRET_KC_SECRET=\\\"escaped\\\\\\\"quote secret\\\"",
                "quote secret",
            ),
            (
                "TURRET_KC_SECRET = \"spaced assignment secret\"",
                "spaced assignment secret",
            ),
            (
                "OPENAI_API_KEY=\"custom-non-sk-opaque-token\"",
                "custom-non-sk-opaque-token",
            ),
            (
                "security add-generic-password -w \"secret with spaces\" -s svc",
                "secret with spaces",
            ),
            (
                "security add-generic-password -w 'single quoted secret'",
                "single quoted secret",
            ),
            (
                "security add-generic-password -w \\\"escaped flag secret\\\"",
                "escaped flag secret",
            ),
            (
                "security add-generic-password -w bare-opaque-9981",
                "bare-opaque-9981",
            ),
            (
                "helper --password \"cli-pass with space\" failed",
                "cli-pass with space",
            ),
        ];
        for (raw_line, forbidden) in cases {
            let cleaned = sanitize_keychain_diagnostic(raw_line, &[]);
            assert!(
                !cleaned.contains(forbidden),
                "sanitize_keychain_diagnostic leaked {forbidden:?} in {cleaned:?}"
            );
            assert!(
                cleaned.contains("[REDACTED]"),
                "sanitize_keychain_diagnostic did not redact {raw_line:?} -> {cleaned:?}"
            );
        }
    }

    #[test]
    fn concurrent_reads_coalesce_into_single_backend_call_and_recover_from_leader_panic() {
        // 1. 4 个并发读取同一未缓存账号合并为单次后端 get_secret
        let backend = Arc::new(MockKeychainBackend::new());
        backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-coalesced-key-111111");
        let enter_barrier = Arc::new(Barrier::new(2));
        let resume_barrier = Arc::new(Barrier::new(2));
        backend.set_get_barriers(Arc::clone(&enter_barrier), Arc::clone(&resume_barrier));

        let manager = Arc::new(KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        ));
        let t0 = Instant::now();

        let m_leader = Arc::clone(&manager);
        let leader = std::thread::spawn(move || {
            m_leader
                .read_api_key_for_generation_at("openai", t0)
                .unwrap()
        });
        enter_barrier.wait();

        let mut followers = Vec::new();
        for _ in 0..3 {
            let m = Arc::clone(&manager);
            followers.push(std::thread::spawn(move || {
                m.read_api_key_for_generation_at("OpenAI", t0).unwrap()
            }));
        }
        wait_for_waiters(&manager, "openai", 3);
        resume_barrier.wait();

        assert_eq!(
            leader.join().unwrap().expose_secret(),
            "sk-coalesced-key-111111"
        );
        for handle in followers {
            assert_eq!(
                handle.join().unwrap().expose_secret(),
                "sk-coalesced-key-111111"
            );
        }
        assert_eq!(backend.get_calls(), 1);

        // 2. Leader 发生 panic 时 Drop 守卫必须清理 in-flight 槽并唤醒等待者成功重试
        let panic_backend = Arc::new(MockKeychainBackend::new());
        panic_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-after-panic-222222");
        let p_enter = Arc::new(Barrier::new(2));
        let p_resume = Arc::new(Barrier::new(2));
        panic_backend.set_get_barriers(Arc::clone(&p_enter), Arc::clone(&p_resume));
        panic_backend.set_panic_on_next_get(true);

        let panic_manager = Arc::new(KeychainManager::with_backend(
            Arc::clone(&panic_backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        ));

        let pm_leader = Arc::clone(&panic_manager);
        let panicked_leader =
            std::thread::spawn(move || pm_leader.read_api_key_for_generation_at("openai", t0));
        p_enter.wait();

        let pm_follower = Arc::clone(&panic_manager);
        let recovering_follower = std::thread::spawn(move || {
            pm_follower
                .read_api_key_for_generation_at("openai", t0)
                .unwrap()
        });
        wait_for_waiters(&panic_manager, "openai", 1);
        p_resume.wait();

        assert!(panicked_leader.join().is_err());
        let recovered = recovering_follower.join().unwrap();
        assert_eq!(recovered.expose_secret(), "sk-after-panic-222222");
        assert_eq!(panic_backend.get_calls(), 2);
    }

    #[test]
    fn in_flight_read_never_returns_stale_secret_after_clear_replace_or_drift() {
        let t0 = Instant::now();

        // 1. 读期间账号被 clear_api_key 清除：绝不返回旧密钥、绝不缓存，返回 AuthFailed
        let clear_backend = Arc::new(MockKeychainBackend::new());
        clear_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-cleared-old-111111");
        let c_enter = Arc::new(Barrier::new(2));
        let c_resume = Arc::new(Barrier::new(2));
        clear_backend.set_get_barriers(Arc::clone(&c_enter), Arc::clone(&c_resume));

        let clear_manager = Arc::new(KeychainManager::with_backend(
            Arc::clone(&clear_backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        ));
        let cm_reader = Arc::clone(&clear_manager);
        let clear_reader =
            std::thread::spawn(move || cm_reader.read_api_key_for_generation_at("openai", t0));

        c_enter.wait();
        clear_manager.clear_api_key("OpenAI").unwrap();
        c_resume.wait();

        let clear_err = clear_reader
            .join()
            .unwrap()
            .expect_err("read concurrent with clear_api_key must NEVER return stale secret");
        assert_eq!(clear_err.code, AppErrorCode::AuthFailed);
        assert_eq!(clear_manager.cached_account_count(), 0);
        assert!(!clear_manager.is_configured("openai").unwrap());

        // 2. 读期间账号被 set_api_key 替换为新密钥：绝不返回旧密钥，自动重读并返回最新密钥
        let replace_backend = Arc::new(MockKeychainBackend::new());
        replace_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-stale-key-111111");
        let r_enter = Arc::new(Barrier::new(2));
        let r_resume = Arc::new(Barrier::new(2));
        replace_backend.set_get_barriers(Arc::clone(&r_enter), Arc::clone(&r_resume));

        let replace_manager = Arc::new(KeychainManager::with_backend(
            Arc::clone(&replace_backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        ));
        let rm_reader = Arc::clone(&replace_manager);
        let replace_reader = std::thread::spawn(move || {
            rm_reader
                .read_api_key_for_generation_at("openai", t0)
                .unwrap()
        });

        r_enter.wait();
        replace_manager
            .set_api_key("openai", SecretString::new("sk-fresh-key-222222"))
            .unwrap();
        r_resume.wait();

        let fresh_from_reader = replace_reader.join().unwrap();
        assert_eq!(fresh_from_reader.expose_secret(), "sk-fresh-key-222222");
        assert_eq!(replace_backend.get_calls(), 2);

        // 新密钥已正确进入缓存，后续读取直接命中
        let cached_fresh = replace_manager
            .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(1))
            .unwrap();
        assert_eq!(cached_fresh.expose_secret(), "sk-fresh-key-222222");
        assert_eq!(replace_backend.get_calls(), 2);

        // 3. 持续并发漂移超过有界重试上限时返回 StaleState，绝不返回旧密钥或死循环
        let drift_backend = Arc::new(MockKeychainBackend::new());
        drift_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-drifting-key-333333");
        let drift_manager = Arc::new(KeychainManager::with_backend(
            Arc::clone(&drift_backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        ));
        let hook_mgr = Arc::clone(&drift_manager);
        drift_backend.set_on_get_hook(Box::new(move |_| {
            hook_mgr.invalidate_cache(Some("openai"));
        }));

        let drift_err = drift_manager
            .read_api_key_for_generation_at("openai", t0)
            .expect_err("persistent concurrent epoch drift must return StaleState");
        assert_eq!(drift_err.code, AppErrorCode::StaleState);
        assert_eq!(drift_backend.get_calls(), MAX_READ_EPOCH_RETRIES + 1);
    }

    #[test]
    fn per_account_mutations_serialize_backend_io_and_state_publication() {
        let backend = Arc::new(MockKeychainBackend::new());
        let set_enter = Arc::new(Barrier::new(2));
        let set_resume = Arc::new(Barrier::new(2));
        backend.set_set_barriers(Arc::clone(&set_enter), Arc::clone(&set_resume));

        let manager = Arc::new(KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        ));

        let set_mgr = Arc::clone(&manager);
        let set_thread = std::thread::spawn(move || {
            set_mgr
                .set_api_key("OpenAI", SecretString::new("sk-serialized-key-111111"))
                .unwrap();
        });

        // 等待 set_api_key 持有账号写锁并进入后端调用后，再并发发起同账号 clear_api_key
        set_enter.wait();

        let clear_mgr = Arc::clone(&manager);
        let clear_thread = std::thread::spawn(move || {
            clear_mgr.clear_api_key("openai").unwrap();
        });

        // 给 clear_thread 短暂调度窗口，验证其在账号写锁前排队，未抢跑删除
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(backend.delete_calls(), 0);

        set_resume.wait();
        set_thread.join().unwrap();
        clear_thread.join().unwrap();

        // 后发的 clear 在 set 完整发布后顺序执行：系统后端与内存已配置状态 100% 一致
        assert_eq!(backend.set_calls(), 1);
        assert_eq!(backend.delete_calls(), 1);
        assert!(!backend.has_entry(KEYCHAIN_SERVICE, "openai"));
        assert!(!manager.is_configured("openai").unwrap());
    }

    #[test]
    fn cross_instance_restart_recovers_persisted_credentials_and_propagates_backend_errors() {
        let backend = Arc::new(MockKeychainBackend::new());

        // 1. 首个 KeychainManager 实例写入密钥后销毁（模拟进程重启）
        {
            let first_instance = KeychainManager::with_backend(
                Arc::clone(&backend) as Arc<dyn KeychainBackend>,
                DEFAULT_SECRET_CACHE_TTL,
            );
            first_instance
                .set_api_key(
                    "default",
                    SecretString::new("sk-persisted-across-restart-99"),
                )
                .expect("first instance must save secret");
            assert!(first_instance.is_configured("default").unwrap());
            assert_eq!(backend.get_calls(), 0);
        }

        // 2. 重启后的全新 KeychainManager 实例（空内存集合）：构造期零后端读取，is_configured 自动探测底层并回填缓存
        let restarted = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        assert_eq!(backend.get_calls(), 0);
        assert!(restarted.is_configured("default").unwrap());
        assert_eq!(backend.get_calls(), 1);
        assert_eq!(restarted.cached_account_count(), 1);

        // 命中缓存后的二次状态检查与实际读取不再额外访问后端
        assert!(restarted.is_configured("DEFAULT").unwrap());
        let recovered = restarted
            .read_api_key_for_generation("default")
            .expect("recovered secret must be readable from cache");
        assert_eq!(recovered.expose_secret(), "sk-persisted-across-restart-99");
        assert_eq!(backend.get_calls(), 1);

        // 3. 缺失账号探测返回 Ok(false)
        assert!(!restarted.is_configured("missing-acct").unwrap());
        assert_eq!(backend.get_calls(), 2);

        // 4. AccessDenied 与 Unavailable 必须映射为对应结构化错误，绝不伪造 Ok(false)
        let denied_mgr = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        backend.set_forced_get_error(Some(KeychainBackendError::AccessDenied(
            "os_status=-25308".to_string(),
        )));
        let denied_err = denied_mgr
            .is_configured("default")
            .expect_err("AccessDenied must propagate as AuthFailed");
        assert_eq!(denied_err.code, AppErrorCode::AuthFailed);
        assert!(serde_json::to_string(&denied_err)
            .unwrap()
            .contains("category=AccessDenied"));

        backend.set_forced_get_error(Some(KeychainBackendError::Unavailable(
            "os_status=-25291".to_string(),
        )));
        let unavail_err = denied_mgr
            .is_configured("default")
            .expect_err("Unavailable must propagate as IoError");
        assert_eq!(unavail_err.code, AppErrorCode::IoError);
        assert!(unavail_err.message.contains("category=Unavailable"));

        backend.set_forced_get_error(None);

        // 5. 清除密钥后新重启实例探测返回 Ok(false)
        restarted.clear_api_key("default").unwrap();
        let after_clear = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        assert!(!after_clear.is_configured("default").unwrap());
    }
}
