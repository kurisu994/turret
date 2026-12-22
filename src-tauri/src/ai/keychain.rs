//! 系统凭据（macOS Keychain / Windows Credential Manager 原生 FFI）封装与短期内存缓存模块

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{compiler_fence, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::ai::client::{
    normalize_endpoint_fingerprint, normalize_endpoint_fingerprint_with_options,
};
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, NativeKeychainError};

/// 固定的系统钥匙串 Service 标识
pub const KEYCHAIN_SERVICE: &str = "cn.turret.desktop.ai";

/// 非敏感密钥元数据默认文件名（持久化于应用数据目录，仅记录布尔配置态与绑定端点指纹，绝不存明文密钥）
pub const KEYCHAIN_METADATA_FILE_NAME: &str = "ai-secret-metadata.json";

/// 短期内存密钥缓存默认过期时间（5 分钟）
pub const DEFAULT_SECRET_CACHE_TTL: Duration = Duration::from_secs(300);

/// 账号与服务名规范化后的最大 UTF-8 字节长度
pub const MAX_ACCOUNT_NAME_BYTES: usize = 256;

/// 并发读写发生账号代际变化时的最大有界重试次数
const MAX_READ_EPOCH_RETRIES: usize = 3;

/// 非敏感密钥元数据持久化文件结构版本号
const KEYCHAIN_METADATA_SCHEMA_VERSION: u32 = 1;

static NEXT_METADATA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_metadata_schema_version() -> u32 {
    KEYCHAIN_METADATA_SCHEMA_VERSION
}

/// 单个系统钥匙串账号的非敏感配置元数据（绝不含任何明文密钥）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretAccountMetadata {
    /// 是否已在系统钥匙串保存密钥（纯非敏感布尔态）
    pub configured: bool,
    /// 保存该密钥时绑定的权威规范化端点指纹（如 `https://api.openai.com/v1/chat/completions`）；
    /// `None` 表示未绑定特定端点（兼容旧测试或无端点保存场景）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_endpoint_fingerprint: Option<String>,
}

/// 持久化于应用数据目录的非敏感密钥元数据文件根结构（按 `service -> account` 隔离，零明文密钥）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretMetadataFile {
    #[serde(default = "default_metadata_schema_version")]
    version: u32,
    #[serde(default)]
    services: HashMap<String, HashMap<String, SecretAccountMetadata>>,
}

enum ReadMetadataFileOutcome {
    Loaded(SecretMetadataFile),
    NotFound,
    CorruptJson,
}

/// 临时元数据文件独占清理守卫：仅在 `create_new` 成功后激活，防止失败残留临时文件
struct OwnedMetadataTempGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedMetadataTempGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedMetadataTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 读取非敏感密钥元数据文件：仅 `NotFound` 或损坏 JSON 安全视为空状态，其他真实 I/O 错误直接向上报告
fn read_metadata_file(path: &Path) -> Result<ReadMetadataFileOutcome, AppError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReadMetadataFileOutcome::NotFound);
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取 AI 凭据非敏感元数据文件 '{}' 失败: {err}",
                path.display()
            )));
        }
    };

    match serde_json::from_slice::<SecretMetadataFile>(&bytes) {
        Ok(file) => Ok(ReadMetadataFileOutcome::Loaded(file)),
        Err(_) => Ok(ReadMetadataFileOutcome::CorruptJson),
    }
}

/// 原子写入非敏感密钥元数据文件（`create_new` 唯一临时文件 + `sync_all` + 平台原生原子替换）
fn atomic_write_metadata_file(target_path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let parent = target_path
        .parent()
        .ok_or_else(|| AppError::io_error("AI 凭据元数据路径缺少父目录"))?;
    fs::create_dir_all(parent).map_err(|err| {
        AppError::io_error(format!(
            "创建 AI 凭据元数据目录 '{}' 失败: {err}",
            parent.display()
        ))
    })?;

    let seq = NEXT_METADATA_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let tmp_path = parent.join(format!(".ai-secret-metadata.{pid}.{seq}.{nonce}.tmp"));

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| {
            AppError::io_error(format!(
                "创建 AI 凭据元数据临时文件 '{}' 失败: {err}",
                tmp_path.display()
            ))
        })?;
    let mut tmp_guard = OwnedMetadataTempGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    file.write_all(bytes).map_err(|err| {
        AppError::io_error(format!(
            "写入 AI 凭据元数据临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.flush().map_err(|err| {
        AppError::io_error(format!(
            "刷新 AI 凭据元数据临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        AppError::io_error(format!(
            "同步 AI 凭据元数据临时文件 '{}' 至磁盘失败: {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    platform::atomic_replace_file(&tmp_path, target_path).map_err(|err| {
        AppError::io_error(format!(
            "原子替换 AI 凭据元数据文件 '{}' 失败: {err}",
            target_path.display()
        ))
    })?;
    tmp_guard.disarm();
    Ok(())
}

/// 校验并提取磁盘元数据文件中指定 `service` 下的合法非敏感账号条目（损坏或非法指纹条目安全忽略）
fn sanitize_service_metadata_entries(
    file: &SecretMetadataFile,
    service: &str,
) -> HashMap<String, Option<String>> {
    let mut out = HashMap::new();
    let Some(accounts) = file.services.get(service) else {
        return out;
    };
    for (raw_account, meta) in accounts {
        if !meta.configured {
            continue;
        }
        let Ok(normalized_account) = normalize_account_name(raw_account) else {
            continue;
        };
        let sanitized_fp = match meta.bound_endpoint_fingerprint.as_deref() {
            Some(raw_fp) => {
                // 元数据里若记录了非法/被篡改的端点指纹，直接丢弃该条目以免绕过绑定护栏
                match normalize_endpoint_fingerprint_with_options(raw_fp, true) {
                    Ok(valid_fp) => Some(valid_fp),
                    Err(_) => continue,
                }
            }
            None => None,
        };
        out.insert(normalized_account, sanitized_fp);
    }
    out
}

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
    /// 按规范化账号记录的非敏感绑定端点指纹（仅在 `configured_accounts` 存在时有效）
    bound_endpoints: HashMap<String, String>,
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
            bound_endpoints: HashMap::new(),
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

fn keychain_missing_on_generation_error(
    normalized_account: &str,
    stale_metadata_cleared: bool,
) -> AppError {
    AppError::auth_failed(
        "读取 API 密钥失败：系统钥匙串中未配置或已删除该账号的 API 密钥，请前往设置重新保存",
        Some("category=NotFound".to_string()),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "keychain_missing",
        "category": "NotFound",
        "stderr": "category=NotFound",
        "account": normalized_account,
        "staleMetadataCleared": stale_metadata_cleared,
    }))
}

/// 系统凭据与短期内存缓存管理器（非敏感元数据持久恢复 + 启动/设置严格零钥匙串读取 + 端点绑定硬护栏 + 首次 AI 生成按需读取 + 并发读合并 + 按账号串行写 + 短期 TTL 缓存）
pub struct KeychainManager {
    backend: Arc<dyn KeychainBackend>,
    service: String,
    cache_ttl: Duration,
    metadata_path: Mutex<Option<PathBuf>>,
    metadata_io_lock: Mutex<()>,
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
        let (configured_count, bound_endpoint_count, cached_count, mutation_epoch) = {
            let guard = self.lock_state();
            (
                guard.configured_accounts.len(),
                guard.bound_endpoints.len(),
                guard.cache.len(),
                guard.mutation_epoch,
            )
        };
        let has_metadata_path = lock_unpoisoned(&self.metadata_path).is_some();
        f.debug_struct("KeychainManager")
            .field("service", &self.service)
            .field("cache_ttl", &self.cache_ttl)
            .field("has_metadata_path", &has_metadata_path)
            .field("configured_count", &configured_count)
            .field("bound_endpoint_count", &bound_endpoint_count)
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

    /// 使用自定义凭据后端与缓存 TTL 构造纯内存态管理器（生产固定绑定 `KEYCHAIN_SERVICE`，不读写宿主磁盘且零初始钥匙串读取）
    pub fn with_backend(backend: Arc<dyn KeychainBackend>, cache_ttl: Duration) -> Self {
        Self {
            backend,
            service: KEYCHAIN_SERVICE.to_string(),
            cache_ttl,
            metadata_path: Mutex::new(None),
            metadata_io_lock: Mutex::new(()),
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        }
    }

    /// 使用自定义凭据后端、缓存 TTL 与可注入的非敏感元数据文件路径构造管理器：
    /// 立即从非敏感元数据文件恢复已配置态与绑定端点指纹，全程严格 0 次调用底层系统钥匙串 `get_secret()`
    pub fn with_backend_and_metadata_path(
        backend: Arc<dyn KeychainBackend>,
        cache_ttl: Duration,
        metadata_path: impl Into<PathBuf>,
    ) -> Self {
        let manager = Self::with_backend(backend, cache_ttl);
        let path = metadata_path.into();
        if !path.as_os_str().is_empty() {
            let _ = manager.configure_metadata_path(path);
        }
        manager
    }

    /// 使用自定义凭据后端、缓存 TTL 与应用数据目录构造管理器（自动使用 `<app_data_dir>/ai-secret-metadata.json`，全程 0 次读取系统钥匙串）
    pub fn with_backend_and_app_data_dir(
        backend: Arc<dyn KeychainBackend>,
        cache_ttl: Duration,
        app_data_dir: impl AsRef<Path>,
    ) -> Self {
        Self::with_backend_and_metadata_path(
            backend,
            cache_ttl,
            app_data_dir.as_ref().join(KEYCHAIN_METADATA_FILE_NAME),
        )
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
            metadata_path: Mutex::new(None),
            metadata_io_lock: Mutex::new(()),
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        })
    }

    /// 为已构造的管理器（如 `KeychainManager::shared()`）绑定非敏感元数据文件路径并从磁盘恢复配置态（严格 0 次调用 `get_secret()`）
    pub fn configure_metadata_path(
        &self,
        metadata_path: impl Into<PathBuf>,
    ) -> Result<(), AppError> {
        let path = metadata_path.into();
        if path.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据文件路径不能为空"));
        }

        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        *lock_unpoisoned(&self.metadata_path) = Some(path.clone());

        let disk_entries = match read_metadata_file(&path)? {
            ReadMetadataFileOutcome::Loaded(file) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                HashMap::new()
            }
        };

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        for (account, bound_fp) in disk_entries {
            // 若本进程尚未对该账号执行过写/清操作，则从持久化非敏感元数据安全恢复
            let locally_mutated = guard.account_epoch.get(&account).copied().unwrap_or(0) > 0
                || guard.cleared_at_epoch.contains_key(&account);
            if locally_mutated {
                continue;
            }
            guard.configured_accounts.insert(account.clone());
            if let Some(fp) = bound_fp {
                guard.bound_endpoints.insert(account, fp);
            } else {
                guard.bound_endpoints.remove(&account);
            }
        }
        Ok(())
    }

    /// 为已构造的管理器绑定应用数据目录（使用 `<app_data_dir>/ai-secret-metadata.json`）并恢复非敏感元数据（0 次读取系统钥匙串）
    pub fn configure_metadata_dir(&self, app_data_dir: impl AsRef<Path>) -> Result<(), AppError> {
        let dir = app_data_dir.as_ref();
        if dir.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据应用数据目录不能为空"));
        }
        self.configure_metadata_path(dir.join(KEYCHAIN_METADATA_FILE_NAME))
    }

    /// 返回当前绑定的非敏感元数据持久化路径（纯内存只读查询）
    pub fn metadata_path(&self) -> Option<PathBuf> {
        lock_unpoisoned(&self.metadata_path).clone()
    }

    /// 从当前绑定的非敏感元数据文件重新加载本 service 下的配置态（严格 0 次调用 `get_secret()`）
    pub fn reload_metadata_from_disk(&self) -> Result<(), AppError> {
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let Some(path) = self.metadata_path() else {
            return Ok(());
        };
        let disk_entries = match read_metadata_file(&path)? {
            ReadMetadataFileOutcome::Loaded(file) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                HashMap::new()
            }
        };

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.configured_accounts.clear();
        guard.bound_endpoints.clear();
        for (account, bound_fp) in disk_entries {
            guard.configured_accounts.insert(account.clone());
            if let Some(fp) = bound_fp {
                guard.bound_endpoints.insert(account, fp);
            }
        }
        Ok(())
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

    /// 持 `metadata_io_lock` 更新或删除磁盘非敏感元数据文件中的单个账号记录（绝不写入任何明文密钥）
    fn persist_account_metadata_locked(
        &self,
        normalized_account: &str,
        entry: Option<SecretAccountMetadata>,
    ) -> Result<(), AppError> {
        let Some(path) = self.metadata_path() else {
            return Ok(());
        };
        let mut file = match read_metadata_file(&path)? {
            ReadMetadataFileOutcome::Loaded(existing) => existing,
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                SecretMetadataFile {
                    version: KEYCHAIN_METADATA_SCHEMA_VERSION,
                    services: HashMap::new(),
                }
            }
        };

        match entry {
            Some(meta) if meta.configured => {
                file.services
                    .entry(self.service.clone())
                    .or_default()
                    .insert(normalized_account.to_string(), meta);
            }
            _ => {
                if let Some(svc_map) = file.services.get_mut(&self.service) {
                    svc_map.remove(normalized_account);
                    if svc_map.is_empty() {
                        file.services.remove(&self.service);
                    }
                }
            }
        }

        file.version = KEYCHAIN_METADATA_SCHEMA_VERSION;
        let encoded = serde_json::to_vec_pretty(&file).map_err(|err| {
            AppError::serialization_error(format!("序列化 AI 凭据非敏感元数据失败: {err}"))
        })?;
        atomic_write_metadata_file(&path, &encoded)
    }

    /// 在锁外自愈清理陈旧磁盘元数据：仅当复核内存态仍未重新配置该账号时才从磁盘移除，避免误删并发新写入
    fn clear_stale_disk_metadata_if_unconfigured(&self, normalized_account: &str) {
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        if self.metadata_path().is_none() {
            return;
        }
        let still_unconfigured = {
            let guard = self.lock_state();
            !guard.configured_accounts.contains(normalized_account)
        };
        if still_unconfigured {
            let _ = self.persist_account_metadata_locked(normalized_account, None);
        }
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

    /// 从非敏感应用元数据灌入单个带规范化端点绑定的已配置账号（严格零系统钥匙串访问）
    pub fn seed_configured_account_with_endpoint(
        &self,
        account: &str,
        base_url: &str,
    ) -> Result<String, AppError> {
        let normalized = normalize_account_name(account)?;
        let fingerprint = normalize_endpoint_fingerprint(base_url)?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.cleared_at_epoch.remove(&normalized);
        guard.configured_accounts.insert(normalized.clone());
        guard
            .bound_endpoints
            .insert(normalized, fingerprint.clone());
        Ok(fingerprint)
    }

    /// 查询指定账号是否已配置密钥（仅读内存/已加载的非敏感元数据，启动与打开设置页严格 0 次调用底层 `get_secret()`）
    pub fn is_configured(&self, account: &str) -> Result<bool, AppError> {
        let normalized = normalize_account_name(account)?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        if guard.configured_accounts.contains(&normalized) {
            return Ok(true);
        }
        if guard.cache.contains_key(&normalized) {
            guard.configured_accounts.insert(normalized);
            return Ok(true);
        }
        Ok(false)
    }

    /// 查询指定账号是否已配置密钥（与 `is_configured` 同源，启动与打开设置页严格 0 次调用底层 `get_secret()`）
    pub fn has_secret_configured(&self, account: &str) -> Result<bool, AppError> {
        self.is_configured(account)
    }

    /// 查询指定账号的非敏感元数据（配置态 + 绑定端点指纹；绝不触碰底层系统钥匙串）
    pub fn secret_metadata(&self, account: &str) -> Result<SecretAccountMetadata, AppError> {
        let normalized = normalize_account_name(account)?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        let configured = if guard.configured_accounts.contains(&normalized) {
            true
        } else if guard.cache.contains_key(&normalized) {
            guard.configured_accounts.insert(normalized.clone());
            true
        } else {
            false
        };
        let bound_endpoint_fingerprint = if configured {
            guard.bound_endpoints.get(&normalized).cloned()
        } else {
            None
        };
        Ok(SecretAccountMetadata {
            configured,
            bound_endpoint_fingerprint,
        })
    }

    /// 查询指定账号保存密钥时绑定的权威规范化端点指纹（严格 0 次调用底层 `get_secret()`）
    pub fn bound_endpoint_fingerprint(&self, account: &str) -> Result<Option<String>, AppError> {
        Ok(self.secret_metadata(account)?.bound_endpoint_fingerprint)
    }

    /// 按账号串行写入或更新 API 密钥（兼容无绑定端点签名），更新非敏感元数据并立即使短期缓存与在途旧读失效
    pub fn set_api_key(&self, account: &str, secret: SecretString) -> Result<(), AppError> {
        self.set_api_key_internal(account, secret, None)
    }

    /// 按账号串行写入或更新 API 密钥并绑定规范化端点指纹（默认禁止非回环明文 `http://`），原子持久化非敏感元数据
    pub fn set_api_key_for_endpoint(
        &self,
        account: &str,
        secret: SecretString,
        base_url: &str,
    ) -> Result<String, AppError> {
        self.set_api_key_for_endpoint_with_options(account, secret, base_url, false)
    }

    /// 按指定明文 HTTP 策略写入 API 密钥并绑定规范化端点指纹，原子持久化非敏感元数据后返回权威端点指纹
    pub fn set_api_key_for_endpoint_with_options(
        &self,
        account: &str,
        secret: SecretString,
        base_url: &str,
        allow_insecure_remote_http: bool,
    ) -> Result<String, AppError> {
        let fingerprint =
            normalize_endpoint_fingerprint_with_options(base_url, allow_insecure_remote_http)?;
        self.set_api_key_internal(account, secret, Some(fingerprint.clone()))?;
        Ok(fingerprint)
    }

    /// 写入或更新 API 密钥，可选绑定规范化端点指纹（`Some(url_or_fp)` 经 `normalize_endpoint_fingerprint` 校验归一化，`None` 不绑定特定端点）
    pub fn set_api_key_with_endpoint_fingerprint(
        &self,
        account: &str,
        secret: SecretString,
        base_url_or_fingerprint: Option<&str>,
    ) -> Result<(), AppError> {
        let normalized_fp = match base_url_or_fingerprint {
            Some(raw) => Some(normalize_endpoint_fingerprint(raw)?),
            None => None,
        };
        self.set_api_key_internal(account, secret, normalized_fp)
    }

    /// 在凭据更新任一步失败时，原子撤销该账号的内存可生成态（清空配置态、端点绑定、短期缓存与在途读并记录清除代际），确保 fail-closed
    fn revoke_account_memory_state_on_failure_locked(
        guard: &mut KeychainManagerState,
        normalized_account: &str,
    ) {
        Self::purge_expired_locked(guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        let next_epoch = guard.bump_account_epoch(normalized_account);
        guard.configured_accounts.remove(normalized_account);
        guard.bound_endpoints.remove(normalized_account);
        guard.cache.remove(normalized_account);
        guard.in_flight.remove(normalized_account);
        guard
            .cleared_at_epoch
            .insert(normalized_account.to_string(), next_epoch);
    }

    fn set_api_key_internal(
        &self,
        account: &str,
        secret: SecretString,
        bound_endpoint_fingerprint: Option<String>,
    ) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        validate_secret_value(&secret)?;

        let write_lock = self.account_write_lock(&normalized);
        let _write_guard = lock_unpoisoned(&write_lock);

        // 阶段 1（fail-closed 预失效）：写系统凭据前先撤销内存配置态/端点绑定/短期缓存/在途读并清除磁盘旧绑定，
        // 避免后续任一步失败后两份状态不一致仍残留旧绑定并放行生成
        {
            let mut guard = self.lock_state();
            Self::purge_expired_locked(&mut guard, Instant::now());
            guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
            guard.bump_account_epoch(&normalized);
            guard.configured_accounts.remove(&normalized);
            guard.bound_endpoints.remove(&normalized);
            guard.cache.remove(&normalized);
            guard.in_flight.remove(&normalized);
        }
        {
            let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
            if let Err(err) = self.persist_account_metadata_locked(&normalized, None) {
                let mut guard = self.lock_state();
                Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
                return Err(err);
            }
        }

        // 阶段 2：写入系统凭据后端；失败时保持内存与磁盘均处于不可生成态（fail-closed）
        if let Err(err) = self.backend.set_secret(&self.service, &normalized, &secret) {
            let mut guard = self.lock_state();
            Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
            let controlled = redact_backend_error_to_controlled(err);
            return Err(map_keychain_error(controlled, "保存 API 密钥失败"));
        }

        // 阶段 3：原子持久化新非敏感元数据；失败时清理元数据并撤销内存态，确保后续生成必被拒绝
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let meta_record = SecretAccountMetadata {
            configured: true,
            bound_endpoint_fingerprint: bound_endpoint_fingerprint.clone(),
        };
        if let Err(err) = self.persist_account_metadata_locked(&normalized, Some(meta_record)) {
            let _ = self.persist_account_metadata_locked(&normalized, None);
            let mut guard = self.lock_state();
            Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
            return Err(err);
        }

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        guard.bump_account_epoch(&normalized);
        guard.cleared_at_epoch.remove(&normalized);
        guard.cache.remove(&normalized);
        guard.in_flight.remove(&normalized);
        guard.configured_accounts.insert(normalized.clone());
        match bound_endpoint_fingerprint {
            Some(fp) => {
                guard.bound_endpoints.insert(normalized, fp);
            }
            None => {
                guard.bound_endpoints.remove(&normalized);
            }
        }
        Ok(())
    }

    /// 按账号串行清除 API 密钥（系统钥匙串不存在时视为幂等成功），同步清除内存与持久化非敏感元数据及短期缓存
    pub fn clear_api_key(&self, account: &str) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        let write_lock = self.account_write_lock(&normalized);
        let _write_guard = lock_unpoisoned(&write_lock);

        let backend_result = self.backend.delete_secret(&self.service, &normalized);

        match backend_result {
            Ok(()) | Err(KeychainBackendError::NotFound) => {
                let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
                let persist_res = self.persist_account_metadata_locked(&normalized, None);

                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, Instant::now());
                guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
                let next_epoch = guard.bump_account_epoch(&normalized);
                guard.configured_accounts.remove(&normalized);
                guard.bound_endpoints.remove(&normalized);
                guard.cache.remove(&normalized);
                guard.in_flight.remove(&normalized);
                guard.cleared_at_epoch.insert(normalized, next_epoch);
                drop(guard);

                persist_res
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

    /// 在持有 `state` 锁期间校验账号端点绑定完整性与一致性（零锁外 TOCTOU、0 次调用 `get_secret()`）
    fn verify_endpoint_binding_locked(
        guard: &KeychainManagerState,
        normalized: &str,
        target_fp: &str,
    ) -> Result<(), AppError> {
        let configured =
            guard.configured_accounts.contains(normalized) || guard.cache.contains_key(normalized);
        let bound_fp = if configured {
            guard.bound_endpoints.get(normalized)
        } else {
            None
        };
        match bound_fp {
            Some(expected_fp) => {
                if expected_fp.as_str() != target_fp {
                    let mut err = AppError::auth_failed(
                        "当前目标 AI 端点与保存 API 密钥时绑定的端点不一致，已拒绝发送请求；请前往设置重新确认端点并保存 API 密钥",
                        None,
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "ai_endpoint_binding_mismatch",
                        "account": normalized,
                        "boundEndpointFingerprint": expected_fp,
                        "targetEndpointFingerprint": target_fp,
                    }));
                    err.retryable = false;
                    return Err(err);
                }
                Ok(())
            }
            None => {
                let message = if configured {
                    "已保存的 API 密钥尚未绑定有效的目标 AI 端点，已拒绝发送请求；请前往设置核对 Base URL 并重新保存 API 密钥以建立端点绑定"
                } else {
                    "当前账号尚未配置并绑定有效的目标 AI 端点，已拒绝发送请求；请前往设置核对 Base URL 并保存 API 密钥以建立端点绑定"
                };
                let mut err = AppError::auth_failed(message, None).with_sanitized_details(
                    serde_json::json!({
                        "reason": "ai_endpoint_binding_missing",
                        "account": normalized,
                        "configured": configured,
                        "hasBoundEndpoint": false,
                        "targetEndpointFingerprint": target_fp,
                    }),
                );
                err.retryable = false;
                Err(err)
            }
        }
    }

    /// 校验目标 AI 端点与密钥非敏感元数据中记录的绑定端点指纹是否一致（严格 0 次调用底层 `get_secret()`）：
    /// - 存在有效且与目标端点一致的绑定是所有生产生成的必要条件（R2-NEW-P0-01）；
    /// - 若账号尚未建立有效端点绑定（含已配置但未绑定端点的旧凭据，或元数据缺失绑定），立即返回 `AuthFailed`（`retryable = false`，`details.reason = "ai_endpoint_binding_missing"`）；
    /// - 若已绑定端点指纹与目标规范化端点指纹不一致，立即返回 `AuthFailed`（`retryable = false`，`details.reason = "ai_endpoint_binding_mismatch"`）。
    pub fn verify_endpoint_binding(
        &self,
        account: &str,
        target_base_url: &str,
        allow_insecure_remote_http: bool,
    ) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        let target_fp = normalize_endpoint_fingerprint_with_options(
            target_base_url,
            allow_insecure_remote_http,
        )?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        Self::verify_endpoint_binding_locked(&guard, &normalized, &target_fp)
    }

    /// 实际触发生成时先校验端点绑定再按需读取系统密钥（默认禁止非回环明文 `http://`）：
    /// - 端点不匹配时严格 0 次调用底层 `get_secret()` 并立即拒绝；
    /// - 端点匹配时首次生成按需读取系统密钥；若系统钥匙串已删除则清理陈旧元数据并返回清晰未配置错误。
    pub fn resolve_api_key_for_endpoint(
        &self,
        account: &str,
        target_base_url: &str,
    ) -> Result<SecretString, AppError> {
        self.resolve_api_key_for_endpoint_at(account, target_base_url, false, Instant::now())
    }

    /// 按指定明文 HTTP 策略先校验端点绑定再按需读取系统密钥
    pub fn resolve_api_key_for_endpoint_with_options(
        &self,
        account: &str,
        target_base_url: &str,
        allow_insecure_remote_http: bool,
    ) -> Result<SecretString, AppError> {
        self.resolve_api_key_for_endpoint_at(
            account,
            target_base_url,
            allow_insecure_remote_http,
            Instant::now(),
        )
    }

    /// 指定时钟时刻先校验端点绑定再按需读取系统密钥（供确定性测试验证 TTL 与端点绑定护栏，含代际重试期原子复核防 TOCTOU）
    pub fn resolve_api_key_for_endpoint_at(
        &self,
        account: &str,
        target_base_url: &str,
        allow_insecure_remote_http: bool,
        now: Instant,
    ) -> Result<SecretString, AppError> {
        let target_fp = normalize_endpoint_fingerprint_with_options(
            target_base_url,
            allow_insecure_remote_http,
        )?;
        self.read_api_key_for_generation_internal(account, Some(&target_fp), now)
    }

    /// 仅在 AI 真正发起生成时按需读取 API 密钥（优先命中未过期缓存，并发首次读合并并复核账号代际）
    pub fn read_api_key_for_generation(&self, account: &str) -> Result<SecretString, AppError> {
        self.read_api_key_for_generation_at(account, Instant::now())
    }

    /// 指定时钟时刻按需读取 API 密钥（供确定性验证 TTL 缓存命中、并发读合并与代际复核；若系统钥匙串已删则自愈清理陈旧元数据）
    pub fn read_api_key_for_generation_at(
        &self,
        account: &str,
        now: Instant,
    ) -> Result<SecretString, AppError> {
        self.read_api_key_for_generation_internal(account, None, now)
    }

    fn read_api_key_for_generation_internal(
        &self,
        account: &str,
        required_endpoint_fp: Option<&str>,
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
                if let Some(target_fp) = required_endpoint_fp {
                    Self::verify_endpoint_binding_locked(&guard, &normalized, target_fp)?;
                }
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

                    let mut should_clean_stale_disk_metadata = false;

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
                                    let binding_res = match required_endpoint_fp {
                                        Some(target_fp) => Self::verify_endpoint_binding_locked(
                                            &guard,
                                            &normalized,
                                            target_fp,
                                        ),
                                        None => Ok(()),
                                    };
                                    if let Err(binding_err) = binding_res {
                                        drop(secret);
                                        (
                                            InFlightOutcome::Stale,
                                            LeaderDisposition::Return(Err(binding_err)),
                                        )
                                    } else {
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
                                }
                                Err(KeychainBackendError::NotFound) => {
                                    let removed_configured =
                                        guard.configured_accounts.remove(&normalized);
                                    let removed_binding =
                                        guard.bound_endpoints.remove(&normalized).is_some();
                                    let had_stale_metadata = removed_configured || removed_binding;
                                    guard.cache.remove(&normalized);
                                    should_clean_stale_disk_metadata = had_stale_metadata;
                                    let shared = InFlightOutcome::Finished(Err(
                                        KeychainBackendError::NotFound,
                                    ));
                                    let app_err = keychain_missing_on_generation_error(
                                        &normalized,
                                        had_stale_metadata,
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

                    if should_clean_stale_disk_metadata {
                        self.clear_stale_disk_metadata_if_unconfigured(&normalized);
                    }

                    slot.complete(slot_outcome);

                    match disposition {
                        LeaderDisposition::Return(res) => return res,
                        LeaderDisposition::Retry => continue,
                    }
                }
                ReadPlan::Follow { observed_gen, slot } => {
                    let outcome = slot.wait_outcome();
                    let (current_gen, cleared, binding_check) = {
                        let mut guard = self.lock_state();
                        Self::purge_expired_locked(&mut guard, now);
                        let binding_res = match required_endpoint_fp {
                            Some(target_fp) => {
                                Self::verify_endpoint_binding_locked(&guard, &normalized, target_fp)
                            }
                            None => Ok(()),
                        };
                        (
                            guard.account_generation(&normalized),
                            guard.was_cleared_after(&normalized, observed_gen.1),
                            binding_res,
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
                        binding_check?;
                        return Err(stale_concurrent_read_error());
                    }

                    match outcome {
                        InFlightOutcome::Finished(Ok(secret)) => {
                            if let Err(binding_err) = binding_check {
                                drop(secret);
                                return Err(binding_err);
                            }
                            return Ok(secret);
                        }
                        InFlightOutcome::Finished(Err(KeychainBackendError::NotFound)) => {
                            return Err(keychain_missing_on_generation_error(&normalized, false));
                        }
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
        backend.insert_raw(KEYCHAIN_SERVICE, "legacy-untracked", "sk-legacy-only-0002");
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
        assert!(manager.has_secret_configured("  OPENAI ").unwrap());
        assert!(manager.is_configured("anthropic").unwrap());
        // 严格零密钥读取：未配置或仅有历史底层密钥但无非敏感元数据的账号查询必须保持 0 次 get_secret()
        assert!(!manager.is_configured("gemini").unwrap());
        assert!(!manager.has_secret_configured("gemini").unwrap());
        assert!(!manager.is_configured("legacy-untracked").unwrap());
        assert_eq!(
            manager.secret_metadata("gemini").unwrap(),
            SecretAccountMetadata {
                configured: false,
                bound_endpoint_fingerprint: None,
            }
        );
        assert_eq!(backend.get_calls(), 0);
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
    fn cross_instance_restart_recovers_metadata_zero_read_guards_endpoint_and_cleans_stale_entry() {
        let app_data = platform::ExclusiveTempDir::new("turret-keychain-meta-restart")
            .expect("create isolated metadata dir");
        let meta_file_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
        let backend = Arc::new(MockKeychainBackend::new());
        let secret_plain = "sk-persisted-across-restart-99";
        let private_url = "https://private.gateway.example:8443/v1/";
        let expected_fp = "https://private.gateway.example:8443/v1/chat/completions";

        // 1. 首个 KeychainManager 实例绑定私有端点保存密钥后销毁（模拟进程退出），持久化非敏感元数据文件绝不含明文密钥
        {
            let first_instance = KeychainManager::with_backend_and_app_data_dir(
                Arc::clone(&backend) as Arc<dyn KeychainBackend>,
                DEFAULT_SECRET_CACHE_TTL,
                app_data.path(),
            );
            let fp = first_instance
                .set_api_key_for_endpoint("default", SecretString::new(secret_plain), private_url)
                .expect("first instance must save secret with bound endpoint");
            assert_eq!(fp, expected_fp);
            assert!(first_instance.is_configured("default").unwrap());
            assert_eq!(
                first_instance
                    .bound_endpoint_fingerprint("default")
                    .unwrap(),
                Some(expected_fp.to_string())
            );
            assert_eq!(backend.get_calls(), 0);
        }

        let raw_meta_json =
            fs::read_to_string(&meta_file_path).expect("metadata file must exist on disk");
        assert!(!raw_meta_json.contains(secret_plain));
        assert!(raw_meta_json.contains(expected_fp));

        // 2. 重启后的全新 KeychainManager 实例：构造与打开设置查询状态严格 0 次调用 get_secret()，直接从非敏感元数据恢复配置态与绑定端点
        let restarted = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert_eq!(backend.get_calls(), 0);
        assert!(restarted.is_configured("default").unwrap());
        assert!(restarted.has_secret_configured("DEFAULT").unwrap());
        assert_eq!(
            restarted.secret_metadata("default").unwrap(),
            SecretAccountMetadata {
                configured: true,
                bound_endpoint_fingerprint: Some(expected_fp.to_string()),
            }
        );
        assert!(!restarted.is_configured("missing-acct").unwrap());
        assert_eq!(backend.get_calls(), 0);
        assert_eq!(restarted.cached_account_count(), 0);

        // 3. 端点绑定硬护栏：若目标端点回落默认 https://api.openai.com/v1，拒绝生成且 0 次调用 get_secret()
        let mismatch_err = restarted
            .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
            .expect_err("endpoint mismatch must be rejected before reading keychain");
        assert_eq!(mismatch_err.code, AppErrorCode::AuthFailed);
        assert!(!mismatch_err.retryable);
        assert_eq!(
            mismatch_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_mismatch")
        );
        assert_eq!(backend.get_calls(), 0);

        // 4. 端点匹配（含大小写与尾斜杠等价变体）实际触发生成：首次才按需调用 1 次 get_secret() 并写入短期缓存
        let recovered = restarted
            .resolve_api_key_for_endpoint("default", "https://PRIVATE.GATEWAY.EXAMPLE:8443/v1")
            .expect("matching endpoint must read persisted secret on demand");
        assert_eq!(recovered.expose_secret(), secret_plain);
        assert_eq!(backend.get_calls(), 1);
        assert_eq!(restarted.cached_account_count(), 1);

        // 二次生成命中缓存，不再访问底层系统钥匙串
        let cached = restarted
            .resolve_api_key_for_endpoint("default", private_url)
            .expect("second generation must hit memory cache");
        assert_eq!(cached.expose_secret(), secret_plain);
        assert_eq!(backend.get_calls(), 1);

        // 5. 模拟外部从系统钥匙串删除密钥后重启：启动查询仍 0 次读取，首次生成返回清晰未配置错误并自愈清理内存与磁盘陈旧元数据
        backend.delete_secret(KEYCHAIN_SERVICE, "default").unwrap();
        let after_external_delete = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert!(after_external_delete.is_configured("default").unwrap());
        assert_eq!(backend.get_calls(), 1);

        let missing_err = after_external_delete
            .resolve_api_key_for_endpoint("default", private_url)
            .expect_err("externally deleted keychain entry must return AuthFailed");
        assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("keychain_missing")
        );
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("staleMetadataCleared"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(backend.get_calls(), 2);
        assert!(!after_external_delete.is_configured("default").unwrap());
        assert_eq!(
            after_external_delete
                .bound_endpoint_fingerprint("default")
                .unwrap(),
            None
        );

        // 再次重启确认磁盘上的陈旧元数据已被彻底清理（且仍 0 次调用 get_secret()）
        let restarted_after_cleanup = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert!(!restarted_after_cleanup.is_configured("default").unwrap());
        assert_eq!(backend.get_calls(), 2);

        // 6. 实际生成读取遇到 AccessDenied 与 Unavailable 必须映射为对应结构化错误且不误清元数据
        restarted_after_cleanup
            .set_api_key_for_endpoint("default", SecretString::new(secret_plain), private_url)
            .unwrap();
        backend.set_forced_get_error(Some(KeychainBackendError::AccessDenied(
            "os_status=-25308".to_string(),
        )));
        let denied_err = restarted_after_cleanup
            .resolve_api_key_for_endpoint("default", private_url)
            .expect_err("AccessDenied must propagate as AuthFailed");
        assert_eq!(denied_err.code, AppErrorCode::AuthFailed);
        assert!(serde_json::to_string(&denied_err)
            .unwrap()
            .contains("category=AccessDenied"));
        assert!(restarted_after_cleanup.is_configured("default").unwrap());

        backend.set_forced_get_error(Some(KeychainBackendError::Unavailable(
            "os_status=-25291".to_string(),
        )));
        let unavail_err = restarted_after_cleanup
            .resolve_api_key_for_endpoint("default", private_url)
            .expect_err("Unavailable must propagate as IoError");
        assert_eq!(unavail_err.code, AppErrorCode::IoError);
        assert!(unavail_err.message.contains("category=Unavailable"));
        backend.set_forced_get_error(None);

        // 7. 清除密钥同步移除持久化元数据；重启实例查询返回 false 且 0 次调用 get_secret()
        let calls_before_clear = backend.get_calls();
        restarted_after_cleanup.clear_api_key("default").unwrap();
        let after_clear = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert!(!after_clear.is_configured("default").unwrap());
        assert_eq!(
            after_clear.bound_endpoint_fingerprint("default").unwrap(),
            None
        );
        assert_eq!(backend.get_calls(), calls_before_clear);

        // 8. 损坏元数据文件安全回退未配置，严格 0 次调用 get_secret()
        fs::write(&meta_file_path, b"{corrupt json!!!").expect("corrupt metadata file");
        let after_corrupt = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert!(!after_corrupt.is_configured("default").unwrap());
        assert_eq!(backend.get_calls(), calls_before_clear);
    }

    #[test]
    fn unbound_credentials_are_rejected_with_zero_keychain_reads_until_bound() {
        let app_data = platform::ExclusiveTempDir::new("turret-keychain-unbound-reject")
            .expect("create isolated metadata dir");
        let backend = Arc::new(MockKeychainBackend::new());
        let manager = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );

        // 1. 未配置且未绑定账号直接触发绑定校验与读取：严格拒绝且 0 次 get_secret()
        let unconfigured_err = manager
            .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
            .expect_err("unconfigured unbound account must be rejected");
        assert_eq!(unconfigured_err.code, AppErrorCode::AuthFailed);
        assert!(!unconfigured_err.retryable);
        assert_eq!(
            unconfigured_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_missing")
        );
        assert_eq!(
            unconfigured_err
                .details
                .as_ref()
                .and_then(|d| d.get("configured"))
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(backend.get_calls(), 0);

        // 2. 已配置但未绑定端点的旧凭据（set_api_key 无端点 + 重启磁盘旧元数据恢复）：
        // 查询状态保持 configured=true 且 0 次 get_secret()，但任何目标端点生成一律拒绝
        manager
            .set_api_key("default", SecretString::new("sk-legacy-unbound-secret-42"))
            .expect("legacy unbound set_api_key succeeds without binding");
        assert!(manager.is_configured("default").unwrap());
        assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
        assert_eq!(backend.get_calls(), 0);

        let restarted = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert_eq!(
            restarted.secret_metadata("default").unwrap(),
            SecretAccountMetadata {
                configured: true,
                bound_endpoint_fingerprint: None,
            }
        );
        assert_eq!(backend.get_calls(), 0);

        for target in [
            "https://api.openai.com/v1",
            "https://private.corp.example/v1",
        ] {
            let err = restarted
                .resolve_api_key_for_endpoint("default", target)
                .expect_err("configured but unbound secret must be rejected");
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert!(!err.retryable);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("ai_endpoint_binding_missing")
            );
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("configured"))
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("hasBoundEndpoint"))
                    .and_then(serde_json::Value::as_bool),
                Some(false)
            );
        }
        assert_eq!(
            backend.get_calls(),
            0,
            "rejecting unbound credentials must perform strictly 0 OS keychain get_secret calls"
        );

        // 3. 重新保存密钥并建立端点绑定后，仅匹配端点允许生成且首次按需读取 1 次
        let private_url = "https://private.corp.example/v1";
        restarted
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-bound-after-resave-99"),
                private_url,
            )
            .expect("re-save key with explicit endpoint binding");
        let resolved = restarted
            .resolve_api_key_for_endpoint("default", private_url)
            .expect("bound matching endpoint must succeed");
        assert_eq!(resolved.expose_secret(), "sk-bound-after-resave-99");
        assert_eq!(backend.get_calls(), 1);

        let mismatch = restarted
            .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
            .expect_err("mismatched endpoint after binding must still be rejected");
        assert_eq!(mismatch.code, AppErrorCode::AuthFailed);
        assert_eq!(
            mismatch
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_mismatch")
        );
        assert_eq!(backend.get_calls(), 1);
    }

    #[test]
    fn credential_update_metadata_or_backend_failure_remains_fail_closed_across_restart() {
        let app_data = platform::ExclusiveTempDir::new("turret-keychain-update-fail-closed")
            .expect("create isolated metadata dir");
        let meta_file_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
        let backend = Arc::new(MockKeychainBackend::new());
        let manager = Arc::new(KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        ));

        let url_a = "https://endpoint-a.example.test/v1";
        let url_b = "https://endpoint-b.example.test/v1";

        // 先建立端点 A 有效绑定并填充短期内存缓存
        manager
            .set_api_key_for_endpoint("default", SecretString::new("sk-endpoint-a-old"), url_a)
            .expect("initial bind to endpoint A");
        let initial = manager
            .resolve_api_key_for_endpoint("default", url_a)
            .expect("read initial endpoint A key");
        assert_eq!(initial.expose_secret(), "sk-endpoint-a-old");
        assert_eq!(backend.get_calls(), 1);
        assert_eq!(manager.cached_account_count(), 1);

        // 1. 阶段 2 系统凭据写失败：必须清空内存缓存、配置态、绑定及磁盘旧绑定，后续生成必拒
        backend.set_forced_set_error(Some(KeychainBackendError::AccessDenied(
            "os_status=-25308".to_string(),
        )));
        let backend_fail_err = manager
            .set_api_key_for_endpoint("default", SecretString::new("sk-endpoint-b-new"), url_b)
            .expect_err("backend set_secret failure must propagate");
        assert_eq!(backend_fail_err.code, AppErrorCode::AuthFailed);
        backend.set_forced_set_error(None);

        assert!(!manager.is_configured("default").unwrap());
        assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
        assert_eq!(manager.cached_account_count(), 0);
        for target in [url_a, url_b] {
            let err = manager
                .resolve_api_key_for_endpoint("default", target)
                .expect_err("generation after backend update failure must be blocked");
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("ai_endpoint_binding_missing")
            );
        }
        assert_eq!(backend.get_calls(), 1);

        let restarted_after_backend_fail = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert!(!restarted_after_backend_fail
            .is_configured("default")
            .unwrap());
        assert_eq!(
            restarted_after_backend_fail
                .bound_endpoint_fingerprint("default")
                .unwrap(),
            None
        );

        // 2. 阶段 2 系统凭据写成功，但阶段 3 最终元数据持久化失败：
        // 即使系统钥匙串已写入端点 B 新密钥，阶段 1 已擦除旧磁盘绑定且阶段 3 失败撤销内存态，绝不放行向 A 或 B 生成
        manager
            .set_api_key_for_endpoint("default", SecretString::new("sk-endpoint-a-v2"), url_a)
            .expect("re-establish endpoint A binding");
        let cached_a = manager
            .resolve_api_key_for_endpoint("default", url_a)
            .expect("warm cache for endpoint A");
        assert_eq!(cached_a.expose_secret(), "sk-endpoint-a-v2");
        assert_eq!(backend.get_calls(), 2);
        assert_eq!(manager.cached_account_count(), 1);

        let set_enter = Arc::new(Barrier::new(2));
        let set_resume = Arc::new(Barrier::new(2));
        backend.set_set_barriers(Arc::clone(&set_enter), Arc::clone(&set_resume));

        let update_mgr = Arc::clone(&manager);
        let update_thread = std::thread::spawn(move || {
            update_mgr.set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-endpoint-b-partial-commit"),
                url_b,
            )
        });

        // 等待进入阶段 2（此时阶段 1 已清空内存与磁盘旧绑定）
        set_enter.wait();
        let disk_during_stage2 =
            fs::read_to_string(&meta_file_path).expect("metadata file exists during stage 2");
        assert!(
            !disk_during_stage2.contains("endpoint-a.example.test"),
            "stage 1 must revoke old disk binding before writing new OS secret"
        );
        // 用同名目录替换元数据文件，触发阶段 3 真实磁盘 I/O 失败
        fs::remove_file(&meta_file_path).expect("remove metadata file before fault injection");
        fs::create_dir(&meta_file_path).expect("create blocking directory at metadata path");
        set_resume.wait();

        let meta_fail_err = update_thread
            .join()
            .unwrap()
            .expect_err("stage 3 metadata write failure must return IoError");
        assert_eq!(meta_fail_err.code, AppErrorCode::IoError);

        // 内存处于严格 fail-closed 不可生成态，且绝不再调用 get_secret()
        assert!(!manager.is_configured("default").unwrap());
        assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
        assert_eq!(manager.cached_account_count(), 0);
        for target in [url_a, url_b] {
            let err = manager
                .resolve_api_key_for_endpoint("default", target)
                .expect_err("generation after stage 3 metadata write failure must be blocked");
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("ai_endpoint_binding_missing")
            );
        }
        assert_eq!(backend.get_calls(), 2);

        // 移除故障目录模拟磁盘恢复后重启：仍处于未绑定/不可生成态，直至用户重新保存建立绑定
        fs::remove_dir(&meta_file_path).expect("remove blocking directory");
        let restarted_after_meta_fail = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        assert!(!restarted_after_meta_fail.is_configured("default").unwrap());
        assert_eq!(
            restarted_after_meta_fail
                .resolve_api_key_for_endpoint("default", url_a)
                .expect_err("restarted instance after failed metadata write must block endpoint A")
                .code,
            AppErrorCode::AuthFailed
        );
        assert_eq!(
            restarted_after_meta_fail
                .resolve_api_key_for_endpoint("default", url_b)
                .expect_err("restarted instance after failed metadata write must block endpoint B")
                .code,
            AppErrorCode::AuthFailed
        );
        assert_eq!(backend.get_calls(), 2);

        // 重新正常保存绑定到端点 B 后恢复可用，仅端点 B 放行
        restarted_after_meta_fail
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-endpoint-b-recovered"),
                url_b,
            )
            .expect("re-save to endpoint B after recovery must succeed");
        let recovered = restarted_after_meta_fail
            .resolve_api_key_for_endpoint("default", url_b)
            .expect("endpoint B generation must succeed after clean re-save");
        assert_eq!(recovered.expose_secret(), "sk-endpoint-b-recovered");
        assert_eq!(backend.get_calls(), 3);
    }
}
