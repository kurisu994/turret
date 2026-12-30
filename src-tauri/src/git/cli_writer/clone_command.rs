//! `git clone --progress` 命令参数构造、错误分类与有界 stderr 增量消费。

use super::clone_frames::CloneFrameEmitter;
use super::sync_progress::is_non_interactive_blocked_auth_env_key;
use super::write_support::{
    apply_d0_isolation_auth_env_lockdown, path_for_git_env, prepend_d0_isolation_git_config_args,
};
use super::MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES;
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::ipc::{AppError, CloneProgressStreamAccumulator, SyncAuthMode};
use crate::platform::{self, AuthMode, PathResolutionMode};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// `git clone --progress` 命令构造参数集合
pub(super) struct CloneGitCommandParams<'a> {
    pub(super) remote_url: &'a str,
    pub(super) branch: Option<&'a str>,
    pub(super) auth_mode: SyncAuthMode,
    pub(super) staging_dir: &'a Path,
    pub(super) clone_work_dir: &'a Path,
    pub(super) extra_clone_args: &'a [OsString],
    pub(super) extra_envs: &'a [(OsString, OsString)],
}

/// 构造 `git clone --progress` 命令（强制 `LC_ALL=C`/`LANG=C`，并按 `SyncAuthMode` 与 D0 隔离开关精确配置前后台认证与 Hook 策略，P0-R8-04 / P0-R8-05）
pub(super) fn build_clone_git_command(
    runner: &ProcessRunner,
    params: &CloneGitCommandParams<'_>,
) -> Result<std::process::Command, AppError> {
    runner.ensure_git_isolation_ready_with_extra(params.extra_envs)?;
    let d0_isolated = runner.is_d0_isolated();
    let platform_auth = if d0_isolated {
        AuthMode::BackgroundNonInteractive
    } else {
        match params.auth_mode {
            SyncAuthMode::ForegroundInteractive => AuthMode::ForegroundInteractive,
            SyncAuthMode::NonInteractive => AuthMode::BackgroundNonInteractive,
        }
    };

    let mut args = vec![
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("clone"),
        OsString::from("--progress"),
    ];
    if let Some(branch_name) = params.branch {
        args.push(OsString::from("--branch"));
        args.push(OsString::from(branch_name));
    }
    for extra in params.extra_clone_args {
        args.push(extra.clone());
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(params.remote_url));
    args.push(path_for_git_env(params.clone_work_dir));

    let final_args = if d0_isolated {
        let empty_hooks_dir = platform::ensure_verified_empty_hooks_dir().map_err(|err| {
            AppError::io_error(format!(
                "创建或核验 D0 Clone 禁用外部 Hook 的隔离空目录失败: {err}"
            ))
        })?;
        prepend_d0_isolation_git_config_args(&args, path_for_git_env(&empty_hooks_dir))
    } else {
        args
    };

    let arg_refs: Vec<&OsStr> = final_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(params.staging_dir),
        platform_auth,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("LC_ALL", "C").env("LANG", "C");
    for (key, val) in params.extra_envs {
        if d0_isolated && is_non_interactive_blocked_auth_env_key(key) {
            continue;
        }
        cmd.env(key, val);
    }
    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }
    Ok(cmd)
}

/// 判断脱敏前的 Git stderr 是否包含明确凭据被拒绝、主机密钥校验失败等真实认证失败诊断（基线分类，优先于前台无终端指引）
fn is_explicit_credential_rejected_diagnostic(lower: &str) -> bool {
    lower.contains("authentication failed")
        || lower.contains("permission denied (publickey")
        || lower.contains("host key verification failed")
        || lower.contains("http basic: access denied")
        || lower.contains("invalid username or password")
        || lower.contains("invalid username or token")
}

/// 判断脱敏前的 Git stderr 是否命中基线的无交互提示认证诊断（非交互与前台模式均归类为 `AuthFailed`）
fn is_baseline_unpromptable_auth_diagnostic(lower: &str) -> bool {
    lower.contains("terminal prompts disabled")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
}

/// 判断脱敏前的 Git stderr 是否命中仅在有效前台交互模式下扩展的无终端/无 Askpass 诊断；
/// 非交互模式下独立的 `could not open /dev/tty`、`unable to read askpass response` 等必须保留基线的 `GitCliFailed`，
/// 避免错误扩大 `AuthFailed` 分类并改动 `retryable` / `details.exitCode`。
fn is_foreground_extra_unpromptable_auth_diagnostic(lower: &str) -> bool {
    lower.contains("could not open /dev/tty")
        || lower.contains("unable to read askpass response")
        || (lower.contains("no such device or address")
            && (lower.contains("/dev/tty")
                || lower.contains("askpass")
                || lower.contains("username")
                || lower.contains("password")))
}

/// 根据 `git clone` stderr 输出区分认证失败、取消、超时与通用 Git CLI 失败（强制脱敏，默认按非前台模式分类以保持既有调用兼容）
#[cfg(test)]
pub(super) fn classify_clone_error(
    output: &CommandOutput,
    operation_id: &str,
    termination_detail: Option<&str>,
) -> AppError {
    classify_clone_error_for_mode(output, operation_id, termination_detail, false)
}

/// 根据 `git clone` stderr 输出与实际生效认证模式分类错误（强制脱敏）：
/// - 非交互模式与 D0 隔离模式严格保持基线分类：仅命中明确凭据拒绝或基线无提示诊断时归类为 `AuthFailed`；
/// - 仅在非隔离的有效前台交互模式下，才扩展无 tty / 未配置系统 Askpass 诊断匹配并输出可操作中文指引；
/// - 若前台混合诊断同时包含明确凭据被拒绝（如 `Authentication failed`）与无 Askpass/终端提示，
///   明确认证失败优先，严禁以「缺少 Askpass」指引掩盖真实凭据拒绝。
pub(super) fn classify_clone_error_for_mode(
    output: &CommandOutput,
    operation_id: &str,
    termination_detail: Option<&str>,
    effective_foreground_interactive: bool,
) -> AppError {
    if let Some(detail) = termination_detail {
        let mut err = AppError::io_error(format!(
            "Failed to confirm git clone process tree exit: {detail}"
        ));
        err.operation_id = Some(operation_id.to_string());
        return err;
    }
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            "git clone cancelled",
            None,
            None,
        );
    }
    if !output.timed_out {
        let raw_stderr = output.stderr_lossy();
        let lower = raw_stderr.to_ascii_lowercase();
        let explicit_cred_rejected = is_explicit_credential_rejected_diagnostic(&lower);
        let baseline_unpromptable = is_baseline_unpromptable_auth_diagnostic(&lower);
        let foreground_extra_unpromptable = effective_foreground_interactive
            && is_foreground_extra_unpromptable_auth_diagnostic(&lower);
        let is_auth_failure =
            explicit_cred_rejected || baseline_unpromptable || foreground_extra_unpromptable;
        if is_auth_failure {
            let clean_stderr = output.sanitized_stderr();
            let trimmed_stderr = clean_stderr.trim();
            let should_show_foreground_guidance = effective_foreground_interactive
                && !explicit_cred_rejected
                && (baseline_unpromptable || foreground_extra_unpromptable);
            let msg = if should_show_foreground_guidance {
                let guidance = "当前克隆需要远端认证，但图形界面无交互终端且未检测到可用的系统 Askpass 或已保存凭据，无法读取用户名或密码。请配置系统 Askpass / Git Credential Helper（如 macOS 钥匙串或 Git Credential Manager），或在终端提前保存该远端凭据后再试。";
                if trimmed_stderr.is_empty() {
                    guidance.to_string()
                } else {
                    format!("{guidance}\n原始诊断（已脱敏）：{trimmed_stderr}")
                }
            } else if trimmed_stderr.is_empty() {
                "Remote authentication failed during git clone".to_string()
            } else {
                format!("Remote authentication failed during git clone: {trimmed_stderr}")
            };
            let mut err = AppError::auth_failed(msg, Some(clean_stderr));
            err.operation_id = Some(operation_id.to_string());
            return err;
        }
    }
    output.to_git_error("git clone failed", Some(operation_id.to_string()))
}

// ----------------------------------------------------------------------------
// Clone stderr 增量消费与有界诊断尾部（P2-08）及进程树三态退出确认（P0-04）
// ----------------------------------------------------------------------------

/// 固定容量有界字节尾部缓冲（超出上限立即淘汰最旧字节，保持严格 O(1) 内存占用）
#[derive(Debug, Clone)]
pub(super) struct BoundedByteTail {
    cap: usize,
    buf: VecDeque<u8>,
    #[allow(dead_code)]
    pub(super) total_bytes_seen: u64,
    #[allow(dead_code)]
    truncated: bool,
}

impl BoundedByteTail {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: VecDeque::with_capacity(cap.min(4096)),
            total_bytes_seen: 0,
            truncated: false,
        }
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total_bytes_seen = self.total_bytes_seen.saturating_add(bytes.len() as u64);
        if self.cap == 0 {
            self.truncated = true;
            return;
        }
        if bytes.len() >= self.cap {
            self.buf.clear();
            let start = bytes.len() - self.cap;
            self.buf.extend(&bytes[start..]);
            self.truncated = true;
            return;
        }
        let needed = self.buf.len().saturating_add(bytes.len());
        if needed > self.cap {
            let drop_count = needed - self.cap;
            self.buf.drain(..drop_count);
            self.truncated = true;
        }
        self.buf.extend(bytes);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.buf.len()
    }

    #[cfg(test)]
    pub(super) fn total_bytes_seen(&self) -> u64 {
        self.total_bytes_seen
    }

    #[cfg(test)]
    pub(super) fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub(super) fn take_bytes(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.buf.len());
        let (a, b) = self.buf.as_slices();
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        self.buf.clear();
        out
    }
}

/// 克隆 stderr 增量消费者：每次分片即时驱动 `CloneProgressStreamAccumulator` 解析并释放已消费字节，
/// 仅保留受控长度的未完成行分片与 64 KiB 有界诊断尾部，彻底消除长克隆无限内存增长。
pub(super) struct CloneStderrIncrementalConsumer {
    acc: CloneProgressStreamAccumulator,
    unbroken_line_bytes: usize,
    pub(super) discarding_oversized_line: bool,
    pub(super) diagnostic_tail: BoundedByteTail,
    pub(super) emitter: Arc<CloneFrameEmitter>,
    pub(super) closed: Arc<AtomicBool>,
}

impl CloneStderrIncrementalConsumer {
    pub(super) fn new(
        emitter: Arc<CloneFrameEmitter>,
        closed: Arc<AtomicBool>,
        tail_cap: usize,
    ) -> Self {
        Self {
            acc: CloneProgressStreamAccumulator::new(),
            unbroken_line_bytes: 0,
            discarding_oversized_line: false,
            diagnostic_tail: BoundedByteTail::new(tail_cap),
            emitter,
            closed,
        }
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.diagnostic_tail.push_bytes(bytes);

        if self.closed.load(Ordering::Acquire) {
            self.acc = CloneProgressStreamAccumulator::new();
            self.unbroken_line_bytes = 0;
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
                    self.unbroken_line_bytes = 0;
                    continue;
                } else {
                    break;
                }
            }

            let slice = &bytes[offset..];
            if let Some(last_sep) = slice.iter().rposition(|&b| b == b'\r' || b == b'\n') {
                let trailing_after_sep = slice.len() - (last_sep + 1);
                if trailing_after_sep > MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES {
                    let ready = &slice[..=last_sep];
                    for parsed in self.acc.push_bytes(ready) {
                        if self.closed.load(Ordering::Acquire) {
                            return;
                        }
                        self.emitter.emit_progress(
                            parsed.phase,
                            parsed.percent,
                            parsed.received,
                            parsed.total,
                            parsed.message,
                        );
                    }
                    self.acc = CloneProgressStreamAccumulator::new();
                    self.unbroken_line_bytes = 0;
                    self.discarding_oversized_line = true;
                    break;
                }
                for parsed in self.acc.push_bytes(slice) {
                    if self.closed.load(Ordering::Acquire) {
                        return;
                    }
                    self.emitter.emit_progress(
                        parsed.phase,
                        parsed.percent,
                        parsed.received,
                        parsed.total,
                        parsed.message,
                    );
                }
                self.unbroken_line_bytes = trailing_after_sep;
                break;
            } else {
                let next_unbroken = self.unbroken_line_bytes.saturating_add(slice.len());
                if next_unbroken > MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES {
                    self.acc = CloneProgressStreamAccumulator::new();
                    self.unbroken_line_bytes = 0;
                    self.discarding_oversized_line = true;
                    break;
                }
                for parsed in self.acc.push_bytes(slice) {
                    if self.closed.load(Ordering::Acquire) {
                        return;
                    }
                    self.emitter.emit_progress(
                        parsed.phase,
                        parsed.percent,
                        parsed.received,
                        parsed.total,
                        parsed.message,
                    );
                }
                self.unbroken_line_bytes = next_unbroken;
                break;
            }
        }
    }

    pub(super) fn finish_and_take_tail(&mut self) -> Vec<u8> {
        if !self.closed.load(Ordering::Acquire) && !self.discarding_oversized_line {
            for parsed in self.acc.finish() {
                if self.closed.load(Ordering::Acquire) {
                    break;
                }
                self.emitter.emit_progress(
                    parsed.phase,
                    parsed.percent,
                    parsed.received,
                    parsed.total,
                    parsed.message,
                );
            }
        }
        self.acc = CloneProgressStreamAccumulator::new();
        self.unbroken_line_bytes = 0;
        self.discarding_oversized_line = false;
        self.diagnostic_tail.take_bytes()
    }
}
