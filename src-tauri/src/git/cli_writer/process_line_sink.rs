//! 带逐行输出回调的 Git 子进程执行与有界排空超时处理。

use super::commit_oid::sanitize_hook_diagnostic;
use super::process_io::{
    drain_streams_bounded, enqueue_complete_lines_from_sink,
    enqueue_trailing_partial_line_from_sink, take_sink_bytes, LineSinkCommandOutcome,
    StreamDrainOutcome, WriteProcessTreeGuard,
};
use super::{
    HookOutputSink, FORWARD_ABORT_RECLAIM_TIMEOUT, HOOK_LINE_QUEUE_CAPACITY,
    HOOK_STREAM_POLL_INTERVAL, PIPE_DRAIN_TIMEOUT, POST_KILL_CONFIRM_TIMEOUT, PROCESS_TERM_GRACE,
};
use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::PlatformTarget;
use std::ffi::OsStr;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

/// 在全平台受监管子进程边界内执行命令，并通过有界队列实时按行向 `hook_sink` 转发脱敏后的 stdout/stderr 输出
pub(super) async fn run_command_with_line_sink(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    hook_sink: HookOutputSink,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<LineSinkCommandOutcome, AppError> {
    run_command_with_line_sink_with_drain_timeout(
        env_state,
        cmd,
        hook_sink,
        cancel,
        timeout,
        PIPE_DRAIN_TIMEOUT,
    )
    .await
}

pub(super) async fn run_command_with_line_sink_with_drain_timeout(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    hook_sink: HookOutputSink,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
    forward_drain_timeout: Duration,
) -> Result<LineSinkCommandOutcome, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(LineSinkCommandOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            forward_timed_out: false,
            dropped_lines: 0,
        });
    }

    let program_label = cmd.get_program().to_string_lossy().into_owned();
    env_state.ensure_git_isolation_ready_for_command(&cmd)?;
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    let is_windows = platform::current_platform() == PlatformTarget::Windows;
    let has_explicit_path = cmd.get_envs().any(|(k, _)| {
        if is_windows {
            k.as_encoded_bytes().eq_ignore_ascii_case(b"PATH")
        } else {
            k == OsStr::new("PATH")
        }
    });
    if !has_explicit_path {
        cmd.env("PATH", env_state.merged_path_env());
    }

    let (mut child, mut tree) = platform::spawn_supervised_async(cmd).map_err(|err| {
        AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
    })?;

    let stdout_sink = Arc::new(StdMutex::new(Vec::new()));
    let stderr_sink = Arc::new(StdMutex::new(Vec::new()));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let mut stdout_task = child.spawn_stdout_reader(Arc::clone(&stdout_sink), pipe_monitor.clone());
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }
    let mut stderr_task = child.spawn_stderr_reader(Arc::clone(&stderr_sink), pipe_monitor.clone());
    if stderr_task.is_none() {
        pipe_monitor.mark_stderr_eof();
    }
    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let (line_tx, mut line_rx) = mpsc::channel::<String>(HOOK_LINE_QUEUE_CAPACITY);
    let sink_closed = Arc::new(AtomicBool::new(false));
    let dropped_lines = Arc::new(AtomicUsize::new(0));
    let extract_stop = Arc::new(AtomicBool::new(false));
    let extract_notify = Arc::new(Notify::new());

    let mut consumer_task = {
        let closed = Arc::clone(&sink_closed);
        Some(tokio::spawn(async move {
            while let Some(line) = line_rx.recv().await {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                // 纵深防御：转发至外部 Hook 回调前统一二次经过凭据脱敏边界，杜绝原始行泄漏
                let clean_line = sanitize_hook_diagnostic(&line);
                hook_sink(&clean_line);
                if closed.load(Ordering::Acquire) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }))
    };

    let mut extract_task = {
        let out_buf = Arc::clone(&stdout_sink);
        let err_buf = Arc::clone(&stderr_sink);
        let stop = Arc::clone(&extract_stop);
        let notify = Arc::clone(&extract_notify);
        let closed = Arc::clone(&sink_closed);
        let dropped = Arc::clone(&dropped_lines);
        Some(tokio::spawn(async move {
            let mut stdout_cursor = 0usize;
            let mut stderr_cursor = 0usize;
            loop {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                enqueue_complete_lines_from_sink(&out_buf, &mut stdout_cursor, &line_tx, &dropped);
                enqueue_complete_lines_from_sink(&err_buf, &mut stderr_cursor, &line_tx, &dropped);

                let notified = notify.notified();
                let mut pinned = std::pin::pin!(notified);
                pinned.as_mut().enable();

                if stop.load(Ordering::Acquire) {
                    if !closed.load(Ordering::Acquire) {
                        enqueue_complete_lines_from_sink(
                            &out_buf,
                            &mut stdout_cursor,
                            &line_tx,
                            &dropped,
                        );
                        enqueue_complete_lines_from_sink(
                            &err_buf,
                            &mut stderr_cursor,
                            &line_tx,
                            &dropped,
                        );
                        enqueue_trailing_partial_line_from_sink(
                            &out_buf,
                            &mut stdout_cursor,
                            &line_tx,
                            &dropped,
                        );
                        enqueue_trailing_partial_line_from_sink(
                            &err_buf,
                            &mut stderr_cursor,
                            &line_tx,
                            &dropped,
                        );
                    }
                    break;
                }

                let _ = tokio::time::timeout(HOOK_STREAM_POLL_INTERVAL, pinned).await;
            }
            drop(line_tx);
        }))
    };

    let mut guard = WriteProcessTreeGuard {
        tree: Some(tree),
        stdout_abort: stdout_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        stderr_abort: stderr_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        extract_abort: extract_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        forward_abort: consumer_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        sink_closed: Some(Arc::clone(&sink_closed)),
        completed_cleanly: false,
    };

    let deadline = timeout.map(|dur| tokio::time::Instant::now() + dur);
    let mut cancelled = false;
    let mut timed_out = false;
    let mut stream_drain_timed_out = false;
    let mut status_opt: Option<std::process::ExitStatus> = None;

    let wait_outcome = {
        let mut cancel_fut = std::pin::pin!(async {
            match cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut timeout_fut = std::pin::pin!(async {
            match deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut wait_fut = std::pin::pin!(child.wait());

        std::future::poll_fn(|cx| {
            if cancel_fut.as_mut().poll(cx).is_ready() {
                cancelled = true;
                return std::task::Poll::Ready(None);
            }
            if timeout_fut.as_mut().poll(cx).is_ready() {
                timed_out = true;
                return std::task::Poll::Ready(None);
            }
            if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                return std::task::Poll::Ready(Some(res));
            }
            std::task::Poll::Pending
        })
        .await
    };

    if let Some(res) = wait_outcome {
        let status = res.map_err(|err| {
            AppError::io_error(format!(
                "Failed waiting for process '{program_label}': {err}"
            ))
        })?;
        status_opt = Some(status);

        let drain_res = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(dl).await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut drain_fut = std::pin::pin!(drain_streams_bounded(
                &mut stdout_task,
                &mut stderr_task,
                &pipe_monitor,
                PIPE_DRAIN_TIMEOUT,
                false,
            ));

            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    cancelled = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    timed_out = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                drain_fut.as_mut().poll(cx)
            })
            .await
        };
        let drain_outcome = drain_res?;
        if drain_outcome.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    if cancelled || timed_out || stream_drain_timed_out {
        if status_opt.is_none() {
            if let Ok(Some(exit_status)) = child.try_wait() {
                status_opt = Some(exit_status);
            }
        }
        let root_exited_early = status_opt.is_some();
        let term_outcome = if let Some(tree) = guard.tree.as_mut() {
            tree.terminate_tree_async(
                root_exited_early,
                PROCESS_TERM_GRACE,
                POST_KILL_CONFIRM_TIMEOUT,
                || {
                    if status_opt.is_none() {
                        if let Ok(Some(exit_status)) = child.try_wait() {
                            status_opt = Some(exit_status);
                        }
                    }
                },
            )
            .await
        } else {
            platform::TerminationOutcome::ConfirmedExited
        };

        match term_outcome {
            platform::TerminationOutcome::ConfirmedExited => {}
            platform::TerminationOutcome::TerminationFailed(detail)
            | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                let _ = child.start_kill();
                if status_opt.is_none() {
                    let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
                }
                if let Some(handle) = stdout_task.take() {
                    handle.abort();
                    if !pipe_monitor.is_stdout_eof() {
                        pipe_monitor.mark_stdout_failed();
                    }
                }
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                    if !pipe_monitor.is_stderr_eof() {
                        pipe_monitor.mark_stderr_failed();
                    }
                }
                sink_closed.store(true, Ordering::SeqCst);
                extract_stop.store(true, Ordering::Release);
                extract_notify.notify_one();
                if let Some(handle) = extract_task.take() {
                    handle.abort();
                    let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
                }
                if let Some(handle) = consumer_task.take() {
                    handle.abort();
                    let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
                }
                guard.completed_cleanly = true;
                return Err(AppError::io_error(format!(
                    "Failed to terminate process tree for '{program_label}': {detail}"
                )));
            }
        }

        if status_opt.is_none() {
            if let Ok(Ok(status)) =
                tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, child.wait()).await
            {
                status_opt = Some(status);
            }
        }
        let post_drain = drain_streams_bounded(
            &mut stdout_task,
            &mut stderr_task,
            &pipe_monitor,
            PIPE_DRAIN_TIMEOUT,
            true,
        )
        .await?;
        if post_drain.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    // 排流完毕后通知提取任务完成末行刷新并关闭有界队列，超时后必须显式 abort 并回收句柄、永久关闭回调入口
    extract_stop.store(true, Ordering::Release);
    extract_notify.notify_one();

    let mut forward_timed_out = false;
    if let Some(mut handle) = extract_task.take() {
        if tokio::time::timeout(forward_drain_timeout, &mut handle)
            .await
            .is_err()
        {
            forward_timed_out = true;
            sink_closed.store(true, Ordering::SeqCst);
            handle.abort();
            let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
        }
    }

    if let Some(mut handle) = consumer_task.take() {
        if forward_timed_out {
            sink_closed.store(true, Ordering::SeqCst);
            handle.abort();
            let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
        } else if tokio::time::timeout(forward_drain_timeout, &mut handle)
            .await
            .is_err()
        {
            forward_timed_out = true;
            sink_closed.store(true, Ordering::SeqCst);
            handle.abort();
            let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
        }
    }

    // 终态返回前永久关闭回调入口，杜绝终态后的迟到回调
    sink_closed.store(true, Ordering::SeqCst);

    if pipe_monitor.has_read_failure() {
        guard.completed_cleanly = true;
        return Err(AppError::io_error(format!(
            "Pipe read failure prevented verifying EOF for '{program_label}' (stdout_failed={}, stderr_failed={})",
            pipe_monitor.is_stdout_failed(),
            pipe_monitor.is_stderr_failed()
        )));
    }

    guard.completed_cleanly = true;

    let stdout_bytes = take_sink_bytes(&stdout_sink);
    let stderr_bytes = take_sink_bytes(&stderr_sink);
    let success = !cancelled
        && !timed_out
        && !stream_drain_timed_out
        && status_opt.is_some_and(|s| s.success());

    Ok(LineSinkCommandOutcome {
        output: CommandOutput {
            status_code: status_opt.and_then(|s| s.code()),
            success,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            cancelled,
            timed_out,
            stream_drain_timed_out,
        },
        forward_timed_out,
        dropped_lines: dropped_lines.load(Ordering::Relaxed),
    })
}

// ============================================================================
// M1.1（11A.3）：仓库初始化（init_repo）、流式克隆（clone_repo）与整树取消清理（cancel_clone）
// ============================================================================
