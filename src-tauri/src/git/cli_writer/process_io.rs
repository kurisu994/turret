//! 子进程流读取与有界排空：行队列、诊断尾部收集及进程树退出守卫。

use super::commit_oid::sanitize_hook_diagnostic;
use crate::env_fix::CommandOutput;
use crate::ipc::AppError;
use crate::platform;
use std::future::Future;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;

pub(super) struct WriteProcessTreeGuard {
    pub(super) tree: Option<platform::ProcessTreeHandle>,
    pub(super) stdout_abort: Option<tokio::task::AbortHandle>,
    pub(super) stderr_abort: Option<tokio::task::AbortHandle>,
    pub(super) extract_abort: Option<tokio::task::AbortHandle>,
    pub(super) forward_abort: Option<tokio::task::AbortHandle>,
    pub(super) sink_closed: Option<Arc<AtomicBool>>,
    pub(super) completed_cleanly: bool,
}

impl Drop for WriteProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(closed) = self.sink_closed.take() {
            closed.store(true, Ordering::SeqCst);
        }
        if self.completed_cleanly {
            return;
        }
        if let Some(handle) = self.extract_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.forward_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.stdout_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_abort.take() {
            handle.abort();
        }
        if let Some(mut tree) = self.tree.take() {
            tree.drop_kill_sync();
        }
    }
}

pub(super) struct StreamDrainOutcome {
    pub(super) timed_out: bool,
}

pub(super) struct LineSinkCommandOutcome {
    pub(super) output: CommandOutput,
    pub(super) forward_timed_out: bool,
    pub(super) dropped_lines: usize,
}

pub(super) fn take_sink_bytes(sink: &Arc<StdMutex<Vec<u8>>>) -> Vec<u8> {
    let mut guard = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

pub(super) fn read_async_stream_into<R: AsyncRead + Unpin>(
    mut reader: R,
    sink: Arc<StdMutex<Vec<u8>>>,
    eof_flag: Arc<AtomicBool>,
    failed_flag: Arc<AtomicBool>,
) -> impl Future<Output = std::io::Result<()>> {
    struct StreamAbortGuard {
        failed_flag: Arc<AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag.store(true, Ordering::Release);
            }
        }
    }

    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, Ordering::Release);
                    break;
                }
                Ok(count) => {
                    let mut sink_guard = sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sink_guard.extend_from_slice(&buf[..count]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard.failed_flag.store(true, Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}

pub(super) fn enqueue_complete_lines_from_sink(
    buf_mutex: &Arc<StdMutex<Vec<u8>>>,
    cursor: &mut usize,
    line_tx: &mpsc::Sender<String>,
    dropped_lines: &AtomicUsize,
) {
    let lines: Vec<String> = {
        let guard = buf_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cursor >= guard.len() {
            return;
        }
        let available = &guard[*cursor..];
        let mut extracted = Vec::new();
        let mut offset = 0usize;
        while let Some(rel_nl) = available[offset..].iter().position(|&b| b == b'\n') {
            let line_slice = &available[offset..offset + rel_nl];
            let trimmed_cr = line_slice.strip_suffix(b"\r").unwrap_or(line_slice);
            extracted.push(sanitize_hook_diagnostic(&String::from_utf8_lossy(
                trimmed_cr,
            )));
            offset += rel_nl + 1;
        }
        *cursor += offset;
        extracted
    };

    for line in lines {
        match line_tx.try_send(line) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                dropped_lines.fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => break,
        }
    }
}

pub(super) fn enqueue_trailing_partial_line_from_sink(
    buf_mutex: &Arc<StdMutex<Vec<u8>>>,
    cursor: &mut usize,
    line_tx: &mpsc::Sender<String>,
    dropped_lines: &AtomicUsize,
) {
    let trailing: Option<String> = {
        let guard = buf_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cursor >= guard.len() {
            None
        } else {
            let available = &guard[*cursor..];
            let trimmed_cr = available.strip_suffix(b"\r").unwrap_or(available);
            *cursor = guard.len();
            Some(sanitize_hook_diagnostic(&String::from_utf8_lossy(
                trimmed_cr,
            )))
        }
    };
    if let Some(line) = trailing {
        if let Err(mpsc::error::TrySendError::Full(_)) = line_tx.try_send(line) {
            dropped_lines.fetch_add(1, Ordering::Relaxed);
        }
    }
}

async fn poll_stream_reader_task(
    task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    deadline: tokio::time::Instant,
    abort_on_timeout: bool,
    is_eof: impl Fn() -> bool,
    mark_failed: impl Fn(),
) -> Result<bool, AppError> {
    let Some(handle) = task.as_mut() else {
        return Ok(false);
    };
    let timed_result = if handle.is_finished() {
        Ok(handle.await)
    } else {
        tokio::time::timeout_at(deadline, handle).await
    };
    match timed_result {
        Ok(joined) => {
            let _ = task.take();
            match joined {
                Ok(Ok(())) => {
                    if !is_eof() {
                        mark_failed();
                        return Err(AppError::io_error(
                            "Process stream reader exited without observing EOF",
                        ));
                    }
                    Ok(false)
                }
                Ok(Err(err)) => {
                    mark_failed();
                    Err(AppError::io_error(format!(
                        "Failed reading process stream: {err}"
                    )))
                }
                Err(join_err) if join_err.is_cancelled() => {
                    if !is_eof() {
                        mark_failed();
                    }
                    if abort_on_timeout {
                        Ok(false)
                    } else {
                        Err(AppError::io_error(
                            "Process stream reader was cancelled before observing EOF",
                        ))
                    }
                }
                Err(join_err) => {
                    if !is_eof() {
                        mark_failed();
                    }
                    Err(AppError::io_error(format!(
                        "Failed joining stream reader: {join_err}"
                    )))
                }
            }
        }
        Err(_) => {
            if abort_on_timeout {
                if let Some(h) = task.take() {
                    h.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(25), h).await;
                }
                if !is_eof() {
                    mark_failed();
                }
            }
            Ok(true)
        }
    }
}

pub(super) async fn drain_streams_bounded(
    stdout_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    stderr_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pipe_monitor: &platform::PipeEofMonitor,
    timeout: Duration,
    abort_on_timeout: bool,
) -> Result<StreamDrainOutcome, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let res_out = poll_stream_reader_task(
        stdout_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stdout_eof(),
        || pipe_monitor.mark_stdout_failed(),
    )
    .await;
    let res_err = poll_stream_reader_task(
        stderr_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stderr_eof(),
        || pipe_monitor.mark_stderr_failed(),
    )
    .await;
    let out_timed_out = res_out?;
    let err_timed_out = res_err?;
    Ok(StreamDrainOutcome {
        timed_out: out_timed_out || err_timed_out,
    })
}
