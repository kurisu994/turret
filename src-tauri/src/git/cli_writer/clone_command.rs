//! `git clone --progress` 命令参数构造、错误分类与有界 stderr 增量消费。

use super::clone_frames::CloneFrameEmitter;
use super::sync_progress::is_non_interactive_blocked_auth_env_key;
use super::write_support::{
    apply_d0_isolation_auth_env_lockdown, path_for_git_env, prepend_d0_isolation_git_config_args,
};
use super::MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES;
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::ipc::{AppError, CloneProgressStreamAccumulator, SyncAuthMode};
use crate::platform::{AuthMode, PathResolutionMode};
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

/// 构造 `git clone --progress` 命令（强制 `LC_ALL=C`/`LANG=C`，并按 `SyncAuthMode` 与 D0 隔离开关精确配置前后台认证与 Hook 策略）
pub(super) fn build_clone_git_command(
    runner: &ProcessRunner,
    params: &CloneGitCommandParams<'_>,
) -> std::process::Command {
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
        prepend_d0_isolation_git_config_args(
            &args,
            path_for_git_env(&params.staging_dir.join(".turret-d0-disabled-hooks")),
        )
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
    cmd
}

/// 根据 `git clone` stderr 输出区分认证失败、取消、超时与通用 Git CLI 失败（强制脱敏）
pub(super) fn classify_clone_error(
    output: &CommandOutput,
    operation_id: &str,
    termination_detail: Option<&str>,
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
        let is_auth_failure = lower.contains("authentication failed")
            || lower.contains("could not read username")
            || lower.contains("could not read password")
            || lower.contains("terminal prompts disabled")
            || lower.contains("permission denied (publickey")
            || lower.contains("host key verification failed")
            || lower.contains("http basic: access denied")
            || lower.contains("invalid username or password")
            || lower.contains("invalid username or token");
        if is_auth_failure {
            let clean_stderr = output.sanitized_stderr();
            let msg = if clean_stderr.trim().is_empty() {
                "Remote authentication failed during git clone".to_string()
            } else {
                format!(
                    "Remote authentication failed during git clone: {}",
                    clean_stderr.trim()
                )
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
