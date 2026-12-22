//! OpenAI 兼容 SSE 流式 Commit Message 客户端（纯标准库 HTTP + 零落盘加固 curl HTTPS，零 reqwest / 零平台条件分支）

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::sync::atomic::{compiler_fence, AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::ai::context::AiCommitContext;
use crate::ai::keychain::{
    normalize_account_name, sanitize_keychain_diagnostic, KeychainManager, SecretString,
};
use crate::ipc::{sanitize_diagnostic, AppError, IpcStreamFrame};
use crate::platform::{WindowsFlagsSink, CREATE_NO_WINDOW};

/// 默认连接超时时间（毫秒）
const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;

/// 默认流式读取空闲超时时间（毫秒）
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 30_000;

/// 默认模型名称
const DEFAULT_MODEL: &str = "gpt-4o-mini";

/// 默认 OpenAI 兼容服务 Base URL
const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// 默认系统钥匙串账号名
const DEFAULT_KEYCHAIN_ACCOUNT: &str = "default";

/// 默认系统提示词
const DEFAULT_SYSTEM_PROMPT: &str = "You are an expert software engineer. Write a concise, accurate Git commit message based strictly on the provided staged diff. Output only the commit message with a clear subject line and an optional blank line followed by a structured body.";

/// 单次网络/通道轮询间隔（兼顾毫秒级取消响应与低 CPU 占用）
const POLL_SLICE: Duration = Duration::from_millis(25);

/// 异步端非阻塞消费有界同步通道时的空转退避步长
const ASYNC_RECV_POLL_SLICE: Duration = Duration::from_millis(5);

/// 有界传输通道背压重试步长
const BACKPRESSURE_RETRY_SLICE: Duration = Duration::from_millis(2);

/// TCP 建连阶段短步长递增退避序列（毫秒），保障无孤儿线程且可及时取消
const CONNECT_STEP_MS: &[u64] = &[50, 100, 150, 200, 250];

/// HTTP 响应头允许的最大字节数（64 KiB）
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// 非 2xx HTTP 响应体用于诊断提取的最大字节数（8 KiB）
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// 写入错误详情摘要的最大字符数
const MAX_ERROR_EXCERPT_CHARS: usize = 512;

/// 读取非 2xx 响应体的有界等待上限
const ERROR_BODY_READ_CAP: Duration = Duration::from_millis(300);

/// SSE 单行缓冲硬上限（256 KiB）
const MAX_SSE_LINE_BYTES: usize = 256 * 1024;

/// SSE 单事件缓冲硬上限（512 KiB）
const MAX_SSE_EVENT_BYTES: usize = 512 * 1024;

/// 流式响应累计正文硬上限（2 MiB）
const MAX_ACCUMULATED_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// 传输事件有界通道容量（实施背压，防止慢消费者内存膨胀）
const TRANSPORT_CHANNEL_CAPACITY: usize = 64;

/// 终态原子状态机：运行中
const STREAM_STATE_RUNNING: u8 = 0;

/// 终态原子状态机：已裁决终态归属，正在提交终态帧
const STREAM_STATE_FINALIZING: u8 = 1;

/// 终态原子状态机：终态已提交且不可逆
const STREAM_STATE_TERMINAL: u8 = 2;

/// 跨分片响应流检测到当前 API 密钥回传时的固定脱敏错误消息
const SECRET_LEAK_BLOCKED_MESSAGE: &str =
    "检测到 AI 响应流包含当前 API 密钥，已立即中止传输并拦截输出";

/// OpenAI 兼容客户端配置
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiClientConfig {
    pub base_url: String,
    pub model: String,
    pub system_prompt: String,
    pub connect_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    pub keychain_account: String,
    /// 是否显式允许向非回环远程地址使用明文 `http://`（默认 `false`，强制远程走 `https://`）
    pub allow_insecure_remote_http: bool,
}

impl Default for AiClientConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            model: DEFAULT_MODEL.to_string(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            idle_timeout_ms: DEFAULT_IDLE_TIMEOUT_MS,
            keychain_account: DEFAULT_KEYCHAIN_ACCOUNT.to_string(),
            allow_insecure_remote_http: false,
        }
    }
}

impl AiClientConfig {
    /// 校验客户端配置（Base URL 安全策略、模型名、超时阈值与钥匙串账号名）
    pub fn validate(&self) -> Result<(), AppError> {
        let _ = parse_and_normalize_endpoint(&self.base_url, self.allow_insecure_remote_http)?;

        let model = self.model.trim();
        if model.is_empty() {
            return Err(AppError::invalid_input("AI 模型名称不能为空"));
        }
        if model.chars().any(char::is_control) {
            return Err(AppError::invalid_input("AI 模型名称不能包含控制字符"));
        }

        if self.system_prompt.contains('\0') {
            return Err(AppError::invalid_input("AI 系统提示词不能包含 NUL 字符"));
        }

        if self.connect_timeout_ms == 0 {
            return Err(AppError::invalid_input("AI 连接超时时间必须大于 0 毫秒"));
        }
        if self.idle_timeout_ms == 0 {
            return Err(AppError::invalid_input(
                "AI 流式空闲超时时间必须大于 0 毫秒",
            ));
        }

        let _ = normalize_account_name(&self.keychain_account)?;
        Ok(())
    }
}

/// 单次 AI 流式生成任务的冻结身份信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiStreamIdentity {
    pub request_id: String,
    pub operation_id: String,
    pub repo_id: String,
    pub index_version: u64,
    pub draft_revision: u64,
}

/// 可克隆的线程安全取消句柄与单一 `AtomicU8` 终态裁决状态机（`Running=0 / Finalizing=1 / Terminal=2`）
#[derive(Debug, Clone)]
pub struct AiCancelHandle {
    state: Arc<AtomicU8>,
    cancelled: Arc<AtomicBool>,
}

impl Default for AiCancelHandle {
    fn default() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(STREAM_STATE_RUNNING)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl AiCancelHandle {
    /// 创建处于 `Running(0)` 初始状态的新取消句柄
    pub fn new() -> Self {
        Self::default()
    }

    /// 触发取消（幂等操作；通过 `compare_exchange(Running -> Finalizing)` 与完成/失败路径原子裁决）
    pub fn cancel(&self) {
        let _ = self.try_cancel();
    }

    /// 尝试原子夺取取消终态权；
    /// 返回 `true` 表示取消已获胜（含重复调用），返回 `false` 表示完成/失败已先一步进入终态
    pub fn try_cancel(&self) -> bool {
        if self
            .state
            .compare_exchange(
                STREAM_STATE_RUNNING,
                STREAM_STATE_FINALIZING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            self.cancelled.store(true, Ordering::SeqCst);
            return true;
        }
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 查询当前是否已由取消路径赢得终态裁决
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 在 Runner 尚未发起终态裁决前检测外部取消是否已原子夺取状态机
    fn has_cancel_won(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.state.load(Ordering::SeqCst) != STREAM_STATE_RUNNING
    }

    /// 由 Runner 原子竞争 `Running(0) -> Finalizing(1)` 以裁决 `Completed` 或 `Failed`
    fn try_claim_terminal_for_runner(&self) -> Result<(), u8> {
        self.state
            .compare_exchange(
                STREAM_STATE_RUNNING,
                STREAM_STATE_FINALIZING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .map(|_| ())
    }

    /// 将取消获胜路径规范推进至不可逆 `Terminal(2)` 并确保 `cancelled` 标志为真
    fn commit_cancelled_terminal(&self) {
        let _ = self.state.compare_exchange(
            STREAM_STATE_RUNNING,
            STREAM_STATE_FINALIZING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        self.cancelled.store(true, Ordering::SeqCst);
        self.state.store(STREAM_STATE_TERMINAL, Ordering::SeqCst);
    }

    /// 将已进入 `Finalizing(1)` 的终态提交为不可逆 `Terminal(2)`
    fn mark_terminal(&self) {
        self.state.store(STREAM_STATE_TERMINAL, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn state_code(&self) -> u8 {
        self.state.load(Ordering::SeqCst)
    }
}

/// 解析后的结构化 Commit Message（标题行 + 正文段落）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiParsedCommitMessage {
    pub subject: String,
    pub body: String,
}

/// AI 流式生成成功返回结果（含完整原始文本、结构化拆分与唯一 `Completed` 终态帧）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiGenerationResult {
    pub raw_text: String,
    pub parsed: AiParsedCommitMessage,
    pub terminal_frame: IpcStreamFrame,
}

/// 按 `request_id` 管理进行中流式生成会话的线程安全取消注册表
#[derive(Debug, Default, Clone)]
pub struct AiStreamSessionRegistry {
    sessions: Arc<Mutex<HashMap<String, AiCancelHandle>>>,
}

impl AiStreamSessionRegistry {
    /// 创建空的流式会话注册表
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册新的活动流式会话句柄（拒绝空 ID 与重复注册）
    pub fn register(
        &self,
        request_id: impl Into<String>,
        handle: AiCancelHandle,
    ) -> Result<(), AppError> {
        let id = request_id.into();
        if id.trim().is_empty() {
            return Err(AppError::invalid_input("AI 流式会话 request_id 不能为空"));
        }
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(&id) {
            return Err(AppError::invalid_input(format!(
                "AI 流式会话 '{id}' 已存在，禁止重复注册"
            )));
        }
        guard.insert(id, handle);
        Ok(())
    }

    /// 取消指定 `request_id` 对应的活动会话（幂等，未找到返回 `false`）
    pub fn cancel(&self, request_id: &str) -> bool {
        self.try_cancel(request_id).is_some()
    }

    /// 尝试原子取消指定 `request_id` 对应的活动会话：
    /// - `None` 表示未在注册表中找到该会话；
    /// - `Some(true)` 表示取消已赢得终态裁决；
    /// - `Some(false)` 表示该会话已被完成/失败终态抢先占有。
    pub fn try_cancel(&self, request_id: &str) -> Option<bool> {
        let handle = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(request_id).cloned()
        };
        handle.map(|cancel_handle| cancel_handle.try_cancel())
    }

    /// 注销并返回指定 `request_id` 的取消句柄
    pub fn remove(&self, request_id: &str) -> Option<AiCancelHandle> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(request_id)
    }

    /// 查询指定 `request_id` 当前是否仍在注册表中
    pub fn contains(&self, request_id: &str) -> bool {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_key(request_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointScheme {
    Http,
    Https,
}

impl EndpointScheme {
    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEndpoint {
    scheme: EndpointScheme,
    host: String,
    port: u16,
    host_header: String,
    request_target: String,
    full_url: String,
}

/// 合并路径中的连续斜杠并移除尾部多余斜杠
fn collapse_path_slashes(raw_path: &str) -> String {
    let mut collapsed = String::with_capacity(raw_path.len());
    let mut prev_slash = false;
    for ch in raw_path.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    while collapsed.ends_with('/') {
        collapsed.pop();
    }
    collapsed
}

/// 判断主机名是否属于本机回环地址（`localhost` / `127.0.0.0/8` / `[::1]`）
fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback(),
        Err(_) => false,
    }
}

/// 解析并校验 authority（支持域名、IPv4、严格校验的方括号 IPv6 及可选非零端口，拒绝凭据、花括号与非 IPv6 方括号）
fn parse_authority(authority: &str, default_port: u16) -> Result<(String, u16, String), AppError> {
    if authority.is_empty() {
        return Err(AppError::invalid_input("AI Base URL 缺少有效主机名"));
    }
    if authority.contains('@') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能在主机段内嵌认证凭据，请通过系统钥匙串配置 API Key",
        ));
    }
    if authority.contains('{') || authority.contains('}') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含花括号 ({ / }) 表达式",
        ));
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(AppError::invalid_input(
                "AI Base URL 的 IPv6 主机地址缺少闭合方括号",
            ));
        };
        let ipv6_host = &after_open[..close_idx];
        if ipv6_host.is_empty() || ipv6_host.parse::<Ipv6Addr>().is_err() {
            return Err(AppError::invalid_input(
                "AI Base URL 包含非法的 IPv6 主机地址",
            ));
        }
        let rest = &after_open[close_idx + 1..];
        if rest.contains('[') || rest.contains(']') {
            return Err(AppError::invalid_input(
                "AI Base URL 主机段包含多余或非法的方括号",
            ));
        }
        let port = if rest.is_empty() {
            default_port
        } else if let Some(port_str) = rest.strip_prefix(':') {
            parse_valid_port(port_str)?
        } else {
            return Err(AppError::invalid_input(
                "AI Base URL 的 IPv6 主机后包含非法端口格式",
            ));
        };
        return Ok((ipv6_host.to_string(), port, authority.to_string()));
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含非 IPv6 方括号 ([ / ])",
        ));
    }

    let colon_count = authority.bytes().filter(|&b| b == b':').count();
    if colon_count > 1 {
        return Err(AppError::invalid_input(
            "AI Base URL 主机段包含多个冒号（IPv6 地址须使用方括号包裹）",
        ));
    }

    let (host, port) = if let Some((h, port_str)) = authority.split_once(':') {
        (h, parse_valid_port(port_str)?)
    } else {
        (authority, default_port)
    };

    if host.is_empty()
        || host == "."
        || host == ".."
        || host.starts_with('.')
        || host.contains("..")
        || host.bytes().any(|b| {
            matches!(
                b,
                b'\\'
                    | b'['
                    | b']'
                    | b'{'
                    | b'}'
                    | b'@'
                    | b'/'
                    | b'?'
                    | b'#'
                    | b'%'
                    | b'"'
                    | b'\''
                    | b'<'
                    | b'>'
                    | b'`'
                    | b','
                    | b';'
            )
        })
    {
        return Err(AppError::invalid_input("AI Base URL 主机名格式无效"));
    }

    // 纯数字/点号组合必须是严格四段 IPv4，拒绝缩写/十进制整数 IP 绕过回环判定
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') && host.parse::<Ipv4Addr>().is_err() {
        return Err(AppError::invalid_input(
            "AI Base URL 包含非法的 IPv4 主机地址",
        ));
    }

    Ok((host.to_string(), port, authority.to_string()))
}

fn parse_valid_port(port_str: &str) -> Result<u16, AppError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::invalid_input("AI Base URL 端口号格式无效"));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| AppError::invalid_input("AI Base URL 端口号超出有效范围"))?;
    if port == 0 {
        return Err(AppError::invalid_input("AI Base URL 端口号不能为 0"));
    }
    Ok(port)
}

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
fn detect_base_url_credential_injection(trimmed: &str, raw_path: &str) -> Result<(), AppError> {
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

/// 解析并归一化 OpenAI Chat Completions 端点结构（与前端 URL 安全策略严格对齐）
fn parse_and_normalize_endpoint(
    base_url: &str,
    allow_insecure_remote_http: bool,
) -> Result<ParsedEndpoint, AppError> {
    if base_url.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含控制字符或换行符",
        ));
    }

    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input("AI Base URL 不能为空"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含空白或控制字符",
        ));
    }
    if trimmed.contains('?') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含查询参数 (?)，请勿在地址中携带凭据或参数",
        ));
    }
    if trimmed.contains('#') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含片段标识符 (#)",
        ));
    }
    if trimmed.contains('{') || trimmed.contains('}') {
        return Err(AppError::invalid_input(
            "AI Base URL 不能包含花括号 ({ / }) 表达式",
        ));
    }
    if trimmed.contains('\\') {
        return Err(AppError::invalid_input("AI Base URL 不能包含反斜杠 (\\)"));
    }

    let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
        return Err(AppError::invalid_input(
            "AI Base URL 必须包含 http:// 或 https:// 协议前缀",
        ));
    };

    let scheme = if raw_scheme.eq_ignore_ascii_case("http") {
        EndpointScheme::Http
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        EndpointScheme::Https
    } else {
        return Err(AppError::invalid_input(
            "AI Base URL 仅支持 http:// 或 https:// 协议",
        ));
    };

    let auth_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let raw_path = &rest[auth_end..];

    detect_base_url_credential_injection(trimmed, raw_path)?;

    if raw_path.contains('[') || raw_path.contains(']') {
        return Err(AppError::invalid_input(
            "AI Base URL 路径不能包含方括号 ([ / ])",
        ));
    }

    let (host, port, host_header) = parse_authority(authority, scheme.default_port())?;

    if scheme == EndpointScheme::Http && !is_loopback_host(&host) && !allow_insecure_remote_http {
        return Err(AppError::invalid_input(
            "非回环远程地址默认强制要求 https:// 协议；仅本机回环地址或显式启用 allow_insecure_remote_http 时允许 http://",
        ));
    }

    let collapsed_path = collapse_path_slashes(raw_path);
    let normalized_path = if collapsed_path.ends_with("/chat/completions") {
        collapsed_path
    } else if collapsed_path.ends_with("/v1") {
        format!("{collapsed_path}/chat/completions")
    } else {
        format!("{collapsed_path}/v1/chat/completions")
    };

    let full_url = format!("{}://{}{}", scheme.as_str(), host_header, normalized_path);

    Ok(ParsedEndpoint {
        scheme,
        host,
        port,
        host_header,
        request_target: normalized_path,
        full_url,
    })
}

impl ParsedEndpoint {
    /// 生成与协议默认端口、主机大小写、IPv6 展开形态无关的权威规范化端点指纹
    fn canonical_fingerprint(&self) -> String {
        let canonical_host = if let Ok(v6) = self.host.parse::<Ipv6Addr>() {
            format!("[{v6}]")
        } else {
            self.host.to_ascii_lowercase()
        };
        if self.port == self.scheme.default_port() {
            format!(
                "{}://{}{}",
                self.scheme.as_str(),
                canonical_host,
                self.request_target
            )
        } else {
            format!(
                "{}://{}:{}{}",
                self.scheme.as_str(),
                canonical_host,
                self.port,
                self.request_target
            )
        }
    }
}

/// 归一化 OpenAI 兼容 Chat Completions 完整请求 URL
///
/// 安全与归一化规则（与前端设置校验完全对齐）：
/// - 拒绝空串、空白/控制字符、任何 query (`?`)、fragment (`#`)、userinfo (`@`)、花括号 (`{}`)、非 IPv6 方括号 (`[]`)、反斜杠与端口 `0`；
/// - 仅支持 `http://` 与 `https://`，默认对非回环主机（非 `localhost` / `127.0.0.0/8` / `[::1]`）强制要求 `https://`；
/// - 路径已以 `/chat/completions` 结尾时原样保留；以 `/v1` 结尾时补全 `/chat/completions`；其余情况补全 `/v1/chat/completions`。
pub fn normalize_chat_completions_url(base_url: &str) -> Result<String, AppError> {
    parse_and_normalize_endpoint(base_url, false).map(|endpoint| endpoint.full_url)
}

/// 计算 AI 服务 Base URL 的权威规范化端点指纹（供 `keychain.rs` 与 `lib.rs` 做端点绑定比对）：
/// - 强制经过完整 Base URL 安全校验（默认禁止非回环明文 `http://`）；
/// - 协议与主机统一转小写、IPv6 采用标准压缩形式、省略协议默认端口（http:80 / https:443），
///   并补齐标准 Chat Completions 路径（例如 `https://api.openai.com/v1/chat/completions`）。
pub fn normalize_endpoint_fingerprint(base_url: &str) -> Result<String, AppError> {
    normalize_endpoint_fingerprint_with_options(base_url, false)
}

/// 按指定明文远程 HTTP 策略计算 AI 服务 Base URL 的权威规范化端点指纹
pub fn normalize_endpoint_fingerprint_with_options(
    base_url: &str,
    allow_insecure_remote_http: bool,
) -> Result<String, AppError> {
    parse_and_normalize_endpoint(base_url, allow_insecure_remote_http)
        .map(|endpoint| endpoint.canonical_fingerprint())
}

/// 解析单行 Markdown 代码围栏头或尾（要求开头连续至少 3 个 `` ` `` 或 `~`；反引号围栏的 info 不得含 `` ` ``）
fn parse_fence_line(trimmed: &str) -> Option<(char, usize, &str)> {
    let first_byte = *trimmed.as_bytes().first()?;
    if first_byte != b'`' && first_byte != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first_byte).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if first_byte == b'`' && info.contains('`') {
        return None;
    }
    Some((first_byte as char, count, info))
}

/// 剥离成对匹配的最外层 Markdown 围栏（与前端 `composer-draft` 逐字符一致）
///
/// 规则：
/// - 规范化 `\r\n` 与独立 `\r` 为 `\n` 后按行切分；
/// - 找首尾非空白行 `first_idx` / `last_idx`（`last_idx <= first_idx` 原样返回）；
/// - 首行须为合法围栏 `(outer_char, outer_len, _)`，末行须为同字符、`close_len >= outer_len` 且 `info` 为空的闭合围栏；
/// - 中间行从 `depth = 1` 起追踪同字符且 `len >= outer_len` 的嵌套围栏（`info` 非空 `depth += 1`，`info` 为空 `depth -= 1` 且降为 0 时立刻原样返回）；
/// - 结束时须满足 `depth == 1`，否则原样返回。
pub fn strip_outer_commit_fence(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let Some(first_idx) = lines.iter().position(|line| !line.trim().is_empty()) else {
        return raw.to_string();
    };
    let Some(last_idx) = lines.iter().rposition(|line| !line.trim().is_empty()) else {
        return raw.to_string();
    };
    if last_idx <= first_idx {
        return raw.to_string();
    }

    let Some((outer_char, outer_len, _outer_info)) = parse_fence_line(lines[first_idx].trim())
    else {
        return raw.to_string();
    };

    let Some((close_char, close_len, close_info)) = parse_fence_line(lines[last_idx].trim()) else {
        return raw.to_string();
    };
    if close_char != outer_char || close_len < outer_len || !close_info.is_empty() {
        return raw.to_string();
    }

    // 追踪围栏嵌套深度：防止将两段独立代码块的首尾误判为包裹全文的同一对最外层围栏，
    // 同时正确支持外层 ```gitcommit 内嵌 ```rust ... ``` 子代码块。
    let mut depth: usize = 1;
    for line in &lines[(first_idx + 1)..last_idx] {
        let Some((ch, len, info)) = parse_fence_line(line.trim()) else {
            continue;
        };
        if ch == outer_char && len >= outer_len {
            if info.is_empty() {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return raw.to_string();
                }
            } else {
                depth += 1;
            }
        }
    }

    if depth != 1 {
        return raw.to_string();
    }

    lines[(first_idx + 1)..last_idx].join("\n")
}

/// 将模型生成的原始 Commit Message 解析为 `subject` 与 `body`（与前端 `composer-draft` 逐字符一致）
///
/// 规则：
/// - 先经 `strip_outer_commit_fence` 处理并规范化 `\r\n` / `\r` 为 `\n` 切行；
/// - 取首条非空白行经 `trim` 作为 `subject`；
/// - 若 `subject` 之后全为空白行则 `body = ""`；
/// - 否则仅当紧随 `subject` 的首行 `rest[0]` 为空白行时消费这唯一 1 行作为约定分隔符，
///   完整保留正文首尾空行及内部全部换行结构。
pub fn parse_commit_message(raw: &str) -> AiParsedCommitMessage {
    let stripped = strip_outer_commit_fence(raw);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let Some(subject_idx) = lines.iter().position(|line| !line.trim().is_empty()) else {
        return AiParsedCommitMessage {
            subject: String::new(),
            body: String::new(),
        };
    };

    let subject = lines[subject_idx].trim().to_string();
    let rest = &lines[(subject_idx + 1)..];
    if rest.iter().all(|line| line.trim().is_empty()) {
        return AiParsedCommitMessage {
            subject,
            body: String::new(),
        };
    }

    let body_lines = if rest[0].trim().is_empty() {
        &rest[1..]
    } else {
        rest
    };

    AiParsedCommitMessage {
        subject,
        body: body_lines.join("\n"),
    }
}

/// 跨 UTF-8 多字节与 WHATWG SSE 标准事件边界的增量 OpenAI SSE 解码器
///
/// 严格遵守 WHATWG SSE 规范：
/// - 统一支持 `\r\n`、`\n` 与独立 `\r` 行结束符（跨分片拆分 `\r` / `\n` 同样安全）；
/// - 缓存当前事件的 `event` 与全部 `data` 行，仅在收到空行时才派发事件（禁止提前消费 `data`）；
/// - 强制限制单行缓冲（256 KiB）与单事件缓冲（512 KiB），超限立即返回受控错误。
#[derive(Debug, Default)]
pub struct SseIncrementalDecoder {
    utf8_pending: Vec<u8>,
    line_buffer: String,
    bom_checked: bool,
    skip_next_lf: bool,
    current_event_type: Option<String>,
    event_data_lines: Vec<String>,
    current_event_bytes: usize,
    done: bool,
}

impl SseIncrementalDecoder {
    /// 创建新的增量 SSE 解码器
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回流是否已收到 `[DONE]` 结束标记
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// 喂入任意分片的原始字节，按 UTF-8 与 WHATWG SSE 空行事件边界增量产出 OpenAI `delta.content` 片段
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Result<Vec<String>, AppError> {
        if self.done || bytes.is_empty() {
            return Ok(Vec::new());
        }

        self.utf8_pending.extend_from_slice(bytes);
        let mut emitted = Vec::new();
        self.drain_valid_utf8_prefix(&mut emitted)?;
        Ok(emitted)
    }

    /// 结束流并校验不存在截断 UTF-8、未完成行或未以空行结束的半截事件
    pub fn finish(&mut self) -> Result<Vec<String>, AppError> {
        if self.done {
            self.clear_buffers();
            return Ok(Vec::new());
        }

        if !self.utf8_pending.is_empty() {
            self.clear_buffers();
            return Err(AppError::serialization_error(
                "SSE 流结束时存在不完整的 UTF-8 多字节序列",
            ));
        }

        if !self.line_buffer.is_empty() {
            let tail = std::mem::take(&mut self.line_buffer);
            // 容忍流末独立注释行，或未补尾换行的唯一 `data: [DONE]` 结束标记
            if tail.starts_with(':') && self.event_data_lines.is_empty() {
                self.current_event_type = None;
                self.current_event_bytes = 0;
                return Ok(Vec::new());
            }
            if let Some(rest) = tail.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest).trim();
                let is_error_event = self
                    .current_event_type
                    .as_deref()
                    .is_some_and(|et| et.eq_ignore_ascii_case("error"));
                if value == "[DONE]" && self.event_data_lines.is_empty() && !is_error_event {
                    self.done = true;
                    self.clear_buffers();
                    return Ok(Vec::new());
                }
            }
            self.clear_buffers();
            return Err(AppError::io_error("SSE 流在未完成的行尾意外结束"));
        }

        if !self.event_data_lines.is_empty() {
            let is_error_event = self
                .current_event_type
                .as_deref()
                .is_some_and(|et| et.eq_ignore_ascii_case("error"));
            if self.event_data_lines.len() == 1
                && self.event_data_lines[0].trim() == "[DONE]"
                && !is_error_event
            {
                self.done = true;
                self.clear_buffers();
                return Ok(Vec::new());
            }
            self.clear_buffers();
            if is_error_event {
                return Err(AppError::io_error("AI 服务流内返回未闭合的错误事件"));
            }
            return Err(AppError::io_error("SSE 流在事件未以空行结束前意外断开"));
        }

        self.current_event_type = None;
        self.current_event_bytes = 0;
        Ok(Vec::new())
    }

    fn clear_buffers(&mut self) {
        self.utf8_pending.clear();
        self.line_buffer.clear();
        self.event_data_lines.clear();
        self.current_event_type = None;
        self.current_event_bytes = 0;
    }

    fn drain_valid_utf8_prefix(&mut self, emitted: &mut Vec<String>) -> Result<(), AppError> {
        match std::str::from_utf8(&self.utf8_pending) {
            Ok(valid) => {
                let owned = valid.to_string();
                self.utf8_pending.clear();
                self.process_decoded_str(&owned, emitted)
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    let owned = std::str::from_utf8(&self.utf8_pending[..valid_up_to])
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    self.utf8_pending.drain(..valid_up_to);
                    self.process_decoded_str(&owned, emitted)?;
                }
                if err.error_len().is_none() {
                    // 末尾是不完整的多字节 UTF-8 序列，等待下一分片补齐
                    return Ok(());
                }
                self.clear_buffers();
                Err(AppError::serialization_error(
                    "SSE 流包含非法 UTF-8 字节序列",
                ))
            }
        }
    }

    fn process_decoded_str(
        &mut self,
        text: &str,
        emitted: &mut Vec<String>,
    ) -> Result<(), AppError> {
        if self.done || text.is_empty() {
            return Ok(());
        }
        let content = if !self.bom_checked {
            self.bom_checked = true;
            text.strip_prefix('\u{FEFF}').unwrap_or(text)
        } else {
            text
        };

        let bytes = content.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            if self.done {
                self.clear_buffers();
                return Ok(());
            }

            if self.skip_next_lf {
                self.skip_next_lf = false;
                if bytes[cursor] == b'\n' {
                    cursor += 1;
                    continue;
                }
            }

            // CR / LF 均为单字节 ASCII，必然位于合法 UTF-8 字符边界
            let mut rel_end = 0usize;
            while cursor + rel_end < bytes.len()
                && bytes[cursor + rel_end] != b'\n'
                && bytes[cursor + rel_end] != b'\r'
            {
                rel_end += 1;
            }

            if rel_end > 0 {
                let segment = &content[cursor..cursor + rel_end];
                if self.line_buffer.len().saturating_add(segment.len()) > MAX_SSE_LINE_BYTES {
                    self.clear_buffers();
                    return Err(AppError::io_error(format!(
                        "SSE 单行缓冲超过上限（{MAX_SSE_LINE_BYTES} 字节）"
                    )));
                }
                self.line_buffer.push_str(segment);
                cursor += rel_end;
            }

            if cursor < bytes.len() {
                let delim = bytes[cursor];
                cursor += 1;
                if delim == b'\r' {
                    self.skip_next_lf = true;
                }
                let line = std::mem::take(&mut self.line_buffer);
                self.process_line(&line, emitted)?;
            }
        }
        Ok(())
    }

    fn process_line(&mut self, line: &str, emitted: &mut Vec<String>) -> Result<(), AppError> {
        if self.done {
            return Ok(());
        }

        if line.is_empty() {
            return self.dispatch_event(emitted);
        }

        // SSE 规范：以 ':' 开头的行为注释/心跳行，直接忽略
        if line.starts_with(':') {
            return Ok(());
        }

        let (field, raw_value) = match line.split_once(':') {
            Some((name, val)) => (name, val.strip_prefix(' ').unwrap_or(val)),
            None => (line, ""),
        };

        match field {
            "event" => {
                let event_name = raw_value.trim().to_string();
                let prev_len = self.current_event_type.as_ref().map_or(0, String::len);
                let next_bytes = self
                    .current_event_bytes
                    .saturating_sub(prev_len)
                    .saturating_add(event_name.len());
                if next_bytes > MAX_SSE_EVENT_BYTES {
                    self.clear_buffers();
                    return Err(AppError::io_error(format!(
                        "SSE 单事件缓冲超过上限（{MAX_SSE_EVENT_BYTES} 字节）"
                    )));
                }
                self.current_event_bytes = next_bytes;
                self.current_event_type = Some(event_name);
            }
            "data" => {
                let sep_len = usize::from(!self.event_data_lines.is_empty());
                let next_bytes = self
                    .current_event_bytes
                    .saturating_add(sep_len)
                    .saturating_add(raw_value.len());
                if next_bytes > MAX_SSE_EVENT_BYTES {
                    self.clear_buffers();
                    return Err(AppError::io_error(format!(
                        "SSE 单事件缓冲超过上限（{MAX_SSE_EVENT_BYTES} 字节）"
                    )));
                }
                self.current_event_bytes = next_bytes;
                self.event_data_lines.push(raw_value.to_string());
            }
            // 按 WHATWG SSE 规范忽略 id、retry 及未知字段
            _ => {}
        }

        Ok(())
    }

    fn dispatch_event(&mut self, emitted: &mut Vec<String>) -> Result<(), AppError> {
        let event_type = self.current_event_type.take();
        self.current_event_bytes = 0;
        if self.event_data_lines.is_empty() {
            return Ok(());
        }
        let joined = self.event_data_lines.join("\n");
        self.event_data_lines.clear();

        let is_error_event = event_type
            .as_deref()
            .is_some_and(|et| et.eq_ignore_ascii_case("error"));
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            if is_error_event {
                return Err(AppError::io_error("AI 服务流内返回错误事件"));
            }
            return Ok(());
        }
        if trimmed == "[DONE]" {
            if is_error_event {
                return Err(AppError::io_error("AI 服务流内返回错误事件: [DONE]"));
            }
            self.done = true;
            return Ok(());
        }

        if is_error_event {
            let detail = serde_json::from_str::<serde_json::Value>(trimmed)
                .ok()
                .and_then(|val| {
                    val.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                        .or_else(|| val.get("message").and_then(|m| m.as_str()))
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| "未提供错误详情".to_string());
            return Err(AppError::io_error(format!(
                "AI 服务流内返回错误事件: {detail}"
            )));
        }

        let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
            AppError::serialization_error(format!("解析 OpenAI SSE JSON 负载失败: {err}"))
        })?;
        if let Some(delta) = extract_openai_delta_from_value(&value, event_type.as_deref())? {
            emitted.push(delta);
        }
        Ok(())
    }
}

fn extract_openai_delta_from_value(
    value: &serde_json::Value,
    event_type: Option<&str>,
) -> Result<Option<String>, AppError> {
    if let Some(err_obj) = value.get("error").filter(|v| !v.is_null()) {
        let detail = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| err_obj.to_string());
        return Err(AppError::io_error(format!("AI 服务流内返回错误: {detail}")));
    }

    if event_type.is_some_and(|et| et.eq_ignore_ascii_case("error")) {
        let detail = value
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| value.to_string());
        return Err(AppError::io_error(format!(
            "AI 服务流内返回错误事件: {detail}"
        )));
    }

    let content = value
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|choice| {
            choice
                .get("delta")
                .and_then(|d| d.get("content"))
                .or_else(|| choice.get("message").and_then(|m| m.get("content")))
        })
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Ok(content)
}

/// Drop 时自动清零并插入内存栅栏的字节缓冲包装
struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.fill(0);
        compiler_fence(Ordering::SeqCst);
        self.0.clear();
    }
}

/// 擦除字符串底层字节并清空内容，防止敏感残片滞留堆内存
fn zeroize_string(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    bytes.fill(0);
    compiler_fence(Ordering::SeqCst);
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut pos = idx;
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    let rem = remainder;
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn percent_encode_rfc3986(input: &str, uppercase: bool) -> String {
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    const LOWER: &[u8; 16] = b"0123456789abcdef";
    let hex = if uppercase { UPPER } else { LOWER };
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex[(b >> 4) as usize] as char);
            out.push(hex[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn escape_json_secret(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn starts_with_ascii_case_insensitive(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

struct SecretWatchPattern {
    text: String,
    ascii_case_insensitive: bool,
}

impl Drop for SecretWatchPattern {
    fn drop(&mut self) {
        zeroize_string(&mut self.text);
    }
}

/// 跨分片流式已知密钥拦截器（P0-02）
///
/// 在发射任何 `Delta` 帧之前运行：
/// - 同时监测当前会话 API Key 的原始形态、`Bearer <key>`（ASCII 大小写无关）、URL 百分号编码、JSON 转义及 Base64 形态；
/// - 动态保留所有可能成为上述形态前缀的最长尾部（上限 `max_pattern.len() - 1` 字节，严格对齐 UTF-8 字符边界），
///   既保证正常流零额外延迟，又在代理把密钥拆到多个连续 `Delta` 时做到零字节泄露；
/// - 一旦命中立即清空并擦除待发缓冲，返回 `Err(())` 阻断后续输出。
struct StreamSecretGuard {
    patterns: Vec<SecretWatchPattern>,
    max_holdback: usize,
    pending: String,
}

impl StreamSecretGuard {
    fn new(raw_secret: &str) -> Self {
        let mut patterns: Vec<SecretWatchPattern> = Vec::new();
        let push_unique = |list: &mut Vec<SecretWatchPattern>,
                           candidate: String,
                           ascii_case_insensitive: bool| {
            if candidate.is_empty() {
                return;
            }
            if list.iter().any(|existing| {
                existing.ascii_case_insensitive == ascii_case_insensitive
                    && existing.text == candidate
            }) {
                return;
            }
            list.push(SecretWatchPattern {
                text: candidate,
                ascii_case_insensitive,
            });
        };

        if !raw_secret.is_empty() {
            push_unique(&mut patterns, raw_secret.to_string(), false);

            let trimmed = raw_secret.trim();
            if !trimmed.is_empty() {
                if trimmed != raw_secret {
                    push_unique(&mut patterns, trimmed.to_string(), false);
                }
                push_unique(&mut patterns, format!("bearer {trimmed}"), true);

                let json_escaped = escape_json_secret(trimmed);
                if json_escaped != trimmed {
                    push_unique(&mut patterns, json_escaped, false);
                }

                let pct_upper = percent_encode_rfc3986(trimmed, true);
                if pct_upper != trimmed {
                    push_unique(&mut patterns, pct_upper, false);
                }
                let pct_lower = percent_encode_rfc3986(trimmed, false);
                if pct_lower != trimmed {
                    push_unique(&mut patterns, pct_lower, false);
                }

                if trimmed.len() >= 8 {
                    let b64_std = encode_base64_standard(trimmed.as_bytes());
                    let b64_std_unpadded = b64_std.trim_end_matches('=').to_string();
                    let b64_url = b64_std.replace('+', "-").replace('/', "_");
                    let b64_url_unpadded = b64_url.trim_end_matches('=').to_string();
                    push_unique(&mut patterns, b64_std, false);
                    push_unique(&mut patterns, b64_std_unpadded, false);
                    push_unique(&mut patterns, b64_url, false);
                    push_unique(&mut patterns, b64_url_unpadded, false);
                }
            }
        }

        let max_holdback = patterns
            .iter()
            .map(|p| p.text.len().saturating_sub(1))
            .max()
            .unwrap_or(0);

        Self {
            patterns,
            max_holdback,
            pending: String::new(),
        }
    }

    fn contains_any_pattern(&self, haystack: &str) -> bool {
        self.patterns.iter().any(|pattern| {
            if pattern.ascii_case_insensitive {
                contains_ascii_case_insensitive(haystack, &pattern.text)
            } else {
                haystack.contains(pattern.text.as_str())
            }
        })
    }

    fn is_prefix_of_any_pattern(&self, suffix: &str) -> bool {
        if suffix.is_empty() {
            return false;
        }
        self.patterns.iter().any(|pattern| {
            suffix.len() < pattern.text.len()
                && if pattern.ascii_case_insensitive {
                    starts_with_ascii_case_insensitive(&pattern.text, suffix)
                } else {
                    pattern.text.starts_with(suffix)
                }
        })
    }

    fn compute_hold_start(&self) -> usize {
        if self.pending.is_empty() || self.max_holdback == 0 {
            return self.pending.len();
        }
        let scan_start = floor_char_boundary(
            &self.pending,
            self.pending.len().saturating_sub(self.max_holdback),
        );
        for (rel_idx, _) in self.pending[scan_start..].char_indices() {
            let candidate_start = scan_start + rel_idx;
            if self.is_prefix_of_any_pattern(&self.pending[candidate_start..]) {
                return candidate_start;
            }
        }
        self.pending.len()
    }

    /// 喂入单个待发文本分片，返回可立即安全发出的前缀；若命中任何密钥形态则清空缓冲并返回 `Err(())`
    fn push(&mut self, chunk: &str) -> Result<Option<String>, ()> {
        if chunk.is_empty() {
            return Ok(None);
        }
        if self.patterns.is_empty() {
            return Ok(Some(chunk.to_string()));
        }

        self.pending.push_str(chunk);
        if self.contains_any_pattern(&self.pending) {
            self.clear();
            return Err(());
        }

        let hold_start = self.compute_hold_start();
        if hold_start == 0 {
            return Ok(None);
        }
        if hold_start >= self.pending.len() {
            return Ok(Some(std::mem::take(&mut self.pending)));
        }

        let safe_prefix = self.pending[..hold_start].to_string();
        self.pending.drain(..hold_start);
        Ok(Some(safe_prefix))
    }

    /// 流正常结束时冲刷剩余安全尾部（再次核验绝不含已知密钥）
    fn finish(&mut self) -> Result<Option<String>, ()> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        if self.contains_any_pattern(&self.pending) {
            self.clear();
            return Err(());
        }
        Ok(Some(std::mem::take(&mut self.pending)))
    }

    /// 立即清零并丢弃所有未发尾部缓冲
    fn clear(&mut self) {
        zeroize_string(&mut self.pending);
    }
}

impl Drop for StreamSecretGuard {
    fn drop(&mut self) {
        self.clear();
    }
}

/// 唯一终态帧发射器（维护从 1 严格递增的 `seq` 与终态幂等守卫，防止终态后残留帧或双终态）
struct StreamFrameEmitter<F>
where
    F: FnMut(IpcStreamFrame),
{
    request_id: String,
    operation_id: String,
    next_seq: u64,
    terminal_emitted: bool,
    on_frame: F,
}

impl<F> StreamFrameEmitter<F>
where
    F: FnMut(IpcStreamFrame),
{
    fn new(request_id: impl Into<String>, operation_id: impl Into<String>, on_frame: F) -> Self {
        Self {
            request_id: request_id.into(),
            operation_id: operation_id.into(),
            next_seq: 1,
            terminal_emitted: false,
            on_frame,
        }
    }

    fn emit_delta(&mut self, chunk: String) -> bool {
        if self.terminal_emitted || chunk.is_empty() {
            return false;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        (self.on_frame)(IpcStreamFrame::Delta {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
            chunk,
        });
        true
    }

    fn emit_completed(&mut self, state_version: u64) -> Option<IpcStreamFrame> {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = IpcStreamFrame::Completed {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
            state_version,
        };
        (self.on_frame)(frame.clone());
        Some(frame)
    }

    fn emit_cancelled(&mut self) -> Option<IpcStreamFrame> {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = IpcStreamFrame::Cancelled {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
        };
        (self.on_frame)(frame.clone());
        Some(frame)
    }

    fn emit_failed(&mut self, error: AppError) -> Option<IpcStreamFrame> {
        if self.terminal_emitted {
            return None;
        }
        self.terminal_emitted = true;
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = IpcStreamFrame::Failed {
            request_id: self.request_id.clone(),
            operation_id: self.operation_id.clone(),
            seq,
            error,
        };
        (self.on_frame)(frame.clone());
        Some(frame)
    }
}

/// 对任意文本执行钥匙串与全局双重脱敏，并显式擦除本次会话的已知密钥明文及常见编码形态
fn scrub_text(raw: &str, known_secrets: &[&str]) -> String {
    let mut cleaned = sanitize_keychain_diagnostic(raw, known_secrets);
    for secret in known_secrets {
        if !secret.is_empty() {
            cleaned = cleaned.replace(secret, "[REDACTED]");
            let trimmed = secret.trim();
            if !trimmed.is_empty() {
                if trimmed != *secret {
                    cleaned = cleaned.replace(trimmed, "[REDACTED]");
                }
                let pct_upper = percent_encode_rfc3986(trimmed, true);
                if pct_upper != trimmed {
                    cleaned = cleaned.replace(&pct_upper, "[REDACTED]");
                }
                let pct_lower = percent_encode_rfc3986(trimmed, false);
                if pct_lower != trimmed {
                    cleaned = cleaned.replace(&pct_lower, "[REDACTED]");
                }
                let json_escaped = escape_json_secret(trimmed);
                if json_escaped != trimmed {
                    cleaned = cleaned.replace(&json_escaped, "[REDACTED]");
                }
                if trimmed.len() >= 8 {
                    let b64_std = encode_base64_standard(trimmed.as_bytes());
                    let b64_unpadded = b64_std.trim_end_matches('=');
                    cleaned = cleaned.replace(&b64_std, "[REDACTED]");
                    if !b64_unpadded.is_empty() {
                        cleaned = cleaned.replace(b64_unpadded, "[REDACTED]");
                    }
                }
            }
        }
    }
    sanitize_diagnostic(&cleaned)
}

fn scrub_json_value(value: serde_json::Value, known_secrets: &[&str]) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => {
            serde_json::Value::String(scrub_text(&text, known_secrets))
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .into_iter()
                .map(|item| scrub_json_value(item, known_secrets))
                .collect(),
        ),
        serde_json::Value::Object(map) => {
            let cleaned = map
                .into_iter()
                .map(|(k, v)| (k, scrub_json_value(v, known_secrets)))
                .collect();
            serde_json::Value::Object(cleaned)
        }
        other => other,
    }
}

/// 对 `AppError` 的消息与结构化详情执行双重脱敏兜底并补齐 `operation_id`
fn scrub_app_error(mut error: AppError, known_secrets: &[&str], operation_id: &str) -> AppError {
    error.message = scrub_text(&error.message, known_secrets);
    error.details = error
        .details
        .map(|details| scrub_json_value(details, known_secrets));
    if error.operation_id.is_none() {
        error.operation_id = Some(operation_id.to_string());
    }
    error
}

fn make_cancelled_error(operation_id: &str, message: &str) -> AppError {
    AppError::cancelled(Some(operation_id.to_string()), message, None, None)
}

fn make_retryable_io_error(message: impl Into<String>) -> AppError {
    let mut err = AppError::io_error(message);
    err.retryable = true;
    err
}

fn make_secret_leak_blocked_error(operation_id: &str) -> AppError {
    let mut err = AppError::io_error(SECRET_LEAK_BLOCKED_MESSAGE);
    err.retryable = false;
    err.operation_id = Some(operation_id.to_string());
    err.details = Some(serde_json::json!({
        "reason": "secret_leak_blocked",
    }));
    err
}

fn build_chat_completions_body(
    config: &AiClientConfig,
    context: &AiCommitContext,
) -> Result<Vec<u8>, AppError> {
    let mut messages = Vec::with_capacity(2);
    if !config.system_prompt.trim().is_empty() {
        messages.push(serde_json::json!({
            "role": "system",
            "content": config.system_prompt,
        }));
    }
    messages.push(serde_json::json!({
        "role": "user",
        "content": context.prompt_text,
    }));

    let payload = serde_json::json!({
        "model": config.model.trim(),
        "stream": true,
        "messages": messages,
    });
    serde_json::to_vec(&payload)
        .map_err(|err| AppError::serialization_error(format!("序列化 OpenAI 请求体失败: {err}")))
}

/// 后台阻塞传输线程向异步流控循环发送的事件（经有界同步通道背压传递）
enum TransportEvent {
    Head { framing_delimited: bool },
    Bytes(Vec<u8>),
    Eof,
    Cancelled,
    Failed(Box<AppError>),
}

/// 底层传输参数包（纯 owned，可安全送入 `tokio::task::spawn_blocking`）
struct TransportParams {
    endpoint: ParsedEndpoint,
    body: Vec<u8>,
    secret: Arc<SecretString>,
    connect_timeout: Duration,
    idle_timeout: Duration,
    cancel: AiCancelHandle,
    internal_stop: Arc<AtomicBool>,
}

impl TransportParams {
    fn should_stop(&self) -> bool {
        self.cancel.has_cancel_won() || self.internal_stop.load(Ordering::SeqCst)
    }
}

/// HTTP 响应头解析结果
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpHead {
    status_code: u16,
    status_reason: String,
    is_chunked: bool,
    content_length: Option<usize>,
    has_content_encoding: bool,
}

fn find_http_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let crlf_pos = buf.windows(4).position(|w| w == b"\r\n\r\n");
    let lf_pos = buf.windows(2).position(|w| w == b"\n\n");
    match (crlf_pos, lf_pos) {
        (Some(a), Some(b)) => {
            if a <= b {
                Some((a, 4))
            } else {
                Some((b, 2))
            }
        }
        (Some(a), None) => Some((a, 4)),
        (None, Some(b)) => Some((b, 2)),
        (None, None) => None,
    }
}

fn parse_single_http_head(raw_head: &[u8]) -> Result<ParsedHttpHead, AppError> {
    let text = String::from_utf8_lossy(raw_head);
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));

    let status_line = lines
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| AppError::io_error("AI 服务返回空的 HTTP 响应状态行"))?;

    let version_end = status_line
        .find(|ch: char| ch.is_ascii_whitespace())
        .ok_or_else(|| AppError::io_error("AI 服务返回格式非法的 HTTP 状态行"))?;
    let version = &status_line[..version_end];
    if !version.starts_with("HTTP/") {
        return Err(AppError::io_error(format!(
            "AI 服务返回无法识别的 HTTP 协议头: {version}"
        )));
    }
    let after_version = status_line[version_end..].trim_start();
    let (code_str, reason_str) = match after_version.find(|ch: char| ch.is_ascii_whitespace()) {
        Some(idx) => (&after_version[..idx], after_version[idx..].trim()),
        None => (after_version, ""),
    };
    let status_code = code_str
        .parse::<u16>()
        .map_err(|_| AppError::io_error(format!("AI 服务返回非法 HTTP 状态码: {code_str}")))?;

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    let mut has_content_encoding = false;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, val)) = line.split_once(':') {
            let header_name = name.trim();
            let header_value = val.trim();
            if header_name.eq_ignore_ascii_case("transfer-encoding")
                && header_value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
            {
                is_chunked = true;
            } else if header_name.eq_ignore_ascii_case("content-length") {
                let parsed_len = header_value.parse::<usize>().map_err(|_| {
                    AppError::io_error(format!(
                        "AI 服务返回非法 Content-Length 头: '{header_value}'"
                    ))
                })?;
                if let Some(prev) = content_length {
                    if prev != parsed_len {
                        return Err(AppError::io_error(
                            "AI 服务返回相互冲突的多个 Content-Length 响应头",
                        ));
                    }
                } else {
                    content_length = Some(parsed_len);
                }
            } else if header_name.eq_ignore_ascii_case("content-encoding")
                && !header_value.is_empty()
                && !header_value.eq_ignore_ascii_case("identity")
            {
                has_content_encoding = true;
            }
        }
    }

    if is_chunked {
        content_length = None;
    }

    Ok(ParsedHttpHead {
        status_code,
        status_reason: reason_str.to_string(),
        is_chunked,
        content_length,
        has_content_encoding,
    })
}

/// 尝试从累积缓冲中解析出最终 HTTP 响应头（自动跳过 `1xx` 及代理 `200 Connection established` 隧道头）
fn try_extract_http_head(
    buf: &mut Vec<u8>,
    allow_proxy_connect_header: bool,
) -> Result<Option<ParsedHttpHead>, AppError> {
    loop {
        let Some((sep_pos, sep_len)) = find_http_header_end(buf) else {
            if buf.len() > MAX_HTTP_HEADER_BYTES {
                return Err(AppError::io_error("AI 服务 HTTP 响应头超过大小上限"));
            }
            return Ok(None);
        };

        let head = parse_single_http_head(&buf[..sep_pos])?;
        buf.drain(..sep_pos + sep_len);

        let is_informational = (100..200).contains(&head.status_code);
        let is_proxy_connect = allow_proxy_connect_header
            && head.status_code == 200
            && head
                .status_reason
                .to_ascii_lowercase()
                .contains("connection established");

        if is_informational || is_proxy_connect {
            continue;
        }

        return Ok(Some(head));
    }
}

/// 根据非 2xx HTTP 状态码与脱敏后的错误响应体构造统一 `AppError`
fn map_http_error_status(
    status_code: u16,
    status_reason: &str,
    raw_body: &[u8],
    known_secret: &str,
) -> AppError {
    let raw_text = String::from_utf8_lossy(raw_body);
    let cleaned = scrub_text(raw_text.trim(), &[known_secret]);
    let excerpt: String = cleaned.chars().take(MAX_ERROR_EXCERPT_CHARS).collect();
    let reason_part = if status_reason.is_empty() {
        String::new()
    } else {
        format!(" {status_reason}")
    };

    if status_code == 401 || status_code == 403 {
        let message =
            format!("AI 服务鉴权失败（HTTP {status_code}{reason_part}），请检查 API 密钥");
        let stderr = (!excerpt.is_empty()).then_some(excerpt);
        return AppError::auth_failed(message, stderr);
    }

    let message = if excerpt.is_empty() {
        format!("AI 服务请求失败（HTTP {status_code}{reason_part}）")
    } else {
        format!("AI 服务请求失败（HTTP {status_code}{reason_part}）：{excerpt}")
    };
    let mut err = AppError::io_error(message);
    err.retryable = status_code == 429 || status_code >= 500;
    err.details = Some(serde_json::json!({
        "httpStatus": status_code,
        "body": excerpt,
    }));
    err
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkedState {
    ReadingSizeLine,
    ReadingData { remaining: usize },
    ReadingDataCrlf,
    ReadingTrailers,
    Finished,
}

/// HTTP/1.1 `Transfer-Encoding: chunked` 增量流式解码器（严格要求收到 0 长度终结块及空 trailer 才算完成）
#[derive(Debug)]
struct ChunkedBodyDecoder {
    state: ChunkedState,
    pending: Vec<u8>,
}

impl ChunkedBodyDecoder {
    fn new() -> Self {
        Self {
            state: ChunkedState::ReadingSizeLine,
            pending: Vec::new(),
        }
    }

    fn is_finished(&self) -> bool {
        self.state == ChunkedState::Finished
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<u8>, AppError> {
        if self.state == ChunkedState::Finished || bytes.is_empty() {
            return Ok(Vec::new());
        }
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();

        loop {
            match self.state {
                ChunkedState::ReadingSizeLine => {
                    let Some(nl_pos) = self.pending.iter().position(|&b| b == b'\n') else {
                        if self.pending.len() > 1024 {
                            return Err(AppError::io_error("HTTP chunked 块大小行过长"));
                        }
                        break;
                    };
                    let line_bytes: Vec<u8> = self.pending.drain(..=nl_pos).collect();
                    let line = String::from_utf8_lossy(&line_bytes);
                    let trimmed = line.trim_end_matches(['\r', '\n']).trim();
                    let size_hex = trimmed.split(';').next().unwrap_or("").trim();
                    let chunk_size = usize::from_str_radix(size_hex, 16).map_err(|_| {
                        AppError::io_error(format!("HTTP chunked 块长度字段格式非法: '{size_hex}'"))
                    })?;
                    if chunk_size == 0 {
                        self.state = ChunkedState::ReadingTrailers;
                    } else {
                        self.state = ChunkedState::ReadingData {
                            remaining: chunk_size,
                        };
                    }
                }
                ChunkedState::ReadingData { remaining } => {
                    if self.pending.is_empty() {
                        break;
                    }
                    let take = remaining.min(self.pending.len());
                    out.extend_from_slice(&self.pending[..take]);
                    self.pending.drain(..take);
                    let next_remaining = remaining - take;
                    if next_remaining == 0 {
                        self.state = ChunkedState::ReadingDataCrlf;
                    } else {
                        self.state = ChunkedState::ReadingData {
                            remaining: next_remaining,
                        };
                        break;
                    }
                }
                ChunkedState::ReadingDataCrlf => {
                    if self.pending.is_empty() {
                        break;
                    }
                    if self.pending[0] == b'\r' {
                        if self.pending.len() < 2 {
                            break;
                        }
                        if self.pending[1] != b'\n' {
                            return Err(AppError::io_error("HTTP chunked 块末尾缺少 CRLF"));
                        }
                        self.pending.drain(..2);
                        self.state = ChunkedState::ReadingSizeLine;
                    } else if self.pending[0] == b'\n' {
                        self.pending.drain(..1);
                        self.state = ChunkedState::ReadingSizeLine;
                    } else {
                        return Err(AppError::io_error("HTTP chunked 块数据末尾格式非法"));
                    }
                }
                ChunkedState::ReadingTrailers => {
                    let Some(nl_pos) = self.pending.iter().position(|&b| b == b'\n') else {
                        if self.pending.len() > MAX_HTTP_HEADER_BYTES {
                            return Err(AppError::io_error("HTTP chunked trailer 超过大小上限"));
                        }
                        break;
                    };
                    let line_bytes: Vec<u8> = self.pending.drain(..=nl_pos).collect();
                    if line_bytes == b"\n" || line_bytes == b"\r\n" {
                        self.state = ChunkedState::Finished;
                        self.pending.clear();
                        break;
                    }
                }
                ChunkedState::Finished => break,
            }
        }

        Ok(out)
    }
}

/// 向有界同步传输通道发送事件：实施背压并在取消或接收端关闭时立刻退出，杜绝阻塞死锁
fn send_transport_event(
    tx: &mpsc::SyncSender<TransportEvent>,
    params: &TransportParams,
    event: TransportEvent,
) -> bool {
    let mut pending = event;
    loop {
        match tx.try_send(pending) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(returned)) => {
                if params.should_stop() {
                    return false;
                }
                pending = returned;
                thread::sleep(BACKPRESSURE_RETRY_SLICE);
            }
        }
    }
}

/// 在后台阻塞线程中执行实际传输（HTTP 走 `std::net::TcpStream`，HTTPS 走零落盘加固 `curl` 子进程）
fn run_transport_blocking(params: &TransportParams, tx: &mpsc::SyncSender<TransportEvent>) {
    match params.endpoint.scheme {
        EndpointScheme::Http => run_http_tcp_transport(params, tx),
        EndpointScheme::Https => run_https_curl_transport(params, tx),
    }
}

/// 解析目标网络地址：IP 字面量与 `localhost` 零阻塞直达，普通域名直接在当前受控传输线程解析（绝不派生孤儿线程）
fn resolve_target_addrs(
    host: &str,
    port: u16,
    params: &TransportParams,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, TransportEvent> {
    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            format!(
                "连接 AI 服务超时（{}ms）",
                params.connect_timeout.as_millis()
            ),
        ))));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ]);
    }

    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map(|iter| iter.collect())
        .map_err(|err| {
            TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                "解析 AI 服务地址失败: {err}"
            ))))
        })?;

    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            format!(
                "解析 AI 服务地址超时（{}ms）",
                params.connect_timeout.as_millis()
            ),
        ))));
    }
    if addrs.is_empty() {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            "未能解析到可用的 AI 服务网络地址",
        ))));
    }

    Ok(addrs)
}

/// 可取消、短步长、零孤儿线程的 TCP 建连辅助（全部执行于受控阻塞任务内，返回前连接尝试必然彻底退出）
fn connect_tcp_with_timeout_and_cancel(
    params: &TransportParams,
) -> Result<TcpStream, TransportEvent> {
    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }

    let deadline = Instant::now() + params.connect_timeout;
    let mut active_addrs = resolve_target_addrs(
        &params.endpoint.host,
        params.endpoint.port,
        params,
        deadline,
    )?;
    let mut last_err: Option<std::io::Error> = None;
    let mut step_idx = 0usize;

    while !active_addrs.is_empty() {
        if params.should_stop() {
            return Err(TransportEvent::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                format!(
                    "连接 AI 服务超时（{}ms）",
                    params.connect_timeout.as_millis()
                ),
            ))));
        }

        let step_ms = CONNECT_STEP_MS[step_idx.min(CONNECT_STEP_MS.len() - 1)];
        let step_budget = Duration::from_millis(step_ms);
        let mut retryable_addrs = Vec::new();

        for addr in active_addrs {
            if params.should_stop() {
                return Err(TransportEvent::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    format!(
                        "连接 AI 服务超时（{}ms）",
                        params.connect_timeout.as_millis()
                    ),
                ))));
            }
            let slice = remaining.min(step_budget);
            match TcpStream::connect_timeout(&addr, slice) {
                Ok(stream) => {
                    if params.should_stop() {
                        close_tcp_stream(stream);
                        return Err(TransportEvent::Cancelled);
                    }
                    return Ok(stream);
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
                {
                    last_err = Some(err);
                    retryable_addrs.push(addr);
                }
                Err(err) => {
                    // 硬错误（如 ConnectionRefused）不重试当前地址，立即转向下一候选地址
                    last_err = Some(err);
                }
            }
        }

        active_addrs = retryable_addrs;
        step_idx += 1;
    }

    if params.should_stop() {
        return Err(TransportEvent::Cancelled);
    }

    if last_err
        .as_ref()
        .is_some_and(|err| err.kind() == ErrorKind::TimedOut)
        || Instant::now() >= deadline
    {
        return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
            format!(
                "连接 AI 服务超时（{}ms）",
                params.connect_timeout.as_millis()
            ),
        ))));
    }

    let detail = last_err
        .map(|err| err.to_string())
        .unwrap_or_else(|| "unknown connect failure".to_string());
    Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
        format!("连接 AI 服务失败: {detail}"),
    ))))
}

fn write_all_with_cancel_and_timeout(
    stream: &mut TcpStream,
    data: &[u8],
    params: &TransportParams,
) -> Result<(), TransportEvent> {
    let mut written = 0usize;
    let mut last_activity = Instant::now();
    let write_step = POLL_SLICE.min(params.idle_timeout.max(Duration::from_millis(1)));
    let _ = stream.set_write_timeout(Some(write_step));

    while written < data.len() {
        if params.should_stop() {
            return Err(TransportEvent::Cancelled);
        }
        if last_activity.elapsed() >= params.idle_timeout {
            return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                format!(
                    "发送 AI 请求超时（空闲超过 {}ms）",
                    params.idle_timeout.as_millis()
                ),
            ))));
        }

        let end = (written + 8192).min(data.len());
        match stream.write(&data[written..end]) {
            Ok(0) => {
                return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    "发送 AI 请求时远端关闭连接",
                ))));
            }
            Ok(n) => {
                written += n;
                last_activity = Instant::now();
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => {
                return Err(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    format!("发送 AI 请求失败: {err}"),
                ))));
            }
        }
    }

    let _ = stream.flush();
    Ok(())
}

fn close_tcp_stream(stream: TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
    drop(stream);
}

fn run_http_tcp_transport(params: &TransportParams, tx: &mpsc::SyncSender<TransportEvent>) {
    let mut stream = match connect_tcp_with_timeout_and_cancel(params) {
        Ok(s) => s,
        Err(event) => {
            let _ = send_transport_event(tx, params, event);
            return;
        }
    };

    let _ = stream.set_nodelay(true);

    // 构造 HTTP/1.1 POST 请求头并发送，发送完毕后立即清零含密钥的临时字节缓冲
    let mut request_head = String::with_capacity(256);
    let _ = write!(
        request_head,
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Turret/{}\r\nAccept: text/event-stream\r\nContent-Type: application/json\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        params.endpoint.request_target,
        params.endpoint.host_header,
        env!("CARGO_PKG_VERSION"),
        params.secret.expose_secret(),
        params.body.len()
    );
    let request_head_bytes = ZeroizingBytes::new(request_head.into_bytes());
    let head_write_res =
        write_all_with_cancel_and_timeout(&mut stream, request_head_bytes.as_slice(), params);
    drop(request_head_bytes);

    if let Err(event) = head_write_res {
        close_tcp_stream(stream);
        let _ = send_transport_event(tx, params, event);
        return;
    }

    if let Err(event) = write_all_with_cancel_and_timeout(&mut stream, &params.body, params) {
        close_tcp_stream(stream);
        let _ = send_transport_event(tx, params, event);
        return;
    }

    // 读取阶段使用短 read_timeout 轮询取消与空闲超时，确保断开及时生效
    let read_step = POLL_SLICE.min(params.idle_timeout.max(Duration::from_millis(1)));
    let _ = stream.set_read_timeout(Some(read_step));

    let mut last_activity = Instant::now();
    let mut header_buf = Vec::with_capacity(1024);
    let mut read_buf = [0u8; 4096];

    let head = loop {
        if params.should_stop() {
            close_tcp_stream(stream);
            let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
            return;
        }
        if last_activity.elapsed() >= params.idle_timeout {
            close_tcp_stream(stream);
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                    "等待 AI 响应头空闲超时（{}ms）",
                    params.idle_timeout.as_millis()
                )))),
            );
            return;
        }

        match stream.read(&mut read_buf) {
            Ok(0) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(
                        "AI 服务在返回完整 HTTP 响应头前关闭了连接",
                    ))),
                );
                return;
            }
            Ok(n) => {
                last_activity = Instant::now();
                header_buf.extend_from_slice(&read_buf[..n]);
                match try_extract_http_head(&mut header_buf, false) {
                    Ok(Some(parsed_head)) => break parsed_head,
                    Ok(None) => continue,
                    Err(err) => {
                        close_tcp_stream(stream);
                        let _ =
                            send_transport_event(tx, params, TransportEvent::Failed(Box::new(err)));
                        return;
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                        "读取 AI HTTP 响应头失败: {err}"
                    )))),
                );
                return;
            }
        }
    };

    // 非 2xx 状态码：有界读取部分错误体用于脱敏诊断，随后立刻关闭连接
    if !(200..300).contains(&head.status_code) {
        let error_body = read_http_error_body(&mut stream, &head, &header_buf, params);
        close_tcp_stream(stream);
        let app_err = map_http_error_status(
            head.status_code,
            &head.status_reason,
            &error_body,
            params.secret.expose_secret(),
        );
        let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(app_err)));
        return;
    }

    let framing_delimited = head.is_chunked || head.content_length.is_some();
    if !send_transport_event(tx, params, TransportEvent::Head { framing_delimited }) {
        close_tcp_stream(stream);
        return;
    }

    // 2xx 流式正文：严格按 Transfer-Encoding: chunked / Content-Length / Connection: close 校验协议完整性
    let mut chunked = if head.is_chunked {
        Some(ChunkedBodyDecoder::new())
    } else {
        None
    };
    let mut remaining_length = head.content_length;

    // 先处理紧跟在响应头后的初始正文分片
    if !header_buf.is_empty() {
        match dispatch_http_body_slice(&header_buf, &mut chunked, &mut remaining_length, params, tx)
        {
            Ok(true) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(tx, params, TransportEvent::Eof);
                return;
            }
            Ok(false) => {
                last_activity = Instant::now();
            }
            Err(event) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(tx, params, event);
                return;
            }
        }
    }

    if remaining_length == Some(0) {
        close_tcp_stream(stream);
        let _ = send_transport_event(tx, params, TransportEvent::Eof);
        return;
    }

    loop {
        if params.should_stop() {
            close_tcp_stream(stream);
            let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
            return;
        }
        if last_activity.elapsed() >= params.idle_timeout {
            close_tcp_stream(stream);
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                    "AI 流式响应空闲超时（{}ms 内无新数据）",
                    params.idle_timeout.as_millis()
                )))),
            );
            return;
        }

        match stream.read(&mut read_buf) {
            Ok(0) => {
                close_tcp_stream(stream);
                if chunked
                    .as_ref()
                    .is_some_and(|decoder| !decoder.is_finished())
                {
                    let _ = send_transport_event(
                        tx,
                        params,
                        TransportEvent::Failed(Box::new(make_retryable_io_error(
                            "AI chunked 响应流缺少 0 长度终结块，响应不完整",
                        ))),
                    );
                    return;
                }
                if let Some(rem) = remaining_length.filter(|&rem| rem > 0) {
                    let _ = send_transport_event(
                        tx,
                        params,
                        TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                            "AI HTTP 响应体在 EOF 前未收齐全部字节（仍缺少 {rem} 字节）"
                        )))),
                    );
                    return;
                }
                let _ = send_transport_event(tx, params, TransportEvent::Eof);
                return;
            }
            Ok(n) => {
                match dispatch_http_body_slice(
                    &read_buf[..n],
                    &mut chunked,
                    &mut remaining_length,
                    params,
                    tx,
                ) {
                    Ok(true) => {
                        close_tcp_stream(stream);
                        let _ = send_transport_event(tx, params, TransportEvent::Eof);
                        return;
                    }
                    Ok(false) => {
                        // 背压等待不计入上游空闲超时
                        last_activity = Instant::now();
                    }
                    Err(event) => {
                        close_tcp_stream(stream);
                        let _ = send_transport_event(tx, params, event);
                        return;
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => {
                close_tcp_stream(stream);
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                        "读取 AI 流式响应失败: {err}"
                    )))),
                );
                return;
            }
        }
    }
}

/// 分发一段原始 HTTP 正文字节，返回 `Ok(true)` 表示响应体已按协议边界完整结束
fn dispatch_http_body_slice(
    raw: &[u8],
    chunked: &mut Option<ChunkedBodyDecoder>,
    remaining_length: &mut Option<usize>,
    params: &TransportParams,
    tx: &mpsc::SyncSender<TransportEvent>,
) -> Result<bool, TransportEvent> {
    if let Some(decoder) = chunked.as_mut() {
        let decoded = decoder
            .feed(raw)
            .map_err(|err| TransportEvent::Failed(Box::new(err)))?;
        if !decoded.is_empty() && !send_transport_event(tx, params, TransportEvent::Bytes(decoded))
        {
            return Err(TransportEvent::Cancelled);
        }
        return Ok(decoder.is_finished());
    }

    let slice = if let Some(rem) = remaining_length.as_mut() {
        let take = (*rem).min(raw.len());
        *rem -= take;
        &raw[..take]
    } else {
        raw
    };

    if !slice.is_empty() && !send_transport_event(tx, params, TransportEvent::Bytes(slice.to_vec()))
    {
        return Err(TransportEvent::Cancelled);
    }

    Ok(*remaining_length == Some(0))
}

fn read_http_error_body(
    stream: &mut TcpStream,
    head: &ParsedHttpHead,
    initial: &[u8],
    params: &TransportParams,
) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut chunked = if head.is_chunked {
        Some(ChunkedBodyDecoder::new())
    } else {
        None
    };
    let mut remaining_length = head.content_length;

    let push_slice = |slice: &[u8],
                      out: &mut Vec<u8>,
                      chunked_dec: &mut Option<ChunkedBodyDecoder>,
                      rem_len: &mut Option<usize>|
     -> bool {
        if let Some(dec) = chunked_dec.as_mut() {
            if let Ok(decoded) = dec.feed(slice) {
                let space = MAX_ERROR_BODY_BYTES.saturating_sub(out.len());
                out.extend_from_slice(&decoded[..decoded.len().min(space)]);
                return dec.is_finished() || out.len() >= MAX_ERROR_BODY_BYTES;
            }
            return true;
        }
        let capped = if let Some(rem) = rem_len.as_mut() {
            let take = (*rem).min(slice.len());
            *rem -= take;
            &slice[..take]
        } else {
            slice
        };
        let space = MAX_ERROR_BODY_BYTES.saturating_sub(out.len());
        out.extend_from_slice(&capped[..capped.len().min(space)]);
        *rem_len == Some(0) || out.len() >= MAX_ERROR_BODY_BYTES
    };

    if !initial.is_empty()
        && push_slice(initial, &mut collected, &mut chunked, &mut remaining_length)
    {
        return collected;
    }

    let deadline = Instant::now() + params.idle_timeout.min(ERROR_BODY_READ_CAP);
    let mut buf = [0u8; 2048];
    while Instant::now() < deadline && !params.should_stop() {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if push_slice(
                    &buf[..n],
                    &mut collected,
                    &mut chunked,
                    &mut remaining_length,
                ) {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    collected
}

/// 严格转义 `curl -K -` 单行配置项（URL / Authorization 头）：拒绝全部控制字符，转义反斜杠与双引号
fn escape_curl_config_value(raw: &str) -> Result<String, AppError> {
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input("AI 请求配置参数包含非法控制字符"));
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    Ok(out)
}

/// 按 `curl -K -` 双引号语法转义 `data-raw` 内存载荷：转义 `\`、`"`、`\n`、`\r`、`\t` 并拒绝其他非法控制字符
fn escape_curl_config_data_raw(raw: &str) -> Result<String, AppError> {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                return Err(AppError::invalid_input("AI 请求 JSON 载荷包含非法控制字符"));
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn format_curl_connect_timeout(timeout: Duration) -> String {
    let millis = timeout.as_millis().max(1);
    let secs = millis / 1000;
    let rem_ms = millis % 1000;
    format!("{secs}.{rem_ms:03}")
}

/// 构造加固的 HTTPS `curl` 命令：
/// - 通过 `crate::platform::resolve_trusted_curl_binary()` 定位受信任系统绝对路径可执行文件，绝不盲信完整宿主 `PATH`；
/// - 首位固定 `-q`（禁用 `~/.curlrc`）并加 `-g`（禁用 `{}` / `[]` URL glob 展开）与 `--proto =https`；
/// - `env_clear()` 清除全部继承环境变量，仅注入 `crate::platform::trusted_curl_path_env()` 提供的受信任最小 `PATH`；
/// - 零磁盘临时文件，URL / 鉴权头 / JSON 请求体全部通过 stdin `-K -` 内存直传。
fn build_https_curl_command(connect_timeout: Duration) -> Result<Command, AppError> {
    let curl_binary = crate::platform::resolve_trusted_curl_binary().map_err(|err| {
        AppError::io_error(format!("无法定位受信任的系统 curl 可执行文件: {err}"))
    })?;
    let trusted_path = crate::platform::trusted_curl_path_env();
    let connect_timeout_arg = format_curl_connect_timeout(connect_timeout);
    let user_agent_header = format!("User-Agent: Turret/{}", env!("CARGO_PKG_VERSION"));

    let mut cmd = Command::new(&curl_binary);
    cmd.set_windows_creation_flags(CREATE_NO_WINDOW);
    cmd.env_clear();
    if !trusted_path.is_empty() {
        cmd.env("PATH", trusted_path);
    }
    cmd.args([
        "-q",
        "-g",
        "--proto",
        "=https",
        "--http1.1",
        "--no-buffer",
        "--silent",
        "--show-error",
        "--include",
        "--connect-timeout",
        &connect_timeout_arg,
        "-X",
        "POST",
        "-H",
        "Accept: text/event-stream",
        "-H",
        "Content-Type: application/json",
        "-H",
        &user_agent_header,
        "-K",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    Ok(cmd)
}

/// 构造通过 `curl -K -` stdin 传入的纯内存配置（含 URL、`Authorization: Bearer` 与 `data-raw` JSON 载荷，零磁盘落盘）
fn build_https_curl_stdin_config(
    full_url: &str,
    secret: &str,
    body_bytes: &[u8],
) -> Result<ZeroizingBytes, AppError> {
    let body_str = std::str::from_utf8(body_bytes)
        .map_err(|_| AppError::serialization_error("AI 请求体不是合法 UTF-8 JSON"))?;
    let escaped_url = escape_curl_config_value(full_url)?;
    let mut escaped_secret = escape_curl_config_value(secret)?;
    let escaped_body = escape_curl_config_data_raw(body_str)?;

    let mut config =
        String::with_capacity(escaped_url.len() + escaped_secret.len() + escaped_body.len() + 64);
    config.push_str("url = \"");
    config.push_str(&escaped_url);
    config.push_str("\"\nheader = \"Authorization: Bearer ");
    config.push_str(&escaped_secret);
    config.push_str("\"\ndata-raw = \"");
    config.push_str(&escaped_body);
    config.push_str("\"\n");

    zeroize_string(&mut escaped_secret);
    Ok(ZeroizingBytes::new(config.into_bytes()))
}

/// HTTPS 路径：调用零落盘加固 `curl`（`-q` 首位禁 `~/.curlrc`、`-g` 禁 glob、`env_clear()` 仅留安全 `PATH`，
/// 全部敏感头与请求 JSON 载荷经 stdin `-K -` 内存直传，退出前可靠强杀并 join 全部辅助线程）
fn run_https_curl_transport(params: &TransportParams, tx: &mpsc::SyncSender<TransportEvent>) {
    if params.should_stop() {
        let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
        return;
    }

    let stdin_config = match build_https_curl_stdin_config(
        &params.endpoint.full_url,
        params.secret.expose_secret(),
        &params.body,
    ) {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(err)));
            return;
        }
    };

    let mut cmd = match build_https_curl_command(params.connect_timeout) {
        Ok(cmd) => cmd,
        Err(err) => {
            let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(err)));
            return;
        }
    };
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(AppError::io_error(format!(
                    "启动 curl 发起 HTTPS 请求失败: {err}"
                )))),
            );
            return;
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = send_transport_event(
            tx,
            params,
            TransportEvent::Failed(Box::new(AppError::io_error(
                "无法获取 curl 子进程 stdin 管道",
            ))),
        );
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        let _ = send_transport_event(
            tx,
            params,
            TransportEvent::Failed(Box::new(AppError::io_error(
                "无法获取 curl 子进程 stdout 管道",
            ))),
        );
        return;
    };
    let Some(mut stderr) = child.stderr.take() else {
        drop(stdin);
        drop(stdout);
        let _ = child.kill();
        let _ = child.wait();
        let _ = send_transport_event(
            tx,
            params,
            TransportEvent::Failed(Box::new(AppError::io_error(
                "无法获取 curl 子进程 stderr 管道",
            ))),
        );
        return;
    };

    let curl_stop = Arc::new(AtomicBool::new(false));
    let stdin_stop = Arc::clone(&curl_stop);
    let stdin_handle = thread::spawn(move || {
        let raw = stdin_config.as_slice();
        let mut offset = 0usize;
        while offset < raw.len() && !stdin_stop.load(Ordering::SeqCst) {
            let end = (offset + 8192).min(raw.len());
            match stdin.write(&raw[offset..end]) {
                Ok(0) => break,
                Ok(n) => offset += n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = stdin.flush();
        drop(stdin);
        drop(stdin_config);
    });

    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        while let Ok(n) = stderr.read(&mut tmp) {
            if n == 0 {
                break;
            }
            let space = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
            if space > 0 {
                buf.extend_from_slice(&tmp[..n.min(space)]);
            }
        }
        buf
    });

    let (stdout_tx, stdout_rx) =
        mpsc::sync_channel::<std::io::Result<Vec<u8>>>(TRANSPORT_CHANNEL_CAPACITY);
    let stdout_stop = Arc::clone(&curl_stop);
    let stdout_handle = thread::spawn(move || {
        let mut tmp = [0u8; 4096];
        loop {
            if stdout_stop.load(Ordering::SeqCst) {
                break;
            }
            match stdout.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    let mut pending = Ok(tmp[..n].to_vec());
                    loop {
                        match stdout_tx.try_send(pending) {
                            Ok(()) => break,
                            Err(mpsc::TrySendError::Disconnected(_)) => return,
                            Err(mpsc::TrySendError::Full(returned)) => {
                                if stdout_stop.load(Ordering::SeqCst) {
                                    return;
                                }
                                pending = returned;
                                thread::sleep(BACKPRESSURE_RETRY_SLICE);
                            }
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    let _ = stdout_tx.try_send(Err(err));
                    break;
                }
            }
        }
    });

    let mut last_activity = Instant::now();
    let mut header_buf = Vec::with_capacity(1024);
    let mut parsed_head: Option<ParsedHttpHead> = None;
    let mut received_body_bytes: usize = 0;
    let mut error_body = Vec::new();
    let mut early_failure: Option<TransportEvent> = None;

    loop {
        if params.should_stop() {
            early_failure = Some(TransportEvent::Cancelled);
            break;
        }
        if last_activity.elapsed() >= params.idle_timeout {
            early_failure = Some(TransportEvent::Failed(Box::new(make_retryable_io_error(
                format!(
                    "AI HTTPS 流式响应空闲超时（{}ms 内无新数据）",
                    params.idle_timeout.as_millis()
                ),
            ))));
            break;
        }

        let wait_step = POLL_SLICE.min(params.idle_timeout.max(Duration::from_millis(1)));
        match stdout_rx.recv_timeout(wait_step) {
            Ok(Ok(bytes)) => {
                last_activity = Instant::now();
                if let Some(head) = parsed_head.as_ref() {
                    if (200..300).contains(&head.status_code) {
                        received_body_bytes = received_body_bytes.saturating_add(bytes.len());
                        if !send_transport_event(tx, params, TransportEvent::Bytes(bytes)) {
                            early_failure = Some(TransportEvent::Cancelled);
                            break;
                        }
                        last_activity = Instant::now();
                    } else {
                        let space = MAX_ERROR_BODY_BYTES.saturating_sub(error_body.len());
                        error_body.extend_from_slice(&bytes[..bytes.len().min(space)]);
                        if error_body.len() >= MAX_ERROR_BODY_BYTES {
                            break;
                        }
                    }
                } else {
                    header_buf.extend_from_slice(&bytes);
                    match try_extract_http_head(&mut header_buf, true) {
                        Ok(Some(head)) => {
                            let is_ok = (200..300).contains(&head.status_code);
                            let framing_delimited =
                                head.is_chunked || head.content_length.is_some();
                            parsed_head = Some(head);
                            if is_ok
                                && !send_transport_event(
                                    tx,
                                    params,
                                    TransportEvent::Head { framing_delimited },
                                )
                            {
                                early_failure = Some(TransportEvent::Cancelled);
                                break;
                            }
                            if !header_buf.is_empty() {
                                let leftover = std::mem::take(&mut header_buf);
                                if is_ok {
                                    received_body_bytes =
                                        received_body_bytes.saturating_add(leftover.len());
                                    if !send_transport_event(
                                        tx,
                                        params,
                                        TransportEvent::Bytes(leftover),
                                    ) {
                                        early_failure = Some(TransportEvent::Cancelled);
                                        break;
                                    }
                                    last_activity = Instant::now();
                                } else {
                                    let space =
                                        MAX_ERROR_BODY_BYTES.saturating_sub(error_body.len());
                                    error_body
                                        .extend_from_slice(&leftover[..leftover.len().min(space)]);
                                    if error_body.len() >= MAX_ERROR_BODY_BYTES {
                                        break;
                                    }
                                }
                            }
                        }
                        Ok(None) => continue,
                        Err(err) => {
                            early_failure = Some(TransportEvent::Failed(Box::new(err)));
                            break;
                        }
                    }
                }
            }
            Ok(Err(err)) => {
                early_failure = Some(TransportEvent::Failed(Box::new(make_retryable_io_error(
                    format!("读取 curl HTTPS 响应失败: {err}"),
                ))));
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if let Some(event) = early_failure {
        curl_stop.store(true, Ordering::SeqCst);
        drop(stdout_rx);
        let _ = child.kill();
        let _ = child.wait();
        let _ = stdin_handle.join();
        let _ = stdout_handle.join();
        let _ = stderr_handle.join();
        let _ = send_transport_event(tx, params, event);
        return;
    }

    if let Some(head) = parsed_head
        .as_ref()
        .filter(|h| !(200..300).contains(&h.status_code))
    {
        curl_stop.store(true, Ordering::SeqCst);
        drop(stdout_rx);
        let _ = child.kill();
        let _ = child.wait();
        let _ = stdin_handle.join();
        let _ = stdout_handle.join();
        let _ = stderr_handle.join();
        let app_err = map_http_error_status(
            head.status_code,
            &head.status_reason,
            &error_body,
            params.secret.expose_secret(),
        );
        let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(app_err)));
        return;
    }

    drop(stdout_rx);
    let exit_status = child.wait();
    curl_stop.store(true, Ordering::SeqCst);
    let _ = stdin_handle.join();
    let _ = stdout_handle.join();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    if params.should_stop() {
        let _ = send_transport_event(tx, params, TransportEvent::Cancelled);
        return;
    }

    match (parsed_head, exit_status) {
        (Some(head), Ok(status)) if (200..300).contains(&head.status_code) && status.success() => {
            if !head.has_content_encoding
                && head
                    .content_length
                    .is_some_and(|expected| received_body_bytes < expected)
            {
                let _ = send_transport_event(
                    tx,
                    params,
                    TransportEvent::Failed(Box::new(make_retryable_io_error(
                        "AI HTTPS 响应体在 EOF 前未收齐声明的 Content-Length 字节",
                    ))),
                );
            } else {
                let _ = send_transport_event(tx, params, TransportEvent::Eof);
            }
        }
        (Some(head), _) if !(200..300).contains(&head.status_code) => {
            let app_err = map_http_error_status(
                head.status_code,
                &head.status_reason,
                &error_body,
                params.secret.expose_secret(),
            );
            let _ = send_transport_event(tx, params, TransportEvent::Failed(Box::new(app_err)));
        }
        (_, Ok(status)) => {
            let stderr_text = String::from_utf8_lossy(&stderr_bytes);
            let cleaned = scrub_text(stderr_text.trim(), &[params.secret.expose_secret()]);
            let code = status.code().unwrap_or(-1);
            let message = if code == 28 {
                format!("AI HTTPS 请求连接或传输超时: {cleaned}")
            } else if cleaned.is_empty() {
                format!("AI HTTPS 请求失败（curl 退出码 {code}）")
            } else {
                format!("AI HTTPS 请求失败（curl 退出码 {code}）：{cleaned}")
            };
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(message))),
            );
        }
        (_, Err(err)) => {
            let _ = send_transport_event(
                tx,
                params,
                TransportEvent::Failed(Box::new(make_retryable_io_error(format!(
                    "等待 curl HTTPS 进程结束失败: {err}"
                )))),
            );
        }
    }
}

/// 在读取密钥与建立网络前严格校验请求身份与冻结上下文绑定一致性（P1-15）
fn validate_identity_and_context(
    identity: &AiStreamIdentity,
    context: &AiCommitContext,
    state_version: u64,
) -> Result<(), AppError> {
    if identity.repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 流式请求身份必须包含非空的 repo_id",
        ));
    }
    if context.snapshot_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 提交上下文必须包含非空的 snapshot_id",
        ));
    }
    if context.prompt_text.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 提交上下文 prompt_text 不能为空",
        ));
    }
    if identity.index_version != context.index_version {
        return Err(AppError::stale_state(
            format!(
                "AI 请求身份 index_version ({}) 与冻结上下文 index_version ({}) 不一致",
                identity.index_version, context.index_version
            ),
            Some(identity.operation_id.clone()),
            Some(state_version),
            Some(context.index_version),
        ));
    }
    Ok(())
}

fn finish_as_cancelled<F>(
    cancel: &AiCancelHandle,
    emitter: &mut StreamFrameEmitter<F>,
    operation_id: &str,
    message: &str,
) -> AppError
where
    F: FnMut(IpcStreamFrame),
{
    cancel.commit_cancelled_terminal();
    emitter.emit_cancelled();
    make_cancelled_error(operation_id, message)
}

fn finish_as_failed_or_cancelled<F>(
    cancel: &AiCancelHandle,
    emitter: &mut StreamFrameEmitter<F>,
    error: AppError,
    known_secrets: &[&str],
    operation_id: &str,
) -> AppError
where
    F: FnMut(IpcStreamFrame),
{
    if cancel.try_claim_terminal_for_runner().is_ok() {
        let cleaned = scrub_app_error(error, known_secrets, operation_id);
        emitter.emit_failed(cleaned.clone());
        cancel.mark_terminal();
        cleaned
    } else {
        finish_as_cancelled(
            cancel,
            emitter,
            operation_id,
            "AI Commit Message 生成已取消",
        )
    }
}

/// 发起 OpenAI 兼容 SSE 流式 Commit Message 生成请求
///
/// 安全与协议保障：
/// - 身份（`request_id`、`operation_id`）为空时直接返回 `Err(AppError::invalid_input(...))` 且零帧发射；
/// - 调用钥匙串前强绑定校验 `repo_id`、`snapshot_id`、`prompt_text` 与 `identity.index_version == context.index_version`，错配立即发唯一 `Failed` 且零密钥读取、零网络请求；
/// - 读取凭据处强制要求「存在有效且与目标端点一致的密钥绑定」（R2-NEW-P0-01），未绑定（`ai_endpoint_binding_missing`）或端点不匹配（`ai_endpoint_binding_mismatch`）立即发唯一 `Failed` 且零密钥读取、零网络请求；
/// - 全程经 `StreamSecretGuard` 跨分片拦截当前 API 密钥及其常见编码形态，零明文密钥回传前端；
/// - 通过单一 `AtomicU8` 状态机（`Running=0 / Finalizing=1 / Terminal=2`）对 `Cancel / Complete / Fail` 执行 `compare_exchange` 原子裁决；
/// - 严格校验 HTTP `Content-Length` / `chunked` 0 长度终结块、WHATWG SSE 空行边界及非空 `subject`，并在有界缓冲与有界通道（64）超限时立即断连。
pub async fn stream_commit_message<F>(
    config: &AiClientConfig,
    identity: &AiStreamIdentity,
    context: &AiCommitContext,
    keychain: &KeychainManager,
    cancel: AiCancelHandle,
    state_version: u64,
    on_frame: F,
) -> Result<AiGenerationResult, AppError>
where
    F: FnMut(IpcStreamFrame) + Send,
{
    if identity.request_id.trim().is_empty() || identity.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "AI 流式请求身份必须包含非空的 request_id 与 operation_id",
        ));
    }

    let mut emitter = StreamFrameEmitter::new(
        identity.request_id.clone(),
        identity.operation_id.clone(),
        on_frame,
    );

    if cancel.has_cancel_won() {
        return Err(finish_as_cancelled(
            &cancel,
            &mut emitter,
            &identity.operation_id,
            "AI Commit Message 生成在发起前已取消",
        ));
    }

    if let Err(err) = validate_identity_and_context(identity, context, state_version) {
        return Err(finish_as_failed_or_cancelled(
            &cancel,
            &mut emitter,
            err,
            &[],
            &identity.operation_id,
        ));
    }

    if let Err(err) = config.validate() {
        return Err(finish_as_failed_or_cancelled(
            &cancel,
            &mut emitter,
            err,
            &[],
            &identity.operation_id,
        ));
    }

    let endpoint =
        match parse_and_normalize_endpoint(&config.base_url, config.allow_insecure_remote_http) {
            Ok(ep) => ep,
            Err(err) => {
                return Err(finish_as_failed_or_cancelled(
                    &cancel,
                    &mut emitter,
                    err,
                    &[],
                    &identity.operation_id,
                ));
            }
        };

    if cancel.has_cancel_won() {
        return Err(finish_as_cancelled(
            &cancel,
            &mut emitter,
            &identity.operation_id,
            "AI Commit Message 生成在读取密钥前已取消",
        ));
    }

    let secret = match keychain.resolve_api_key_for_endpoint_with_options(
        &config.keychain_account,
        &config.base_url,
        config.allow_insecure_remote_http,
    ) {
        Ok(sec) => Arc::new(sec),
        Err(err) => {
            return Err(finish_as_failed_or_cancelled(
                &cancel,
                &mut emitter,
                err,
                &[],
                &identity.operation_id,
            ));
        }
    };

    if cancel.has_cancel_won() {
        return Err(finish_as_cancelled(
            &cancel,
            &mut emitter,
            &identity.operation_id,
            "AI Commit Message 生成在建立连接前已取消",
        ));
    }

    let body = match build_chat_completions_body(config, context) {
        Ok(bytes) => bytes,
        Err(err) => {
            return Err(finish_as_failed_or_cancelled(
                &cancel,
                &mut emitter,
                err,
                &[secret.expose_secret()],
                &identity.operation_id,
            ));
        }
    };

    let internal_stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<TransportEvent>(TRANSPORT_CHANNEL_CAPACITY);

    let transport_params = TransportParams {
        endpoint,
        body,
        secret: Arc::clone(&secret),
        connect_timeout: Duration::from_millis(config.connect_timeout_ms),
        idle_timeout: Duration::from_millis(config.idle_timeout_ms),
        cancel: cancel.clone(),
        internal_stop: Arc::clone(&internal_stop),
    };

    let blocking_handle = tokio::task::spawn_blocking(move || {
        run_transport_blocking(&transport_params, &tx);
    });

    enum LoopOutcome {
        Completed,
        Cancelled,
        Failed(Box<AppError>),
    }

    let mut decoder = SseIncrementalDecoder::new();
    let mut secret_guard = StreamSecretGuard::new(secret.expose_secret());
    let mut raw_text = String::new();
    let mut total_decoded_bytes: usize = 0;
    let mut framing_delimited = false;
    let mut outcome: Option<LoopOutcome> = None;

    'receive: loop {
        if cancel.has_cancel_won() {
            internal_stop.store(true, Ordering::SeqCst);
            outcome = Some(LoopOutcome::Cancelled);
            break 'receive;
        }

        match rx.try_recv() {
            Ok(TransportEvent::Head {
                framing_delimited: delimited,
            }) => {
                framing_delimited = delimited;
            }
            Ok(TransportEvent::Bytes(bytes)) => {
                if cancel.has_cancel_won() {
                    internal_stop.store(true, Ordering::SeqCst);
                    outcome = Some(LoopOutcome::Cancelled);
                    break 'receive;
                }
                match decoder.feed_bytes(&bytes) {
                    Ok(chunks) => {
                        for chunk in chunks {
                            if cancel.has_cancel_won() {
                                internal_stop.store(true, Ordering::SeqCst);
                                outcome = Some(LoopOutcome::Cancelled);
                                break 'receive;
                            }
                            total_decoded_bytes = total_decoded_bytes.saturating_add(chunk.len());
                            if total_decoded_bytes > MAX_ACCUMULATED_RESPONSE_BYTES {
                                secret_guard.clear();
                                zeroize_string(&mut raw_text);
                                internal_stop.store(true, Ordering::SeqCst);
                                outcome = Some(LoopOutcome::Failed(Box::new(AppError::io_error(
                                    format!(
                                        "AI 流式响应累计正文超过上限（{MAX_ACCUMULATED_RESPONSE_BYTES} 字节）"
                                    ),
                                ))));
                                break 'receive;
                            }
                            match secret_guard.push(&chunk) {
                                Ok(Some(safe_chunk)) => {
                                    raw_text.push_str(&safe_chunk);
                                    emitter.emit_delta(safe_chunk);
                                    if cancel.has_cancel_won() {
                                        internal_stop.store(true, Ordering::SeqCst);
                                        outcome = Some(LoopOutcome::Cancelled);
                                        break 'receive;
                                    }
                                }
                                Ok(None) => {}
                                Err(()) => {
                                    secret_guard.clear();
                                    zeroize_string(&mut raw_text);
                                    internal_stop.store(true, Ordering::SeqCst);
                                    outcome = Some(LoopOutcome::Failed(Box::new(
                                        make_secret_leak_blocked_error(&identity.operation_id),
                                    )));
                                    break 'receive;
                                }
                            }
                        }
                        if decoder.is_done() && !framing_delimited {
                            internal_stop.store(true, Ordering::SeqCst);
                            outcome = Some(LoopOutcome::Completed);
                            break 'receive;
                        }
                    }
                    Err(err) => {
                        secret_guard.clear();
                        zeroize_string(&mut raw_text);
                        internal_stop.store(true, Ordering::SeqCst);
                        outcome = Some(LoopOutcome::Failed(Box::new(err)));
                        break 'receive;
                    }
                }
            }
            Ok(TransportEvent::Eof) => {
                if cancel.has_cancel_won() {
                    outcome = Some(LoopOutcome::Cancelled);
                } else {
                    match decoder.finish() {
                        Ok(chunks) => {
                            for chunk in chunks {
                                if cancel.has_cancel_won() {
                                    outcome = Some(LoopOutcome::Cancelled);
                                    break 'receive;
                                }
                                total_decoded_bytes =
                                    total_decoded_bytes.saturating_add(chunk.len());
                                if total_decoded_bytes > MAX_ACCUMULATED_RESPONSE_BYTES {
                                    secret_guard.clear();
                                    zeroize_string(&mut raw_text);
                                    outcome = Some(LoopOutcome::Failed(Box::new(
                                        AppError::io_error(format!(
                                            "AI 流式响应累计正文超过上限（{MAX_ACCUMULATED_RESPONSE_BYTES} 字节）"
                                        )),
                                    )));
                                    break 'receive;
                                }
                                match secret_guard.push(&chunk) {
                                    Ok(Some(safe_chunk)) => {
                                        raw_text.push_str(&safe_chunk);
                                        emitter.emit_delta(safe_chunk);
                                        if cancel.has_cancel_won() {
                                            outcome = Some(LoopOutcome::Cancelled);
                                            break 'receive;
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(()) => {
                                        secret_guard.clear();
                                        zeroize_string(&mut raw_text);
                                        outcome = Some(LoopOutcome::Failed(Box::new(
                                            make_secret_leak_blocked_error(&identity.operation_id),
                                        )));
                                        break 'receive;
                                    }
                                }
                            }
                            outcome = Some(LoopOutcome::Completed);
                        }
                        Err(err) => {
                            secret_guard.clear();
                            zeroize_string(&mut raw_text);
                            outcome = Some(LoopOutcome::Failed(Box::new(err)));
                        }
                    }
                }
                break 'receive;
            }
            Ok(TransportEvent::Cancelled) => {
                outcome = Some(LoopOutcome::Cancelled);
                break 'receive;
            }
            Ok(TransportEvent::Failed(err)) => {
                outcome = Some(LoopOutcome::Failed(err));
                break 'receive;
            }
            Err(mpsc::TryRecvError::Empty) => {
                tokio::time::sleep(ASYNC_RECV_POLL_SLICE).await;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                break 'receive;
            }
        }
    }

    // 显式关闭接收端并等待阻塞传输线程彻底释放连接或回收子进程（确保发射终态前零残留资源）
    internal_stop.store(true, Ordering::SeqCst);
    drop(rx);
    let _ = blocking_handle.await;

    let final_outcome = match outcome {
        Some(res) => res,
        None if cancel.has_cancel_won() => LoopOutcome::Cancelled,
        None => LoopOutcome::Failed(Box::new(AppError::internal_error(
            "AI 流式传输任务意外终止且未返回终态",
        ))),
    };

    match final_outcome {
        LoopOutcome::Completed => {
            if cancel.has_cancel_won() {
                secret_guard.clear();
                zeroize_string(&mut raw_text);
                return Err(finish_as_cancelled(
                    &cancel,
                    &mut emitter,
                    &identity.operation_id,
                    "AI Commit Message 生成已取消",
                ));
            }
            match secret_guard.finish() {
                Ok(Some(safe_tail)) => {
                    raw_text.push_str(&safe_tail);
                    emitter.emit_delta(safe_tail);
                    if cancel.has_cancel_won() {
                        zeroize_string(&mut raw_text);
                        return Err(finish_as_cancelled(
                            &cancel,
                            &mut emitter,
                            &identity.operation_id,
                            "AI Commit Message 生成已取消",
                        ));
                    }
                }
                Ok(None) => {}
                Err(()) => {
                    secret_guard.clear();
                    zeroize_string(&mut raw_text);
                    return Err(finish_as_failed_or_cancelled(
                        &cancel,
                        &mut emitter,
                        make_secret_leak_blocked_error(&identity.operation_id),
                        &[secret.expose_secret()],
                        &identity.operation_id,
                    ));
                }
            }

            let parsed = parse_commit_message(&raw_text);
            if raw_text.trim().is_empty() || parsed.subject.trim().is_empty() {
                zeroize_string(&mut raw_text);
                return Err(finish_as_failed_or_cancelled(
                    &cancel,
                    &mut emitter,
                    AppError::io_error("AI 服务返回空正文或缺少有效提交标题 (subject)"),
                    &[secret.expose_secret()],
                    &identity.operation_id,
                ));
            }

            if cancel.try_claim_terminal_for_runner().is_ok() {
                let terminal_frame = emitter.emit_completed(state_version).unwrap_or_else(|| {
                    IpcStreamFrame::Completed {
                        request_id: identity.request_id.clone(),
                        operation_id: identity.operation_id.clone(),
                        seq: emitter.next_seq,
                        state_version,
                    }
                });
                cancel.mark_terminal();
                Ok(AiGenerationResult {
                    raw_text,
                    parsed,
                    terminal_frame,
                })
            } else {
                zeroize_string(&mut raw_text);
                Err(finish_as_cancelled(
                    &cancel,
                    &mut emitter,
                    &identity.operation_id,
                    "AI Commit Message 生成已取消",
                ))
            }
        }
        LoopOutcome::Cancelled => {
            secret_guard.clear();
            zeroize_string(&mut raw_text);
            Err(finish_as_cancelled(
                &cancel,
                &mut emitter,
                &identity.operation_id,
                "AI Commit Message 生成已取消",
            ))
        }
        LoopOutcome::Failed(err) => {
            secret_guard.clear();
            zeroize_string(&mut raw_text);
            Err(finish_as_failed_or_cancelled(
                &cancel,
                &mut emitter,
                *err,
                &[secret.expose_secret()],
                &identity.operation_id,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Barrier;

    use crate::ai::keychain::{KeychainBackend, KeychainBackendError, DEFAULT_SECRET_CACHE_TTL};
    use crate::ipc::{AiCommitMode, AppErrorCode};

    /// 离线内存密钥后端（供单测验证按需读取与脱敏，绝不触碰真实系统钥匙串）
    struct MemoryKeychainBackend {
        entries: Mutex<HashMap<(String, String), SecretString>>,
        get_calls: AtomicUsize,
    }

    impl MemoryKeychainBackend {
        fn new() -> Self {
            Self {
                entries: Mutex::new(HashMap::new()),
                get_calls: AtomicUsize::new(0),
            }
        }

        fn get_calls(&self) -> usize {
            self.get_calls.load(Ordering::SeqCst)
        }
    }

    impl KeychainBackend for MemoryKeychainBackend {
        fn set_secret(
            &self,
            service: &str,
            account: &str,
            secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            let mut guard = self.entries.lock().unwrap();
            guard.insert((service.to_string(), account.to_string()), secret.clone());
            Ok(())
        }

        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self.entries.lock().unwrap();
            guard
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .ok_or(KeychainBackendError::NotFound)
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
            let mut guard = self.entries.lock().unwrap();
            guard
                .remove(&(service.to_string(), account.to_string()))
                .map(|_| ())
                .ok_or(KeychainBackendError::NotFound)
        }
    }

    fn sample_context() -> AiCommitContext {
        AiCommitContext {
            commit_mode: AiCommitMode::Normal,
            base_ref_label: "HEAD".to_string(),
            base_oid: Some("1111111111111111111111111111111111111111".to_string()),
            snapshot_id: "snap-1".to_string(),
            index_version: 3,
            files: Vec::new(),
            recent_commit_titles: Vec::new(),
            stat_summary: " src/main.rs | 2 ++".to_string(),
            diff_body: "+println!(\"hi\");".to_string(),
            total_chars: 32,
            truncated: false,
            prompt_text: "Staged changes:\nsrc/main.rs (+2/-0)".to_string(),
        }
    }

    fn sample_identity() -> AiStreamIdentity {
        AiStreamIdentity {
            request_id: "req-10d3-1".to_string(),
            operation_id: "op-10d3-1".to_string(),
            repo_id: "repo-1".to_string(),
            index_version: 3,
            draft_revision: 1,
        }
    }

    fn read_request_until_end(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut tmp).expect("read mock request headers");
            if n == 0 {
                break buf.len();
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let content_len = header_text
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let body_start = (header_end + 4).min(buf.len());
        while buf.len() < body_start + content_len {
            let n = stream.read(&mut tmp).expect("read mock request body");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// 严格校验对端已在时限内明确断连（P2-09：绝不将 `TimedOut` / `WouldBlock` 伪判为正常断连）
    fn assert_peer_disconnected(stream: &mut TcpStream, timeout: Duration, context: &str) {
        let _ = stream.set_read_timeout(Some(timeout));
        let mut probe = [0u8; 16];
        let started = Instant::now();
        let res = stream.read(&mut probe);
        let elapsed = started.elapsed();
        match res {
            Ok(0) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionReset
                        | ErrorKind::BrokenPipe
                        | ErrorKind::ConnectionAborted
                ) => {}
            Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                panic!("{context}: 客户端未在 {timeout:?} 内释放连接（收到超时错误: {err}）");
            }
            other => {
                panic!(
                    "{context}: 预期明确断连 (EOF/ConnectionReset/BrokenPipe/ConnectionAborted)，实际收到: {other:?}"
                );
            }
        }
        assert!(
            elapsed < timeout,
            "{context}: 客户端断连耗时超出上限 ({elapsed:?} >= {timeout:?})"
        );
    }

    /// 模拟 `curl -K -` 双引号配置值解转义（用于验证 `build_https_curl_stdin_config` 无损往返）
    fn unescape_curl_config_quoted(quoted: &str) -> String {
        let inner = quoted
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .expect("curl config value must be double-quoted");
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next().expect("dangling escape in curl config") {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn normalize_chat_completions_url_handles_all_valid_and_invalid_combinations() {
        let cases = [
            (
                "http://127.0.0.1:8080",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "  http://127.0.0.1:8080///  ",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/chat/completions",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/chat/completions/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "http://127.0.1.9:11434/v1",
                "http://127.0.1.9:11434/v1/chat/completions",
            ),
            (
                "http://localhost:11434/v1/",
                "http://localhost:11434/v1/chat/completions",
            ),
            (
                "http://LOCALHOST:11434",
                "http://LOCALHOST:11434/v1/chat/completions",
            ),
            (
                "http://[::1]:8080/v1/",
                "http://[::1]:8080/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/v1/",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/v1/chat/completions",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "HTTPS://proxy.example.com/openai//v1///",
                "https://proxy.example.com/openai/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/openai/v10/",
                "https://proxy.example.com/openai/v10/v1/chat/completions",
            ),
            (
                "https://proxy.example.com/custom/chat/completions/",
                "https://proxy.example.com/custom/chat/completions",
            ),
        ];

        for (input, expected) in cases {
            let actual = normalize_chat_completions_url(input)
                .unwrap_or_else(|err| panic!("expected valid url for {input:?}, got {err}"));
            assert_eq!(actual, expected, "mismatch for input {input:?}");
            assert!(!actual.contains("/v1/v1"), "duplicate /v1 in {actual}");
            let after_scheme = actual.split_once("://").map(|(_, rest)| rest).unwrap_or("");
            assert!(!after_scheme.contains("//"), "duplicate // in {actual}");
        }

        // 严格拒绝空串、query、fragment、userinfo、花括号、非 IPv6 方括号、端口 0、控制字符及默认远程明文 HTTP
        let invalid_cases = [
            "",
            "   ",
            "127.0.0.1:8080",
            "ftp://example.com/v1",
            "ws://example.com/v1",
            "http://",
            "https:///v1",
            "http://:8080/v1",
            "http://127.0.0.1:0/v1",
            "https://api.openai.com:0/v1",
            "http://127.0.0.1:abc/v1",
            "http://[::1/v1",
            "https://[not-ipv6]/v1",
            "https://api.openai.com/v1/[1-3]",
            "https://api.{a,b}.example.com/v1",
            "https://api.openai.com/{v1,v2}",
            "http://127.0.0.1:8080/v1 bad",
            "https://api.openai.com/v1\r\nX-Test: 1",
            "\thttps://api.openai.com/v1",
            "https://api.openai.com/v1#frag",
            "https://api.openai.com/v1?api_key=sk-test",
            "https://proxy.example.com/v1/?api-version=2024-06-01",
            "https://user:secret@api.openai.com/v1",
            "https://@api.openai.com/v1",
            "http://api.openai.com/v1",
            "http://192.168.1.10:8080/v1",
            "http://0.0.0.0:8080/v1",
            "http://[fe80::1]:8080/v1",
            "http://127.1/v1",
            "https://api.openai.com/v1\\evil",
        ];

        for bad in invalid_cases {
            let err = match normalize_chat_completions_url(bad) {
                Ok(url) => panic!("expected InvalidInput for {bad:?}, got Ok({url:?})"),
                Err(err) => err,
            };
            assert_eq!(err.code, AppErrorCode::InvalidInput, "input: {bad:?}");
        }

        // 显式允许远程明文 HTTP 时仅放行合法远程 http://，仍拒绝 query / fragment / userinfo / 花括号
        let remote_allowed =
            parse_and_normalize_endpoint("http://remote.example.com:8080/v1/", true)
                .expect("explicit allow_insecure_remote_http must permit remote http");
        assert_eq!(
            remote_allowed.full_url,
            "http://remote.example.com:8080/v1/chat/completions"
        );
        assert!(parse_and_normalize_endpoint("http://remote.example.com/v1?key=1", true).is_err());
        assert!(parse_and_normalize_endpoint("http://remote.example.com/{a,b}", true).is_err());
    }

    #[test]
    fn normalize_chat_completions_url_rejects_multilayer_encoded_and_matrix_credentials() {
        assert_eq!(MAX_BASE_URL_PERCENT_DECODE_ROUNDS, 16);
        assert!(BASE_URL_CREDENTIAL_KEYS.contains(&"credentials"));
        assert!(BASE_URL_CREDENTIAL_KEYS.contains(&"credential"));

        // 构造超 16 轮仍未收敛到不动点的深层百分号编码向量（17 轮编码）
        let nested_17_plain_a = format!("https://example.test/v1/{}61", "%25".repeat(16));
        let nested_17_api_key =
            format!("https://example.test/v1/api_{}6Bey=demo", "%25".repeat(16));
        let nested_17_non_ascii = format!("https://example.test/v1/{}E4", "%25".repeat(16));
        let nested_16_api_key =
            format!("https://example.test/v1/api_{}6Bey=demo", "%25".repeat(15));

        // 覆盖原始路径参数、凭据键编码（含 5 层 /api_%252525256Bey=demo 与 /credentials=demo）、
        // 16 轮内暴露凭据、超 16 轮未收敛编码与非法/不完整百分号序列
        let malicious_urls = [
            "https://example.test/v1;api_key=demo",
            "https://example.test/v1;API_KEY=demo",
            "https://example.test/v1;token=demo",
            "https://example.test/v1;Token=demo",
            "https://example.test/v1;key=demo",
            "https://example.test/v1;secret=demo",
            "https://example.test/v1;credentials=demo",
            "https://example.test/v1/api_key=demo",
            "https://example.test/v1/credentials=demo",
            "https://example.test/v1/CREDENTIALS=demo",
            "https://example.test/v1/credential=demo",
            "https://example.test/credentials=demo",
            // P0-04 核心向量：5 层编码键名本身，经 5 轮迭代解码露出 /api_key=demo 并拒绝
            "https://example.test/api_%252525256Bey=demo",
            "https://example.test/v1/api_%252525256Bey=demo",
            "https://example.test/v1%3Bapi_key%3Ddemo",
            "https://example.test/v1%3bapi_key%3ddemo",
            "https://example.test/v1%253Bapi_key%253Ddemo",
            "https://example.test/v1%25253Bapi_key%25253Ddemo",
            "https://example.test/v1%25253bTOKEN%25253ddemo",
            "https://example.test/v1%2525253Bkey%2525253Ddemo",
            // 5 层编码分隔符
            "https://example.test/v1%252525253Bapi_key%252525253Ddemo",
            "https://example.test/v1%252525253fapi_key=demo",
            "https://example.test/v1%2525252523frag",
            "https://user%2525252540example.test/v1",
            // 6 层编码及孤立 %25 链（解码后暴露不完整百分号序列）
            "https://example.test/v1%25252525253Bapi_key%25252525253Ddemo",
            "https://example.test/v1%252525252525",
            // 非法与不完整百分号序列（原始及解码中间态）
            "https://example.test/v1%",
            "https://example.test/v1%2",
            "https://example.test/v1%2G",
            "https://example.test/v1%ZZ/chat",
            "https://example.test/v1%G0/chat",
            "https://example.test/v1/%25ZZ",
            "https://example.test/v1/%25",
            // 16 轮刚好露出的凭据键 & 超 16 轮未收敛到不动点的深层编码
            nested_16_api_key.as_str(),
            nested_17_plain_a.as_str(),
            nested_17_api_key.as_str(),
            nested_17_non_ascii.as_str(),
            // 多层编码控制字符与单层 %3F / %23 / %40
            "https://example.test/v1%3Fapi_key%3Ddemo",
            "https://example.test/v1%23frag",
            "https://user%40example.test/v1",
            "https://example.test/v1%25250Ainjected",
        ];

        for bad in malicious_urls {
            let err = normalize_chat_completions_url(bad).expect_err(&format!(
                "multilayer/matrix credential URL must fail: {bad}"
            ));
            assert_eq!(err.code, AppErrorCode::InvalidInput, "input: {bad}");

            let cfg = AiClientConfig {
                base_url: bad.to_string(),
                ..AiClientConfig::default()
            };
            assert_eq!(
                cfg.validate()
                    .expect_err(&format!("AiClientConfig::validate must reject {bad}"))
                    .code,
                AppErrorCode::InvalidInput,
                "config input: {bad}"
            );
        }

        // 合法含非 ASCII UTF-8 百分号编码路径与普通路径在第 1 轮即收敛放行
        assert_eq!(
            normalize_chat_completions_url("https://example.test/proxy/%E4%B8%AD%E6%96%87/v1")
                .expect("UTF-8 percent-encoded path must be permitted"),
            "https://example.test/proxy/%E4%B8%AD%E6%96%87/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("https://example.test/tokens/v1")
                .expect("plain path segment containing 'tokens' without assignment must pass"),
            "https://example.test/tokens/v1/chat/completions"
        );
    }

    #[test]
    fn normalize_endpoint_fingerprint_canonicalizes_host_default_port_ipv6_and_path() {
        let openai_variants = [
            "https://api.openai.com",
            "https://api.openai.com/",
            "https://API.OPENAI.COM/v1/",
            "https://api.openai.com:443/v1",
            "HTTPS://Api.OpenAI.Com:443/v1/chat/completions/",
        ];
        for variant in openai_variants {
            assert_eq!(
                normalize_endpoint_fingerprint(variant).expect("valid openai variant"),
                "https://api.openai.com/v1/chat/completions",
                "variant={variant}"
            );
        }

        assert_eq!(
            normalize_endpoint_fingerprint("http://LOCALHOST:80/v1/")
                .expect("loopback default port omitted"),
            "http://localhost/v1/chat/completions"
        );
        assert_eq!(
            normalize_endpoint_fingerprint("http://LOCALHOST:11434/v1/")
                .expect("loopback non-default port preserved"),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            normalize_endpoint_fingerprint("http://[0:0:0:0:0:0:0:1]:8080/v1")
                .expect("ipv6 compressed"),
            "http://[::1]:8080/v1/chat/completions"
        );
        assert_ne!(
            normalize_endpoint_fingerprint("https://private.corp.example/v1").unwrap(),
            normalize_endpoint_fingerprint("https://api.openai.com/v1").unwrap()
        );
        assert_eq!(
            normalize_endpoint_fingerprint("http://remote.example.com/v1")
                .expect_err("remote plaintext http rejected by default")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            normalize_endpoint_fingerprint_with_options("http://REMOTE.EXAMPLE.COM:80/v1", true)
                .expect("explicit remote http allowed"),
            "http://remote.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn stream_commit_message_rejects_endpoint_binding_mismatch_with_zero_keychain_reads() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-private-endpoint-secret-9999"),
                "https://private-gateway.example.test/v1",
            )
            .expect("bind key to private endpoint");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let mismatched_cfg = AiClientConfig {
            base_url: format!("http://{addr}/v1"),
            ..AiClientConfig::default()
        };
        let mut frames = Vec::new();
        let err = rt
            .block_on(stream_commit_message(
                &mismatched_cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                10,
                |frame| frames.push(frame),
            ))
            .expect_err("mismatched target endpoint must be rejected before keychain read");

        assert_eq!(err.code, AppErrorCode::AuthFailed);
        assert!(!err.retryable);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_mismatch")
        );
        assert_eq!(backend.get_calls(), 0);
        assert!(listener.accept().is_err());
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            &frames[0],
            IpcStreamFrame::Failed { seq: 1, error, .. } if error.code == AppErrorCode::AuthFailed
        ));
    }

    #[test]
    fn stream_commit_message_rejects_unbound_credentials_with_zero_keychain_reads() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        // 已配置但未绑定任何端点的旧凭据必须被 stream_commit_message 直接拒绝，严禁读取密钥或发起网络请求
        keychain
            .set_api_key("default", SecretString::new("sk-unbound-legacy-key-8888"))
            .expect("seed unbound legacy key");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let cfg = AiClientConfig {
            base_url: format!("http://{addr}/v1"),
            ..AiClientConfig::default()
        };
        let mut frames = Vec::new();
        let err = rt
            .block_on(stream_commit_message(
                &cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                11,
                |frame| frames.push(frame),
            ))
            .expect_err("unbound credentials must be rejected before reading keychain");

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
        assert_eq!(backend.get_calls(), 0);
        assert!(listener.accept().is_err());
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            &frames[0],
            IpcStreamFrame::Failed { seq: 1, error, .. } if error.code == AppErrorCode::AuthFailed
        ));
    }

    #[test]
    fn config_default_and_validation_enforces_required_constraints() {
        let cfg = AiClientConfig::default();
        assert!(!cfg.allow_insecure_remote_http);
        assert!(cfg.validate().is_ok());

        let mut remote_http_default = cfg.clone();
        remote_http_default.base_url = "http://remote.example.com/v1".to_string();
        assert_eq!(
            remote_http_default.validate().unwrap_err().code,
            AppErrorCode::InvalidInput
        );

        let mut remote_http_explicit = remote_http_default;
        remote_http_explicit.allow_insecure_remote_http = true;
        assert!(remote_http_explicit.validate().is_ok());

        let mut bad_model = cfg.clone();
        bad_model.model = "   ".to_string();
        assert_eq!(
            bad_model.validate().unwrap_err().code,
            AppErrorCode::InvalidInput
        );

        let mut bad_connect = cfg.clone();
        bad_connect.connect_timeout_ms = 0;
        assert_eq!(
            bad_connect.validate().unwrap_err().code,
            AppErrorCode::InvalidInput
        );

        let mut bad_idle = cfg.clone();
        bad_idle.idle_timeout_ms = 0;
        assert_eq!(
            bad_idle.validate().unwrap_err().code,
            AppErrorCode::InvalidInput
        );

        let mut bad_account = cfg;
        bad_account.keychain_account = "bad\naccount".to_string();
        assert_eq!(
            bad_account.validate().unwrap_err().code,
            AppErrorCode::InvalidInput
        );
    }

    #[test]
    fn strip_outer_commit_fence_and_parse_commit_message_match_ts_parity_corpus() {
        assert_eq!(
            strip_outer_commit_fence("```gitcommit\nfeat: add client\n```"),
            "feat: add client"
        );
        assert_eq!(
            strip_outer_commit_fence(
                "\n\n  ```text  \r\nfeat: crlf\r\n\r\nline 1\r\nline 2\r\n  ```  \r\n"
            ),
            "feat: crlf\n\nline 1\nline 2"
        );
        assert_eq!(
            strip_outer_commit_fence("~~~gitcommit\rfeat: cr only\r\rbody\r~~~"),
            "feat: cr only\n\nbody"
        );
        assert_eq!(
            strip_outer_commit_fence("```\nfix: bare fence\n```"),
            "fix: bare fence"
        );
        assert_eq!(
            strip_outer_commit_fence(
                "```markdown\nfeat: nested\n\nExample:\n```rust\nlet x = 1;\n```\n```"
            ),
            "feat: nested\n\nExample:\n```rust\nlet x = 1;\n```"
        );
        assert_eq!(
            strip_outer_commit_fence("````markdown\nfeat: quad fence\n\n```\ncode\n```\n````"),
            "feat: quad fence\n\n```\ncode\n```"
        );

        // 未闭合围栏、内嵌未闭合、仅内部代码块、独立双代码块、单行或行内反引号均必须原样保留
        let unclosed = "```gitcommit\nfeat: still streaming";
        assert_eq!(strip_outer_commit_fence(unclosed), unclosed);

        let unclosed_outer = "```gitcommit\nfeat: outer open\n\n```rust\nlet x = 1;\n```";
        assert_eq!(strip_outer_commit_fence(unclosed_outer), unclosed_outer);

        let inner_only = "feat: keep code block\n\n```rust\nfn demo() {}\n```";
        assert_eq!(strip_outer_commit_fence(inner_only), inner_only);

        let two_blocks = "```rust\nfn a() {}\n```\n\nmiddle\n\n```rust\nfn b() {}\n```";
        assert_eq!(strip_outer_commit_fence(two_blocks), two_blocks);

        assert_eq!(strip_outer_commit_fence("```"), "```");
        assert_eq!(
            strip_outer_commit_fence("```inline```\nbody\n```"),
            "```inline```\nbody\n```"
        );

        // P2-04：仅消费标题与正文之间唯一 1 行约定空白分隔符，完整保留正文首尾空行与内部换行
        let raw_with_extra_blanks = "\r\n```gitcommit\r\n  feat(ai): stream commit drafts  \r\n\r\n\r\nFirst paragraph line 1.\r\nFirst paragraph line 2.\r\n\r\n```rust\r\n    let value = 42;\r\n```\r\n\r\n```\r\n";
        let parsed = parse_commit_message(raw_with_extra_blanks);
        assert_eq!(parsed.subject, "feat(ai): stream commit drafts");
        assert_eq!(
            parsed.body,
            "\nFirst paragraph line 1.\nFirst paragraph line 2.\n\n```rust\n    let value = 42;\n```\n"
        );

        // 标准单空行分隔符：消费该空行后得到干净正文
        let standard = "```gitcommit\nfeat(ai): standard\n\nLine 1\n\nLine 2\n```";
        let parsed_std = parse_commit_message(standard);
        assert_eq!(parsed_std.subject, "feat(ai): standard");
        assert_eq!(parsed_std.body, "Line 1\n\nLine 2");

        // 无空行直接跟正文时：不丢弃首行正文，并保留尾空行
        let no_sep = "feat(ai): compact\nBody line 1\n\n";
        let parsed_compact = parse_commit_message(no_sep);
        assert_eq!(parsed_compact.subject, "feat(ai): compact");
        assert_eq!(parsed_compact.body, "Body line 1\n\n");

        // 标题后全为空白行 -> body 为空
        let subject_only = parse_commit_message("\n  chore: single line  \n\n");
        assert_eq!(subject_only.subject, "chore: single line");
        assert!(subject_only.body.is_empty());

        let empty = parse_commit_message("   \n\r\n  ");
        assert!(empty.subject.is_empty());
        assert!(empty.body.is_empty());
    }

    #[test]
    fn sse_incremental_decoder_handles_whatwg_cr_lf_crlf_event_boundaries_and_limits() {
        let payload = concat!(
            "\u{FEFF}: keep-alive comment\r\n",
            "event: message\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"feat: 支持中文与表情 🚀\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":\n",
            "data: {\"content\":\"\\n\\n详细说明 ✨\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" 结尾\"}}]}\r\r",
            "data: [DONE]\r\n\r\n",
            ": trailing comment after done\n\n"
        );

        // 逐字节（1 byte）切分喂入，验证 BOM、多字节 UTF-8、\r\n、\n、独立 \r 与空行事件边界
        let mut decoder = SseIncrementalDecoder::new();
        let mut assembled = String::new();
        for byte in payload.as_bytes() {
            let chunks = decoder
                .feed_bytes(std::slice::from_ref(byte))
                .expect("valid byte stream must decode cleanly");
            for chunk in chunks {
                assert!(!chunk.contains('\u{FFFD}'));
                assembled.push_str(&chunk);
            }
        }
        let trailing = decoder.finish().expect("finish after [DONE] must succeed");
        assert!(trailing.is_empty());
        assert!(decoder.is_done());
        assert_eq!(assembled, "feat: 支持中文与表情 🚀\n\n详细说明 ✨ 结尾");

        // P1-17：data 在前、event: error 在后，空行前绝不提前消费 data，空行时必须报错
        let mut reversed_err_decoder = SseIncrementalDecoder::new();
        let pre_blank = reversed_err_decoder
            .feed_bytes(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"must-not-emit\"}}]}\nevent: error\n",
            )
            .expect("must buffer until blank line");
        assert!(pre_blank.is_empty());
        let reversed_err = reversed_err_decoder.feed_bytes(b"\n").unwrap_err();
        assert_eq!(reversed_err.code, AppErrorCode::IoError);

        // 流结束时残留未闭合事件（缺少空行）必须返回错误
        let mut unclosed_event = SseIncrementalDecoder::new();
        assert!(unclosed_event
            .feed_bytes(b"data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n")
            .unwrap()
            .is_empty());
        assert_eq!(
            unclosed_event.finish().unwrap_err().code,
            AppErrorCode::IoError
        );

        // 流结束时残留截断 UTF-8 字节必须报错而非产生乱码
        let mut truncated = SseIncrementalDecoder::new();
        assert!(truncated.feed_bytes(&[0xE4, 0xB8]).unwrap().is_empty());
        let err = truncated.finish().unwrap_err();
        assert_eq!(err.code, AppErrorCode::SerializationError);

        // 流内返回 error 字段必须触发显式错误
        let mut err_decoder = SseIncrementalDecoder::new();
        let stream_err = err_decoder
            .feed_bytes(b"data: {\"error\":{\"message\":\"quota exceeded\"}}\n\n")
            .unwrap_err();
        assert_eq!(stream_err.code, AppErrorCode::IoError);
        assert!(stream_err.message.contains("quota exceeded"));

        // P1-20：单行超过 256 KiB 立即拒绝
        let mut line_overflow = SseIncrementalDecoder::new();
        let oversized_line = vec![b'a'; MAX_SSE_LINE_BYTES + 1];
        assert_eq!(
            line_overflow.feed_bytes(&oversized_line).unwrap_err().code,
            AppErrorCode::IoError
        );

        // P1-20：单事件多行累计超过 512 KiB 立即拒绝
        let mut event_overflow = SseIncrementalDecoder::new();
        let chunk_data = format!("data: {}\n", "x".repeat(200 * 1024));
        assert!(event_overflow
            .feed_bytes(chunk_data.as_bytes())
            .unwrap()
            .is_empty());
        assert!(event_overflow
            .feed_bytes(chunk_data.as_bytes())
            .unwrap()
            .is_empty());
        assert_eq!(
            event_overflow
                .feed_bytes(chunk_data.as_bytes())
                .unwrap_err()
                .code,
            AppErrorCode::IoError
        );
    }

    #[test]
    fn stream_secret_guard_blocks_cross_chunk_raw_bearer_encoded_and_preserves_utf8() {
        // 1. 原始密钥跨分片拆分 + 中文多字节前缀：安全前缀可流出，密钥零字节流出
        let secret = "sk-split-secret-99887766";
        let mut guard = StreamSecretGuard::new(secret);
        let mut emitted = String::new();
        if let Some(s) = guard.push("feat(ai): 中文前缀 🚀 sk-split-").unwrap() {
            emitted.push_str(&s);
        }
        assert_eq!(emitted, "feat(ai): 中文前缀 🚀 ");
        assert!(guard.push("secret-99887766 suffix").is_err());
        assert!(!emitted.contains("sk-split-"));
        assert!(!emitted.contains(secret));

        // 2. Bearer <key>（含大小写变化）跨分片拆分：连带 "Bearer " 前缀一并扣留拦截
        let mut bearer_guard = StreamSecretGuard::new(secret);
        let mut bearer_emitted = String::new();
        if let Some(s) = bearer_guard.push("prefix bEaReR sk-split-").unwrap() {
            bearer_emitted.push_str(&s);
        }
        assert_eq!(bearer_emitted, "prefix ");
        assert!(bearer_guard.push("secret-99887766").is_err());
        assert!(!bearer_emitted.contains(secret));

        // 3. URL 百分号编码与 Base64 形态跨分片拆分均被拦截
        let special_secret = "sk-abc+def/123=xyz";
        let pct_upper = percent_encode_rfc3986(special_secret, true);
        let pct_mid = pct_upper.len() / 2;
        let mut pct_guard = StreamSecretGuard::new(special_secret);
        let _ = pct_guard
            .push(&format!("head {}", &pct_upper[..pct_mid]))
            .unwrap();
        assert!(pct_guard.push(&pct_upper[pct_mid..]).is_err());

        let b64 = encode_base64_standard(special_secret.as_bytes());
        let b64_mid = b64.len() / 2;
        let mut b64_guard = StreamSecretGuard::new(special_secret);
        let _ = b64_guard
            .push(&format!("head {}", &b64[..b64_mid]))
            .unwrap();
        assert!(b64_guard.push(&b64[b64_mid..]).is_err());

        // 4. 仅命中安全前缀但流正常结束时，finish() 完整无损冲刷尾部
        let mut safe_guard = StreamSecretGuard::new(secret);
        let mut safe_out = String::new();
        for ch_chunk in ["feat: 中文", "sk-not", " really"] {
            if let Some(s) = safe_guard.push(ch_chunk).unwrap() {
                safe_out.push_str(&s);
            }
        }
        if let Some(tail) = safe_guard.finish().unwrap() {
            safe_out.push_str(&tail);
        }
        assert_eq!(safe_out, "feat: 中文sk-not really");
    }

    #[test]
    fn https_curl_command_and_stdin_config_hardening_has_zero_disk_payload() {
        let cmd = build_https_curl_command(Duration::from_millis(2_500))
            .expect("trusted system curl binary must resolve on host");
        let program_path = std::path::Path::new(cmd.get_program());
        assert!(
            program_path.is_absolute(),
            "curl binary must be resolved to a trusted absolute path, got: {}",
            program_path.display()
        );
        assert_ne!(cmd.get_program(), std::ffi::OsStr::new("curl"));

        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args.first().map(String::as_str), Some("-q"));
        assert!(args.iter().any(|a| a == "-g"));
        assert!(args
            .windows(2)
            .any(|w| w[0] == "--proto" && w[1] == "=https"));
        assert!(args.windows(2).any(|w| w[0] == "-K" && w[1] == "-"));
        assert!(!args.iter().any(|a| a.starts_with("--data")));
        assert!(!args.iter().any(|a| a.starts_with('@')));

        // 验证 env_clear() 生效：仅允许存在受信任最小 PATH，不继承任何敏感、代理或宿主自定义 PATH
        let expected_path = crate::platform::trusted_curl_path_env();
        let mut saw_path = false;
        for (key, val) in cmd.get_envs() {
            assert_eq!(key.to_string_lossy(), "PATH");
            assert_eq!(
                val.map(|v| v.to_string_lossy().into_owned()).as_deref(),
                Some(expected_path.as_str())
            );
            saw_path = true;
        }
        assert_eq!(saw_path, !expected_path.is_empty());

        // 验证 stdin -K - 内存配置转义与无损往返（含反斜杠、双引号、\n/\r/\t、中文与 @ 前缀防文件读取）
        let url = "https://api.openai.com/v1/chat/completions";
        let secret = "sk-curl-\"escaped\"\\secret-42";
        let body = serde_json::to_vec(&serde_json::json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "messages": [
                {"role": "system", "content": "@not-a-file\nline2\t\"quoted\"\\path"},
                {"role": "user", "content": "diff --git a/src/lib.rs b/src/lib.rs\r\n+println!(\"中文 🚀\");"}
            ]
        }))
        .unwrap();

        let cfg_bytes = build_https_curl_stdin_config(url, secret, &body).unwrap();
        let cfg_text = std::str::from_utf8(cfg_bytes.as_slice()).unwrap();
        let cfg_lines: Vec<&str> = cfg_text.lines().collect();
        assert_eq!(cfg_lines.len(), 3);

        let url_val = cfg_lines[0].strip_prefix("url = ").unwrap();
        let header_val = cfg_lines[1].strip_prefix("header = ").unwrap();
        let data_val = cfg_lines[2].strip_prefix("data-raw = ").unwrap();

        assert_eq!(unescape_curl_config_quoted(url_val), url);
        assert_eq!(
            unescape_curl_config_quoted(header_val),
            format!("Authorization: Bearer {secret}")
        );
        assert_eq!(
            unescape_curl_config_quoted(data_val),
            std::str::from_utf8(&body).unwrap()
        );

        // 直接转义含原始 \n / \r / \t / " / \ 的字符串也必须可无损还原，且拒绝 NUL 等非法控制字符
        let raw_special = "a\nb\rc\td\"e\\f";
        let escaped_raw = escape_curl_config_data_raw(raw_special).unwrap();
        assert_eq!(
            unescape_curl_config_quoted(&format!("\"{escaped_raw}\"")),
            raw_special
        );
        assert!(escape_curl_config_data_raw("bad\0nul").is_err());
        assert!(escape_curl_config_value("bad\nheader").is_err());
    }

    #[test]
    fn chunked_body_decoder_reassembles_fragmented_chunks_and_extensions() {
        let raw = b"4;ext=1\r\nWiki\r\n5\r\npedia\r\n0\r\nX-Trailer: ok\r\n\r\n";
        let mut decoder = ChunkedBodyDecoder::new();
        let mut out = Vec::new();
        for chunk in raw.chunks(2) {
            out.extend_from_slice(&decoder.feed(chunk).unwrap());
        }
        assert!(decoder.is_finished());
        assert_eq!(out, b"Wikipedia");

        // 缺少 0 长度终结块时 is_finished() 必须为 false
        let mut incomplete = ChunkedBodyDecoder::new();
        assert_eq!(incomplete.feed(b"4\r\nWiki\r\n").unwrap(), b"Wiki");
        assert!(!incomplete.is_finished());
    }

    #[test]
    fn stream_frame_emitter_enforces_monotonic_seq_and_single_terminal_frame() {
        let mut frames = Vec::new();
        {
            let mut emitter = StreamFrameEmitter::new("req-1", "op-1", |frame| frames.push(frame));
            assert!(emitter.emit_delta("hel".to_string()));
            assert!(!emitter.emit_delta(String::new()));
            assert!(emitter.emit_delta("lo".to_string()));
            assert!(emitter.emit_completed(9).is_some());
            // 终态后任何增量或重复终态均必须被静默拦截
            assert!(!emitter.emit_delta("late".to_string()));
            assert!(emitter.emit_cancelled().is_none());
            assert!(emitter
                .emit_failed(AppError::internal_error("duplicate"))
                .is_none());
        }

        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[0],
            IpcStreamFrame::Delta {
                request_id: "req-1".to_string(),
                operation_id: "op-1".to_string(),
                seq: 1,
                chunk: "hel".to_string(),
            }
        );
        assert_eq!(
            frames[1],
            IpcStreamFrame::Delta {
                request_id: "req-1".to_string(),
                operation_id: "op-1".to_string(),
                seq: 2,
                chunk: "lo".to_string(),
            }
        );
        assert_eq!(
            frames[2],
            IpcStreamFrame::Completed {
                request_id: "req-1".to_string(),
                operation_id: "op-1".to_string(),
                seq: 3,
                state_version: 9,
            }
        );
    }

    #[test]
    fn session_registry_registers_cancels_idempotently_and_removes() {
        let registry = AiStreamSessionRegistry::new();
        let handle = AiCancelHandle::new();

        assert_eq!(
            registry.register("   ", handle.clone()).unwrap_err().code,
            AppErrorCode::InvalidInput
        );
        registry.register("req-abc", handle.clone()).unwrap();
        assert!(registry.contains("req-abc"));
        assert!(!handle.is_cancelled());

        // 重复注册同一 request_id 返回 InvalidInput
        assert_eq!(
            registry
                .register("req-abc", AiCancelHandle::new())
                .unwrap_err()
                .code,
            AppErrorCode::InvalidInput
        );

        assert!(registry.cancel("req-abc"));
        assert!(handle.is_cancelled());
        assert!(registry.cancel("req-abc"));
        assert!(!registry.cancel("req-missing"));

        let removed = registry.remove("req-abc");
        assert!(removed.is_some());
        assert!(!registry.contains("req-abc"));
        assert!(registry.remove("req-abc").is_none());
    }

    #[test]
    fn stream_commit_message_enforces_identity_context_binding_before_keychain_read() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-never-read-12345678"),
                &format!("http://{addr}"),
            )
            .unwrap();

        let cfg = AiClientConfig {
            base_url: format!("http://{addr}"),
            ..AiClientConfig::default()
        };

        // 1. index_version 错配 -> StaleState + 唯一 Failed 帧 + 零密钥读取 + 零连接
        let mut stale_id = sample_identity();
        stale_id.index_version = 99;
        let mut stale_frames = Vec::new();
        let stale_err = rt
            .block_on(stream_commit_message(
                &cfg,
                &stale_id,
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                42,
                |f| stale_frames.push(f),
            ))
            .unwrap_err();
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_err.latest_index_version, Some(3));
        assert_eq!(stale_frames.len(), 1);
        assert!(matches!(
            &stale_frames[0],
            IpcStreamFrame::Failed { seq: 1, .. }
        ));
        assert_eq!(backend.get_calls(), 0);
        assert!(listener.accept().is_err());

        // 2. repo_id 为空 -> InvalidInput + 唯一 Failed 帧 + 零密钥读取
        let mut empty_repo_id = sample_identity();
        empty_repo_id.repo_id = "  ".to_string();
        let mut empty_repo_frames = Vec::new();
        let empty_repo_err = rt
            .block_on(stream_commit_message(
                &cfg,
                &empty_repo_id,
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                42,
                |f| empty_repo_frames.push(f),
            ))
            .unwrap_err();
        assert_eq!(empty_repo_err.code, AppErrorCode::InvalidInput);
        assert_eq!(empty_repo_frames.len(), 1);
        assert!(matches!(
            &empty_repo_frames[0],
            IpcStreamFrame::Failed { seq: 1, .. }
        ));
        assert_eq!(backend.get_calls(), 0);

        // 3. 远程非回环 http:// 默认拒绝 -> InvalidInput + 唯一 Failed 帧 + 零密钥读取
        let remote_http_cfg = AiClientConfig {
            base_url: "http://remote.example.com/v1".to_string(),
            ..AiClientConfig::default()
        };
        let mut remote_frames = Vec::new();
        let remote_err = rt
            .block_on(stream_commit_message(
                &remote_http_cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                42,
                |f| remote_frames.push(f),
            ))
            .unwrap_err();
        assert_eq!(remote_err.code, AppErrorCode::InvalidInput);
        assert_eq!(remote_frames.len(), 1);
        assert_eq!(backend.get_calls(), 0);
    }

    #[test]
    fn stream_commit_message_blocks_cross_chunk_secret_leak_in_http_200_stream() {
        let secret = "sk-cross-chunk-leak-guard-99887766";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"feat(ai): 安全前缀\\n\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"sk-cross-chunk-\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"leak-guard-99887766\\n\"}}]}\n\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
            assert_peer_disconnected(
                &mut stream,
                Duration::from_secs(3),
                "cross-chunk secret leak abort",
            );
        });

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new(secret),
                &format!("http://{addr}"),
            )
            .unwrap();

        let cfg = AiClientConfig {
            base_url: format!("http://{addr}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 5_000,
            ..AiClientConfig::default()
        };
        let identity = sample_identity();
        let mut frames = Vec::new();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(stream_commit_message(
                &cfg,
                &identity,
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                10,
                |frame| frames.push(frame),
            ))
            .unwrap_err();

        server.join().unwrap();

        assert_eq!(err.code, AppErrorCode::IoError);
        assert_eq!(err.message, SECRET_LEAK_BLOCKED_MESSAGE);
        assert!(!err.retryable);

        assert_eq!(frames.len(), 2);
        assert_eq!(
            frames[0],
            IpcStreamFrame::Delta {
                request_id: identity.request_id.clone(),
                operation_id: identity.operation_id.clone(),
                seq: 1,
                chunk: "feat(ai): 安全前缀\n".to_string(),
            }
        );
        assert!(matches!(
            &frames[1],
            IpcStreamFrame::Failed { seq: 2, error, .. } if error.code == AppErrorCode::IoError
        ));

        let delta_concat: String = frames
            .iter()
            .filter_map(|f| match f {
                IpcStreamFrame::Delta { chunk, .. } => Some(chunk.as_str()),
                _ => None,
            })
            .collect();
        assert!(!delta_concat.contains("sk-cross-chunk-"));
        assert!(!delta_concat.contains("leak-guard-99887766"));
        assert!(!delta_concat.contains(secret));
        assert!(!serde_json::to_string(&err).unwrap().contains(secret));
        assert!(!serde_json::to_string(&frames).unwrap().contains(secret));
    }

    #[test]
    fn stream_commit_message_rejects_truncated_http_missing_chunk_end_and_empty_subject() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );

        let responses: [(&str, String); 5] = [
            (
                "truncated-content-length-no-done",
                concat!(
                    "HTTP/1.1 200 OK\r\n",
                    "Content-Type: text/event-stream\r\n",
                    "Content-Length: 1000\r\n",
                    "Connection: close\r\n\r\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"feat: partial\"}}]}\n\n"
                )
                .to_string(),
            ),
            (
                "truncated-content-length-with-done",
                concat!(
                    "HTTP/1.1 200 OK\r\n",
                    "Content-Type: text/event-stream\r\n",
                    "Content-Length: 1000\r\n",
                    "Connection: close\r\n\r\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"feat: partial\"}}]}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_string(),
            ),
            (
                "chunked-missing-zero-terminator",
                {
                    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"feat: chunk\"}}]}\n\ndata: [DONE]\n\n";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n",
                        body.len(),
                        body
                    )
                },
            ),
            (
                "http-200-empty-body",
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string(),
            ),
            (
                "http-200-blank-subject",
                concat!(
                    "HTTP/1.1 200 OK\r\n",
                    "Content-Type: text/event-stream\r\n",
                    "Connection: close\r\n\r\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"   \\n\\n  \"}}]}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_string(),
            ),
        ];

        for (label, raw_response) in responses {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_request_until_end(&mut stream);
                stream.write_all(raw_response.as_bytes()).unwrap();
                stream.flush().unwrap();
            });

            let cfg = AiClientConfig {
                base_url: format!("http://{addr}"),
                connect_timeout_ms: 2_000,
                idle_timeout_ms: 2_000,
                ..AiClientConfig::default()
            };
            keychain
                .set_api_key_for_endpoint(
                    "default",
                    SecretString::new("sk-integrity-check-12345"),
                    &cfg.base_url,
                )
                .unwrap();
            let mut frames = Vec::new();
            let err = match rt.block_on(stream_commit_message(
                &cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| frames.push(f),
            )) {
                Ok(ok) => panic!("case {label} must fail, got Ok({ok:?})"),
                Err(err) => err,
            };
            server.join().unwrap();

            assert_eq!(err.code, AppErrorCode::IoError, "case {label}");
            assert!(
                matches!(frames.last(), Some(IpcStreamFrame::Failed { .. })),
                "case {label} must end with Failed frame, got {frames:?}"
            );
            assert_eq!(
                frames
                    .iter()
                    .filter(|f| matches!(
                        f,
                        IpcStreamFrame::Completed { .. }
                            | IpcStreamFrame::Failed { .. }
                            | IpcStreamFrame::Cancelled { .. }
                    ))
                    .count(),
                1,
                "case {label} must emit strictly 1 terminal frame"
            );
        }
    }

    #[test]
    fn stream_commit_message_handles_data_before_error_event_without_emitting_delta() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"should-never-reach-ui\"}}]}\r\n",
                "event: error\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-whatwg-error-123456"),
                &format!("http://{addr}"),
            )
            .unwrap();

        let cfg = AiClientConfig {
            base_url: format!("http://{addr}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            ..AiClientConfig::default()
        };
        let mut frames = Vec::new();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(stream_commit_message(
                &cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| frames.push(f),
            ))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.code, AppErrorCode::IoError);
        assert_eq!(frames.len(), 1);
        assert!(matches!(&frames[0], IpcStreamFrame::Failed { seq: 1, .. }));
    }

    #[test]
    fn stream_commit_message_disconnects_on_bounded_buffer_overflow() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );

        // 1. 单行无换行超 256 KiB -> 立刻断连并仅发唯一 Failed
        let listener_line = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_line = listener_line.local_addr().unwrap();
        let server_line = thread::spawn(move || {
            let (mut stream, _) = listener_line.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            let block = vec![b'a'; 16 * 1024];
            let mut disconnected_during_write = false;
            for _ in 0..24 {
                if let Err(err) = stream.write_all(&block) {
                    assert!(matches!(
                        err.kind(),
                        ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                    ));
                    disconnected_during_write = true;
                    break;
                }
            }
            if !disconnected_during_write {
                let _ = stream.flush();
                assert_peer_disconnected(
                    &mut stream,
                    Duration::from_secs(3),
                    "single SSE line overflow",
                );
            }
        });

        let cfg_line = AiClientConfig {
            base_url: format!("http://{addr_line}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 5_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-bounded-limit-123456"),
                &cfg_line.base_url,
            )
            .unwrap();
        let mut line_frames = Vec::new();
        let line_err = rt
            .block_on(stream_commit_message(
                &cfg_line,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| line_frames.push(f),
            ))
            .unwrap_err();
        server_line.join().unwrap();

        assert_eq!(line_err.code, AppErrorCode::IoError);
        assert_eq!(line_frames.len(), 1);
        assert!(matches!(
            &line_frames[0],
            IpcStreamFrame::Failed { seq: 1, .. }
        ));

        // 2. 累计正文超 2 MiB -> 立刻断连并发唯一 Failed
        let listener_total = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_total = listener_total.local_addr().unwrap();
        let server_total = thread::spawn(move || {
            let (mut stream, _) = listener_total.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            let payload_chunk = "x".repeat(32 * 1024);
            let event = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{payload_chunk}\"}}}}]}}\n\n"
            );
            let mut disconnected_during_write = false;
            for _ in 0..80 {
                if let Err(err) = stream.write_all(event.as_bytes()) {
                    assert!(matches!(
                        err.kind(),
                        ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                    ));
                    disconnected_during_write = true;
                    break;
                }
            }
            if !disconnected_during_write {
                let _ = stream.flush();
                assert_peer_disconnected(
                    &mut stream,
                    Duration::from_secs(3),
                    "accumulated body > 2MiB overflow",
                );
            }
        });

        let cfg_total = AiClientConfig {
            base_url: format!("http://{addr_total}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 5_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-bounded-limit-123456"),
                &cfg_total.base_url,
            )
            .unwrap();
        let mut total_frames = Vec::new();
        let total_err = rt
            .block_on(stream_commit_message(
                &cfg_total,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| total_frames.push(f),
            ))
            .unwrap_err();
        server_total.join().unwrap();

        assert_eq!(total_err.code, AppErrorCode::IoError);
        assert!(matches!(
            total_frames.last(),
            Some(IpcStreamFrame::Failed { .. })
        ));
    }

    #[test]
    fn terminal_state_machine_eliminates_cancel_vs_complete_race() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );

        // 场景 A：确定性屏障保证取消先于 Runner 原子进入 Finalizing(1) -> 必得 Cancelled
        let listener_a = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        let server_a = thread::spawn(move || {
            let (mut stream, _) = listener_a.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"feat: race test\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let cancel_a = AiCancelHandle::new();
        let cancel_a_thread = cancel_a.clone();
        let barrier_a_start = Arc::new(Barrier::new(2));
        let barrier_a_done = Arc::new(Barrier::new(2));
        let b_start_t = Arc::clone(&barrier_a_start);
        let b_done_t = Arc::clone(&barrier_a_done);
        let canceller_a = thread::spawn(move || {
            b_start_t.wait();
            let won = cancel_a_thread.try_cancel();
            b_done_t.wait();
            won
        });

        let cfg_a = AiClientConfig {
            base_url: format!("http://{addr_a}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-atomic-arb-123456"),
                &cfg_a.base_url,
            )
            .unwrap();
        let mut frames_a = Vec::new();
        let res_a = rt.block_on(stream_commit_message(
            &cfg_a,
            &sample_identity(),
            &sample_context(),
            &keychain,
            cancel_a.clone(),
            5,
            |frame| {
                if matches!(frame, IpcStreamFrame::Delta { .. }) {
                    barrier_a_start.wait();
                    barrier_a_done.wait();
                }
                frames_a.push(frame);
            },
        ));
        server_a.join().unwrap();
        assert!(canceller_a.join().unwrap());
        assert_eq!(res_a.unwrap_err().code, AppErrorCode::Cancelled);
        assert!(cancel_a.is_cancelled());
        assert_eq!(cancel_a.state_code(), STREAM_STATE_TERMINAL);
        assert!(matches!(
            frames_a.last(),
            Some(IpcStreamFrame::Cancelled { .. })
        ));

        // 场景 B：Runner 已原子进入 Finalizing(1) 并正在发射 Completed，迟到的取消必失败且不翻转结果
        let listener_b = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        let server_b = thread::spawn(move || {
            let (mut stream, _) = listener_b.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"feat: committed\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let cancel_b = AiCancelHandle::new();
        let cancel_b_thread = cancel_b.clone();
        let barrier_b_start = Arc::new(Barrier::new(2));
        let barrier_b_done = Arc::new(Barrier::new(2));
        let b_start_t = Arc::clone(&barrier_b_start);
        let b_done_t = Arc::clone(&barrier_b_done);
        let canceller_b = thread::spawn(move || {
            b_start_t.wait();
            let won = cancel_b_thread.try_cancel();
            b_done_t.wait();
            won
        });

        let cfg_b = AiClientConfig {
            base_url: format!("http://{addr_b}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-atomic-arb-123456"),
                &cfg_b.base_url,
            )
            .unwrap();
        let mut frames_b = Vec::new();
        let res_b = rt
            .block_on(stream_commit_message(
                &cfg_b,
                &sample_identity(),
                &sample_context(),
                &keychain,
                cancel_b.clone(),
                6,
                |frame| {
                    if matches!(frame, IpcStreamFrame::Completed { .. }) {
                        barrier_b_start.wait();
                        barrier_b_done.wait();
                    }
                    frames_b.push(frame);
                },
            ))
            .expect("Runner claiming Finalizing first must complete cleanly");
        server_b.join().unwrap();
        assert!(!canceller_b.join().unwrap());
        assert!(!cancel_b.is_cancelled());
        assert_eq!(cancel_b.state_code(), STREAM_STATE_TERMINAL);
        assert_eq!(res_b.parsed.subject, "feat: committed");

        // 场景 C：多线程高竞争 CAS 压测，每轮严格只有唯一胜者
        for _ in 0..50 {
            let handle = AiCancelHandle::new();
            let h1 = handle.clone();
            let h2 = handle.clone();
            let gate = Arc::new(Barrier::new(2));
            let g1 = Arc::clone(&gate);
            let g2 = Arc::clone(&gate);

            let t1 = thread::spawn(move || {
                g1.wait();
                h1.try_cancel()
            });
            let t2 = thread::spawn(move || {
                g2.wait();
                h2.try_claim_terminal_for_runner().is_ok()
            });

            let cancel_won = t1.join().unwrap();
            let runner_won = t2.join().unwrap();
            assert_ne!(cancel_won, runner_won, "exact single winner required");
            handle.mark_terminal();
            assert_eq!(handle.state_code(), STREAM_STATE_TERMINAL);
            assert_eq!(handle.is_cancelled(), cancel_won);
        }
    }

    #[test]
    fn connect_phase_cancellation_and_timeout_reclaim_resources_deterministically() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );

        // 1. 建连后等待响应头阶段被外部取消：在短时间内退出并确保服务端收到明确断连
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted_barrier = Arc::new(Barrier::new(2));
        let barrier_srv = Arc::clone(&accepted_barrier);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            barrier_srv.wait();
            assert_peer_disconnected(
                &mut stream,
                Duration::from_secs(3),
                "pre-header connect/wait cancel",
            );
        });

        let cancel = AiCancelHandle::new();
        let cancel_trigger = cancel.clone();
        let canceller = thread::spawn(move || {
            accepted_barrier.wait();
            cancel_trigger.cancel();
        });

        let cfg = AiClientConfig {
            base_url: format!("http://localhost:{}", addr.port()),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 5_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-connect-cancel-12345"),
                &cfg.base_url,
            )
            .unwrap();
        let started = Instant::now();
        let mut frames = Vec::new();
        let err = rt
            .block_on(stream_commit_message(
                &cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                cancel.clone(),
                1,
                |f| frames.push(f),
            ))
            .unwrap_err();
        let elapsed = started.elapsed();

        canceller.join().unwrap();
        server.join().unwrap();

        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert!(elapsed < Duration::from_secs(2));
        assert_eq!(cancel.state_code(), STREAM_STATE_TERMINAL);
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            &frames[0],
            IpcStreamFrame::Cancelled { seq: 1, .. }
        ));

        // 2. 已关闭端口快速失败，不陷入长阻塞
        let unused_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = unused_listener.local_addr().unwrap();
        drop(unused_listener);

        let closed_cfg = AiClientConfig {
            base_url: format!("http://{closed_addr}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-connect-cancel-12345"),
                &closed_cfg.base_url,
            )
            .unwrap();
        let mut closed_frames = Vec::new();
        let closed_err = rt
            .block_on(stream_commit_message(
                &closed_cfg,
                &sample_identity(),
                &sample_context(),
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| closed_frames.push(f),
            ))
            .unwrap_err();
        assert_eq!(closed_err.code, AppErrorCode::IoError);
        assert_eq!(closed_frames.len(), 1);
        assert!(matches!(
            &closed_frames[0],
            IpcStreamFrame::Failed { seq: 1, .. }
        ));
    }

    #[test]
    fn stream_commit_message_streams_chunked_http_with_non_static_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let raw_req = read_request_until_end(&mut stream);
            assert!(raw_req.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
            assert!(raw_req.contains("Authorization: Bearer custom-opaque-secret-9981\r\n"));

            // 故意在汉字“中”(E4 B8 AD)的多字节内部切断 HTTP chunk，验证跨字节无乱码
            let part1 =
                b"data: {\"choices\":[{\"delta\":{\"content\":\"```gitcommit\\nfeat: \xe4\xb8";
            let part2 = b"\xad\xe6\x96\x87\\n\\nbody line\\n```\"}}]}\n\ndata: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
                part1.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.write_all(part1).unwrap();
            stream
                .write_all(format!("\r\n{:x}\r\n", part2.len()).as_bytes())
                .unwrap();
            stream.write_all(part2).unwrap();
            stream.write_all(b"\r\n0\r\n\r\n").unwrap();
            stream.flush().unwrap();
        });

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("custom-opaque-secret-9981"),
                &format!("http://{addr}/"),
            )
            .unwrap();

        let config = AiClientConfig {
            base_url: format!("http://{addr}/"),
            model: "gpt-4o-mini".to_string(),
            system_prompt: "Generate commit".to_string(),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            keychain_account: "default".to_string(),
            allow_insecure_remote_http: false,
        };
        let identity = sample_identity();
        let context = sample_context();
        let cancel = AiCancelHandle::new();

        // 故意借用局部变量 `collected`（非 'static 闭包）以编译期验证 F 不要求 'static
        let mut collected = Vec::new();
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let result = rt
            .block_on(stream_commit_message(
                &config,
                &identity,
                &context,
                &keychain,
                cancel,
                42,
                |frame| collected.push(frame),
            ))
            .expect("chunked SSE stream must succeed");

        server.join().unwrap();

        assert_eq!(backend.get_calls(), 1);
        assert_eq!(result.parsed.subject, "feat: 中文");
        assert_eq!(result.parsed.body, "body line");
        assert_eq!(
            result.terminal_frame,
            IpcStreamFrame::Completed {
                request_id: identity.request_id.clone(),
                operation_id: identity.operation_id.clone(),
                seq: 2,
                state_version: 42,
            }
        );
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[1], result.terminal_frame);
    }

    #[test]
    fn stream_commit_message_redacts_secret_on_401_and_handles_early_cancel_and_idle_timeout() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let context = sample_context();
        let identity = sample_identity();

        // 1. 身份为空时直接报错且零帧发射
        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        let mut bad_id = identity.clone();
        bad_id.request_id = "  ".to_string();
        let mut zero_frames = Vec::new();
        let bad_err = rt
            .block_on(stream_commit_message(
                &AiClientConfig::default(),
                &bad_id,
                &context,
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| zero_frames.push(f),
            ))
            .unwrap_err();
        assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
        assert!(zero_frames.is_empty());

        // 2. 提前取消：绝不触发钥匙串读取，精确发射 1 帧 Cancelled
        let early_cancel = AiCancelHandle::new();
        early_cancel.cancel();
        let mut cancel_frames = Vec::new();
        let cancel_err = rt
            .block_on(stream_commit_message(
                &AiClientConfig::default(),
                &identity,
                &context,
                &keychain,
                early_cancel,
                1,
                |f| cancel_frames.push(f),
            ))
            .unwrap_err();
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(backend.get_calls(), 0);
        assert_eq!(
            cancel_frames,
            vec![IpcStreamFrame::Cancelled {
                request_id: identity.request_id.clone(),
                operation_id: identity.operation_id.clone(),
                seq: 1,
            }]
        );

        // 3. HTTP 401 回显明文自定义密钥：返回 AuthFailed 且消息与 Failed 帧彻底脱敏
        let secret_literal = "opaque-provider-secret-never-leak-777";
        let listener_401 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_401 = listener_401.local_addr().unwrap();
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new(secret_literal),
                &format!("http://{addr_401}"),
            )
            .unwrap();
        let server_401 = thread::spawn(move || {
            let (mut stream, _) = listener_401.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let body = format!(
                "{{\"error\":{{\"message\":\"invalid api_key={secret_literal} Bearer {secret_literal}\"}}}}"
            );
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let cfg_401 = AiClientConfig {
            base_url: format!("http://{addr_401}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            ..AiClientConfig::default()
        };
        let mut err_frames = Vec::new();
        let auth_err = rt
            .block_on(stream_commit_message(
                &cfg_401,
                &identity,
                &context,
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| err_frames.push(f),
            ))
            .unwrap_err();
        server_401.join().unwrap();

        assert_eq!(auth_err.code, AppErrorCode::AuthFailed);
        assert_eq!(err_frames.len(), 1);
        let serialized_err = serde_json::to_string(&auth_err).unwrap();
        let serialized_frames = serde_json::to_string(&err_frames).unwrap();
        assert!(!serialized_err.contains(secret_literal));
        assert!(!serialized_frames.contains(secret_literal));

        // 4. 空闲超时：断开连接并精确发射 1 帧 Failed（P2-09 严格断言真实断连）
        let listener_idle = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_idle = listener_idle.local_addr().unwrap();
        let server_idle = thread::spawn(move || {
            let (mut stream, _) = listener_idle.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            stream.flush().unwrap();
            assert_peer_disconnected(&mut stream, Duration::from_secs(3), "idle timeout");
        });

        let cfg_idle = AiClientConfig {
            base_url: format!("http://{addr_idle}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 100,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new(secret_literal),
                &cfg_idle.base_url,
            )
            .unwrap();
        let mut idle_frames = Vec::new();
        let idle_err = rt
            .block_on(stream_commit_message(
                &cfg_idle,
                &identity,
                &context,
                &keychain,
                AiCancelHandle::new(),
                1,
                |f| idle_frames.push(f),
            ))
            .unwrap_err();
        server_idle.join().unwrap();

        assert_eq!(idle_err.code, AppErrorCode::IoError);
        assert!(idle_err.retryable);
        assert_eq!(idle_frames.len(), 1);
        assert!(matches!(
            &idle_frames[0],
            IpcStreamFrame::Failed { seq: 1, .. }
        ));
    }

    #[test]
    fn stream_commit_message_cancels_mid_stream_and_closes_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            let first = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"
            );
            stream.write_all(first.as_bytes()).unwrap();
            stream.flush().unwrap();
            assert_peer_disconnected(&mut stream, Duration::from_secs(3), "mid-stream cancel");
        });

        let backend = Arc::new(MemoryKeychainBackend::new());
        let keychain = KeychainManager::with_backend(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-cancel-mid-12345678"),
                &format!("http://{addr}"),
            )
            .unwrap();

        let cfg = AiClientConfig {
            base_url: format!("http://{addr}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 5_000,
            ..AiClientConfig::default()
        };
        let identity = sample_identity();
        let context = sample_context();
        let cancel = AiCancelHandle::new();
        let cancel_in_cb = cancel.clone();
        let mut frames = Vec::new();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(stream_commit_message(
                &cfg,
                &identity,
                &context,
                &keychain,
                cancel,
                7,
                |frame| {
                    if matches!(frame, IpcStreamFrame::Delta { .. }) {
                        cancel_in_cb.cancel();
                    }
                    frames.push(frame);
                },
            ))
            .unwrap_err();

        server.join().unwrap();

        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert_eq!(
            frames,
            vec![
                IpcStreamFrame::Delta {
                    request_id: identity.request_id.clone(),
                    operation_id: identity.operation_id.clone(),
                    seq: 1,
                    chunk: "partial".to_string(),
                },
                IpcStreamFrame::Cancelled {
                    request_id: identity.request_id.clone(),
                    operation_id: identity.operation_id.clone(),
                    seq: 2,
                },
            ]
        );
    }
}
