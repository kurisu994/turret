//! 只读 Git 命令执行与超时终止错误构造。

use super::{
    reap_supervised_child_bounded, spawn_pipe_reader, wait_stream_until_deadline,
    wait_stream_until_deadline_cancellable, PipeStreamKind,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use crate::platform;
use crate::platform::PipeEofMonitor;
use std::time::Duration;
use std::time::Instant;

pub(super) fn build_unified_timeout_error(
    context: &str,
    timeout: Duration,
    stderr: &[u8],
    exit_status: Option<std::process::ExitStatus>,
    outcome: platform::TerminationOutcome,
) -> AppError {
    let stderr_text = String::from_utf8_lossy(stderr).into_owned();
    let trimmed_stderr = stderr_text.trim();
    let stderr_opt = (!trimmed_stderr.is_empty()).then_some(stderr_text.clone());

    match outcome {
        platform::TerminationOutcome::ConfirmedExited => AppError::git_error(
            format!("{context} timed out after {}ms", timeout.as_millis()),
            exit_status.and_then(|s| s.code()),
            stderr_opt,
            None,
            None,
            None,
        ),
        platform::TerminationOutcome::TerminationFailed(detail)
        | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
            let mut msg = format!(
                "{context} timed out after {}ms and process-tree termination was incomplete: {detail}",
                timeout.as_millis()
            );
            if !trimmed_stderr.is_empty() {
                msg.push_str(&format!("; stderr: {trimmed_stderr}"));
            }
            AppError::io_error(msg)
        }
    }
}

/// 统一构造取消结果错误：仅在整棵进程树明确确认退出时返回 `Cancelled`，
/// 若终止失败或进程树退出未确认（如根进程提前退出而孤儿后代仍占用管道），保留真实 `IoError` 诊断绝不掩盖（P1-R6-12）
pub(super) fn build_unified_cancel_error(
    context: &str,
    stderr: &[u8],
    outcome: platform::TerminationOutcome,
) -> AppError {
    let stderr_text = String::from_utf8_lossy(stderr);
    let trimmed_stderr = stderr_text.trim();
    match outcome {
        platform::TerminationOutcome::ConfirmedExited => {
            AppError::cancelled(None, format!("{context} cancelled"), None, None)
        }
        platform::TerminationOutcome::TerminationFailed(detail)
        | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
            let mut msg = format!(
                "{context} cancelled and process-tree termination was incomplete: {detail}"
            );
            if !trimmed_stderr.is_empty() {
                msg.push_str(&format!("; stderr: {trimmed_stderr}"));
            }
            AppError::io_error(msg)
        }
    }
}

/// 在同步或 Tokio 上下文中安全执行只读子进程：统一 `overall_deadline` 贯穿根进程等待、双流排空、整树终止与有界回收
#[allow(dead_code)]
pub(super) fn run_std_command_with_timeout(
    cmd: std::process::Command,
    timeout: Duration,
    context: &str,
) -> Result<std::process::Output, AppError> {
    run_std_command_with_timeout_cancellable(cmd, timeout, None, context)
}

/// 在同步或 Tokio 上下文中可取消地安全执行只读子进程：
/// 响应取消信号立即终止整棵进程树、有界回收并优先返回 `AppErrorCode::Cancelled`（P1-R5-07）
pub(crate) fn run_std_command_with_timeout_cancellable(
    cmd: std::process::Command,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
    context: &str,
) -> Result<std::process::Output, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("{context} cancelled"),
            None,
            None,
        ));
    }
    let overall_deadline = Instant::now() + timeout;
    let (mut child, mut tree) = platform::spawn_supervised_std(cmd)
        .map_err(|err| AppError::io_error(format!("Failed to execute {context}: {err}")))?;

    let stdout_file = child.take_stdout();
    let stderr_file = child.take_stderr();
    let pipe_monitor = PipeEofMonitor::new(stdout_file.is_some(), stderr_file.is_some());
    let stdout_collector = stdout_file
        .map(|file| spawn_pipe_reader(file, pipe_monitor.clone(), PipeStreamKind::Stdout));
    let stderr_collector = stderr_file
        .map(|file| spawn_pipe_reader(file, pipe_monitor.clone(), PipeStreamKind::Stderr));
    tree.set_pipe_eof_monitor(pipe_monitor);

    let mut poll_sleep = Duration::from_millis(1);
    let mut timed_out = false;
    let mut cancelled = false;
    let mut exit_status: Option<std::process::ExitStatus> = None;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            cancelled = true;
            break;
        }
        let pre_reap_bound = platform::ProcessTreeHandle::sample_pre_reap_bound();
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap_bound);
                break;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= overall_deadline {
                    timed_out = true;
                    break;
                }
                let remaining = overall_deadline.saturating_duration_since(now);
                std::thread::sleep(poll_sleep.min(remaining));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
            }
            Err(err) => {
                if exit_status.is_none() {
                    let retry_pre_reap = platform::ProcessTreeHandle::sample_pre_reap_bound();
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                        tree.record_root_exited_early_with_bound(retry_pre_reap);
                    }
                }
                let root_exited_early = exit_status.is_some();
                let outcome = tree.terminate_tree_sync(
                    root_exited_early,
                    Duration::from_millis(200),
                    Duration::from_millis(500),
                    || {
                        if exit_status.is_none() {
                            if let Ok(Some(status)) = child.try_wait() {
                                exit_status = Some(status);
                            }
                        }
                    },
                );
                if exit_status.is_none() {
                    let _ = child.kill();
                }
                reap_supervised_child_bounded(
                    &mut child,
                    &mut exit_status,
                    Duration::from_millis(200),
                );
                let stderr_bytes = stderr_collector
                    .as_ref()
                    .map(|c| {
                        wait_stream_until_deadline(c, Instant::now() + Duration::from_millis(100)).1
                    })
                    .unwrap_or_default();
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Err(build_unified_cancel_error(context, &stderr_bytes, outcome));
                }
                let mut msg = format!("Failed waiting for {context}: {err}");
                if !outcome.is_confirmed_exited() {
                    msg.push_str(&format!("; process-tree cleanup: {outcome:?}"));
                }
                let stderr_trimmed = String::from_utf8_lossy(&stderr_bytes);
                if !stderr_trimmed.trim().is_empty() {
                    msg.push_str(&format!("; stderr: {}", stderr_trimmed.trim()));
                }
                return Err(AppError::io_error(msg));
            }
        }
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut stdout_read_err: Option<String> = None;
    let mut stderr_read_err: Option<String> = None;

    if !timed_out && !cancelled {
        if let Some(ref c) = stdout_collector {
            let (done, bytes, read_err) =
                wait_stream_until_deadline_cancellable(c, overall_deadline, cancel);
            stdout = bytes;
            stdout_read_err = read_err;
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                cancelled = true;
            } else if !done {
                timed_out = true;
            }
        }
        if !cancelled && !timed_out {
            if let Some(ref c) = stderr_collector {
                let (done, bytes, read_err) =
                    wait_stream_until_deadline_cancellable(c, overall_deadline, cancel);
                stderr = bytes;
                stderr_read_err = read_err;
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    cancelled = true;
                } else if !done {
                    timed_out = true;
                }
            }
        }
    }

    if cancelled || timed_out {
        if exit_status.is_none() {
            let pre_reap_bound = platform::ProcessTreeHandle::sample_pre_reap_bound();
            if let Ok(Some(status)) = child.try_wait() {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap_bound);
            }
        }
        let root_exited_early = exit_status.is_some();
        let mut outcome = tree.terminate_tree_sync(
            root_exited_early,
            Duration::from_millis(200),
            Duration::from_millis(500),
            || {
                if exit_status.is_none() {
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                    }
                }
            },
        );
        if exit_status.is_none() {
            let _ = child.kill();
        }
        reap_supervised_child_bounded(&mut child, &mut exit_status, Duration::from_millis(200));

        let drain_budget = if outcome.is_confirmed_exited() {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(30)
        };
        if let Some(ref c) = stderr_collector {
            let (_, bytes, read_err) = wait_stream_until_deadline(c, Instant::now() + drain_budget);
            stderr = bytes;
            if stderr_read_err.is_none() {
                stderr_read_err = read_err;
            }
        }
        if stdout_read_err.is_none() {
            stdout_read_err = stdout_collector
                .as_ref()
                .and_then(|c| wait_stream_until_deadline(c, Instant::now()).2);
        }

        let pipe_failed = tree.pipe_eof_monitor().has_read_failure();
        if pipe_failed || stdout_read_err.is_some() || stderr_read_err.is_some() {
            let mut details = Vec::new();
            if let Some(err) = stdout_read_err {
                details.push(format!("stdout: {err}"));
            }
            if let Some(err) = stderr_read_err {
                details.push(format!("stderr: {err}"));
            }
            if details.is_empty() {
                details.push("pipe read failure prevented verifying pipe EOF".to_string());
            }
            let read_detail = details.join("; ");
            outcome = match outcome {
                platform::TerminationOutcome::ConfirmedExited => {
                    platform::TerminationOutcome::ExitUnconfirmed(format!(
                        "pipe read failure prevented verifying pipe EOF ({read_detail})"
                    ))
                }
                platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                    platform::TerminationOutcome::ExitUnconfirmed(format!(
                        "{detail}; pipe read error: {read_detail}"
                    ))
                }
                platform::TerminationOutcome::TerminationFailed(detail) => {
                    platform::TerminationOutcome::TerminationFailed(format!(
                        "{detail}; pipe read error: {read_detail}"
                    ))
                }
            };
        }

        // P1-R6-12：仅在整棵进程树确认完全退出时返回 Cancelled；终止失败或退出未确认一律保留 IoError 诊断
        if cancelled || cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(build_unified_cancel_error(context, &stderr, outcome));
        }

        return Err(build_unified_timeout_error(
            context,
            timeout,
            &stderr,
            exit_status,
            outcome,
        ));
    }

    if stdout_read_err.is_some()
        || stderr_read_err.is_some()
        || tree.pipe_eof_monitor().has_read_failure()
    {
        if exit_status.is_none() {
            let pre_reap_bound = platform::ProcessTreeHandle::sample_pre_reap_bound();
            if let Ok(Some(status)) = child.try_wait() {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap_bound);
            }
        }
        let root_exited_early = exit_status.is_some();
        let cleanup_outcome = tree.terminate_tree_sync(
            root_exited_early,
            Duration::from_millis(200),
            Duration::from_millis(500),
            || {
                if exit_status.is_none() {
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                    }
                }
            },
        );
        if exit_status.is_none() {
            let _ = child.kill();
        }
        reap_supervised_child_bounded(&mut child, &mut exit_status, Duration::from_millis(200));

        let mut msg = match (stdout_read_err, stderr_read_err) {
            (Some(out_err), Some(err_err)) => {
                format!("Failed reading {context} stdout ({out_err}) and stderr ({err_err})")
            }
            (Some(out_err), None) => format!("Failed reading {context} stdout: {out_err}"),
            (None, Some(err_err)) => format!("Failed reading {context} stderr: {err_err}"),
            (None, None) => {
                format!("Failed reading {context} output pipe before observing EOF")
            }
        };
        if !cleanup_outcome.is_confirmed_exited() {
            msg.push_str(&format!("; process-tree cleanup: {cleanup_outcome:?}"));
        }
        return Err(AppError::io_error(msg));
    }

    let status = exit_status.ok_or_else(|| {
        AppError::internal_error(format!("{context} finished without exit status"))
    })?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}
