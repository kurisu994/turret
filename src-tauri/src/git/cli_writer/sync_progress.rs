//! 同步进程 stderr 进度解析、认证提示识别与严格有序流式帧发射。

use super::clone_command::BoundedByteTail;
use super::clone_registry::lock_std_mutex;
use super::MAX_SYNC_UNBROKEN_LINE_BYTES;
use crate::ipc::{
    sanitize_diagnostic, validate_sync_stream_frame, AppError, SyncAuthMode, SyncStreamFrame,
    MAX_JS_SAFE_INT,
};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

/// 同步流式帧有序发射器（保证 `seq` 单调递增、每帧通过契约校验、脱敏且终态互斥）
pub(super) struct SyncFrameEmitterState {
    pub(super) next_seq: u64,
    pub(super) terminal_emitted: bool,
    last_auth_hint: Option<Option<String>>,
}

pub(super) struct SyncFrameEmitter {
    pub(super) operation_id: String,
    pub(super) on_frame: Arc<dyn Fn(SyncStreamFrame) + Send + Sync + 'static>,
    pub(super) state: StdMutex<SyncFrameEmitterState>,
}

impl SyncFrameEmitter {
    pub(super) fn new<F>(operation_id: String, on_frame: F) -> Self
    where
        F: Fn(SyncStreamFrame) + Send + Sync + 'static,
    {
        Self {
            operation_id,
            on_frame: Arc::new(on_frame),
            state: StdMutex::new(SyncFrameEmitterState {
                next_seq: 1,
                terminal_emitted: false,
                last_auth_hint: None,
            }),
        }
    }

    pub(super) fn emit_progress(&self, phase: &str, percent: Option<u8>, message: Option<String>) {
        let clean_phase: String = phase.trim().chars().filter(|ch| !ch.is_control()).collect();
        if clean_phase.is_empty() {
            return;
        }
        let clean_percent = percent.filter(|&p| p <= 100);
        let clean_message = message.map(|m| sanitize_diagnostic(&m));

        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted || guard.next_seq >= MAX_JS_SAFE_INT {
            return;
        }
        let seq = guard.next_seq;
        let frame = SyncStreamFrame::Progress {
            operation_id: self.operation_id.clone(),
            seq,
            phase: clean_phase,
            percent: clean_percent,
            message: clean_message,
        };
        if validate_sync_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            (self.on_frame)(frame);
        }
    }

    fn emit_auth_waiting(&self, prompt_hint: Option<String>) {
        let clean_hint = prompt_hint
            .map(|raw| {
                sanitize_diagnostic(&raw)
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .collect::<String>()
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted || guard.next_seq >= MAX_JS_SAFE_INT {
            return;
        }
        if guard.last_auth_hint.as_ref() == Some(&clean_hint) {
            return;
        }
        let seq = guard.next_seq;
        let frame = SyncStreamFrame::AuthWaiting {
            operation_id: self.operation_id.clone(),
            seq,
            prompt_hint: clean_hint.clone(),
        };
        if validate_sync_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.last_auth_hint = Some(clean_hint);
            (self.on_frame)(frame);
        }
    }

    pub(super) fn emit_completed(&self, state_version: u64) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let frame = SyncStreamFrame::Completed {
            operation_id: self.operation_id.clone(),
            seq,
            state_version: state_version.max(1),
        };
        if validate_sync_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }

    pub(super) fn emit_failed(&self, error: AppError) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let mut clean_error = error.sanitize();
        if clean_error.message.trim().is_empty() {
            clean_error.message = "Remote sync operation failed".to_string();
        }
        let frame = SyncStreamFrame::Failed {
            operation_id: self.operation_id.clone(),
            seq,
            error: clean_error,
        };
        if validate_sync_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }

    pub(super) fn emit_cancelled(&self) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let frame = SyncStreamFrame::Cancelled {
            operation_id: self.operation_id.clone(),
            seq,
        };
        if validate_sync_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }
}

/// 剥离终端行内 ANSI CSI 转义序列（如 `\x1b[K`），避免干扰同步进度与认证提示匹配
fn strip_sync_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for next_ch in chars.by_ref() {
                if ('@'..='~').contains(&next_ch) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// 大小写不敏感剥离 ASCII 前缀并返回剩余切片
fn strip_sync_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() || !input.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = input.split_at(prefix.len());
    if head.eq_ignore_ascii_case(prefix) {
        Some(tail)
    } else {
        None
    }
}

/// 从同步进度内容区解析合法的 `(0..=100)%`（仅在存在有效 `(r/t)` 计数对时返回百分比，绝不伪造）
fn parse_sync_progress_percent(rest: &str) -> Option<u8> {
    let trimmed = rest.trim_start();
    let open_idx = trimmed.find('(')?;
    let rel_close = trimmed[open_idx + 1..].find(')')?;
    let inside = &trimmed[open_idx + 1..open_idx + 1 + rel_close];
    let (raw_r, raw_t) = inside.split_once('/')?;
    let r = raw_r.trim().parse::<u64>().ok()?;
    let t = raw_t.trim().parse::<u64>().ok()?;
    if t == 0 || r > t {
        return None;
    }

    let before_paren = trimmed[..open_idx].trim();
    if let Some(pct_str) = before_paren.strip_suffix('%') {
        let token = pct_str.trim();
        if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(val) = token.parse::<u8>() {
                if val <= 100 {
                    return Some(val);
                }
            }
        }
        return None;
    }

    if before_paren.is_empty() {
        let computed = r.saturating_mul(100) / t;
        u8::try_from(computed.min(100)).ok()
    } else {
        None
    }
}

/// 判断单行输出是否属于前台交互认证提示或等待确认特征（仅 `ForegroundInteractive` 启用）
fn detect_auth_waiting_prompt(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // 排除明确的失败/拒绝/取消终态行，避免认证失败或拒绝时误发 AuthWaiting
    const EXCLUDE_PATTERNS: &[&str] = &[
        "authentication failed",
        "authorization failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied",
        "host key verification failed",
        "access denied",
        "invalid username",
        "denied",
        "rejected",
        "cancelled",
        "canceled",
        "aborted",
        "failed",
        "fatal:",
        "error:",
    ];
    if EXCLUDE_PATTERNS.iter().any(|p| lower.contains(p)) {
        return None;
    }

    const PROMPT_PATTERNS: &[&str] = &[
        "username for",
        "password for",
        "enter passphrase",
        "passphrase for",
        "confirm user presence",
        "waiting for auth",
        "waiting for credentials",
        "authentication required",
        "please authenticate",
        "touch your",
        "security key",
        "yubikey",
        "fido",
        "device code",
        "two-factor",
        "2fa",
        "one-time",
        "askpass",
        "sign in",
    ];
    if PROMPT_PATTERNS.iter().any(|p| lower.contains(p)) {
        let clean: String = sanitize_diagnostic(trimmed)
            .chars()
            .filter(|ch| !ch.is_control())
            .collect();
        let clean_trimmed = clean.trim();
        if !clean_trimmed.is_empty() {
            return Some(clean_trimmed.to_string());
        }
    }
    None
}

/// 解析单条同步 stderr 行，返回 `(phase, percent, message)`
fn parse_sync_progress_line(line: &str) -> Option<(&'static str, Option<u8>, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = strip_sync_ascii_prefix_ignore_case(trimmed, "remote:")
        .map(str::trim_start)
        .unwrap_or(trimmed);
    if body.is_empty() {
        return None;
    }

    let sanitized_msg = sanitize_diagnostic(trimmed);

    let known_phases: &[(&str, &str)] = &[
        ("enumerating objects:", "Enumerating"),
        ("counting objects:", "Counting"),
        ("compressing objects:", "Compressing"),
        ("receiving objects:", "Receiving"),
        ("resolving deltas:", "Resolving"),
        ("writing objects:", "Writing"),
        ("unpacking objects:", "Unpacking"),
        ("updating files:", "UpdatingFiles"),
        ("checking out files:", "UpdatingFiles"),
        ("checking connectivity:", "Verifying"),
        ("delta compression", "Compressing"),
    ];
    for &(prefix, phase) in known_phases {
        if let Some(rest) = strip_sync_ascii_prefix_ignore_case(body, prefix) {
            let percent = parse_sync_progress_percent(rest);
            return Some((phase, percent, sanitized_msg));
        }
    }

    if let Some(rest) = strip_sync_ascii_prefix_ignore_case(body, "rebasing ") {
        let percent = parse_sync_progress_percent(rest);
        return Some(("Rebasing", percent, sanitized_msg));
    }
    if strip_sync_ascii_prefix_ignore_case(body, "auto-merging ").is_some()
        || strip_sync_ascii_prefix_ignore_case(body, "merging ").is_some()
    {
        return Some(("Merging", None, sanitized_msg));
    }
    if strip_sync_ascii_prefix_ignore_case(body, "from ").is_some() {
        return Some(("Fetching", None, sanitized_msg));
    }
    if strip_sync_ascii_prefix_ignore_case(body, "to ").is_some() {
        return Some(("Pushing", None, sanitized_msg));
    }

    None
}

/// 同步 stderr 增量消费者：按 `\r`/`\n` 分帧解析实时 `Progress` 与前台 `AuthWaiting` 帧，
/// 同时以固定 64 KiB 尾部缓存保留诊断输出（支持检测不带换行的交互式认证提示）。
pub(super) struct SyncStderrIncrementalConsumer {
    pending_bytes: Vec<u8>,
    pub(super) discarding_oversized_line: bool,
    pub(super) diagnostic_tail: BoundedByteTail,
    pub(super) emitter: Arc<SyncFrameEmitter>,
    pub(super) auth_mode: SyncAuthMode,
    pub(super) closed: Arc<AtomicBool>,
}

impl SyncStderrIncrementalConsumer {
    pub(super) fn new(
        emitter: Arc<SyncFrameEmitter>,
        auth_mode: SyncAuthMode,
        closed: Arc<AtomicBool>,
        tail_cap: usize,
    ) -> Self {
        Self {
            pending_bytes: Vec::new(),
            discarding_oversized_line: false,
            diagnostic_tail: BoundedByteTail::new(tail_cap),
            emitter,
            auth_mode,
            closed,
        }
    }

    fn process_segment(&self, raw_segment: &[u8]) {
        if raw_segment.is_empty() || self.closed.load(Ordering::Acquire) {
            return;
        }
        let text = String::from_utf8_lossy(raw_segment);
        let cleaned = strip_sync_ansi_csi(&text);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.auth_mode == SyncAuthMode::ForegroundInteractive {
            if let Some(hint) = detect_auth_waiting_prompt(trimmed) {
                self.emitter.emit_auth_waiting(Some(hint));
                return;
            }
        }
        if let Some((phase, percent, message)) = parse_sync_progress_line(trimmed) {
            self.emitter.emit_progress(phase, percent, Some(message));
        }
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.diagnostic_tail.push_bytes(bytes);

        if self.closed.load(Ordering::Acquire) {
            self.pending_bytes.clear();
            self.discarding_oversized_line = false;
            return;
        }

        let mut offset = 0usize;
        while offset < bytes.len() {
            if self.discarding_oversized_line {
                if let Some(rel_sep) = bytes[offset..]
                    .iter()
                    .position(|&b| b == b'\r' || b == b'\n')
                {
                    offset += rel_sep + 1;
                    self.discarding_oversized_line = false;
                    self.pending_bytes.clear();
                    continue;
                } else {
                    return;
                }
            }

            let slice = &bytes[offset..];
            if let Some(rel_sep) = slice.iter().position(|&b| b == b'\r' || b == b'\n') {
                let seg_part = &slice[..rel_sep];
                if self.pending_bytes.len().saturating_add(seg_part.len())
                    <= MAX_SYNC_UNBROKEN_LINE_BYTES
                {
                    self.pending_bytes.extend_from_slice(seg_part);
                    let ready = std::mem::take(&mut self.pending_bytes);
                    self.process_segment(&ready);
                } else {
                    self.pending_bytes.clear();
                }
                offset += rel_sep + 1;
            } else {
                if self.pending_bytes.len().saturating_add(slice.len())
                    > MAX_SYNC_UNBROKEN_LINE_BYTES
                {
                    self.pending_bytes.clear();
                    self.discarding_oversized_line = true;
                    return;
                }
                self.pending_bytes.extend_from_slice(slice);
                // 前台交互认证提示常不带尾随换行（例如停在 `:` 后等待输入），即时探测并推送 AuthWaiting
                if self.auth_mode == SyncAuthMode::ForegroundInteractive {
                    let preview = String::from_utf8_lossy(&self.pending_bytes);
                    let cleaned = strip_sync_ansi_csi(&preview);
                    if let Some(hint) = detect_auth_waiting_prompt(&cleaned) {
                        self.emitter.emit_auth_waiting(Some(hint));
                    }
                }
                return;
            }
        }
    }

    pub(super) fn finish_and_take_tail(&mut self) -> Vec<u8> {
        if !self.closed.load(Ordering::Acquire)
            && !self.discarding_oversized_line
            && !self.pending_bytes.is_empty()
        {
            let tail = std::mem::take(&mut self.pending_bytes);
            self.process_segment(&tail);
        }
        self.pending_bytes.clear();
        self.discarding_oversized_line = false;
        self.diagnostic_tail.take_bytes()
    }
}

/// 前台交互认证模式下允许从宿主环境继承的安全凭据/SSH 助手 `GIT_*` 白名单变量
/// （其余系统级变量如 `SSH_AUTH_SOCK`、`SSH_ASKPASS`、`GCM_*`、`GPG_TTY`、`DISPLAY` 未被剥离，天然保留）
pub(super) const FOREGROUND_AUTH_PRESERVED_GIT_ENVS: &[&str] = &[
    "GIT_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_CREDENTIAL_HELPER",
    "GIT_ALLOW_PROTOCOL",
];

/// 按 D0 隔离开关计算同步子进程实际生效的认证模式：
/// - D0 隔离模式下强制收敛为 `NonInteractive`（禁止宿主 Askpass/SSH 认证助手）；
/// - 非隔离生产模式 100% 保留请求指定的 `ForegroundInteractive` / `NonInteractive` 策略。
pub(super) fn effective_sync_auth_mode(requested: SyncAuthMode, d0_isolated: bool) -> SyncAuthMode {
    if d0_isolated {
        SyncAuthMode::NonInteractive
    } else {
        requested
    }
}

/// 非交互模式下强制接管、绝不允许外部环境变量绕过的认证拦截键名集合（大小写不敏感匹配）
pub(super) fn is_non_interactive_blocked_auth_env_key(key: &OsStr) -> bool {
    let bytes = key.as_encoded_bytes();
    bytes.eq_ignore_ascii_case(b"GIT_TERMINAL_PROMPT")
        || bytes.eq_ignore_ascii_case(b"GCM_INTERACTIVE")
        || bytes.eq_ignore_ascii_case(b"GIT_ASKPASS")
        || bytes.eq_ignore_ascii_case(b"SSH_ASKPASS")
        || bytes.eq_ignore_ascii_case(b"SSH_ASKPASS_REQUIRE")
        || bytes.eq_ignore_ascii_case(b"GIT_SSH_COMMAND")
}
