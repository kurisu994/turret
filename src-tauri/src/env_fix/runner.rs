use super::*;

/// 绑定 `EnvFixState` 的跨平台异步进程执行器，统一注入 `PATH`、可选隔离环境变量、进程组与整树取消策略
#[derive(Debug, Clone)]
pub struct ProcessRunner {
    pub(super) env_state: EnvFixState,
    pub(super) extra_envs: Vec<(OsString, OsString)>,
}

pub(super) fn is_protected_runner_env_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_DIR"
            | "GIT_WORK_TREE"
            | "GIT_COMMON_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_OBJECT_DIRECTORY"
            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | "GIT_OPTIONAL_LOCKS"
    )
}

pub(super) fn is_runner_non_interactive_blocked_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_TERMINAL_PROMPT"
            | "GCM_INTERACTIVE"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "SSH_ASKPASS_REQUIRE"
    )
}

pub(super) struct ProcessTreeGuard {
    pub(super) tree: Option<platform::ProcessTreeHandle>,
    pub(super) stdout_abort: Option<tokio::task::AbortHandle>,
    pub(super) stderr_abort: Option<tokio::task::AbortHandle>,
    pub(super) completed_cleanly: bool,
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if self.completed_cleanly {
            return;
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

pub(super) struct DrainOutcome {
    pub(super) timed_out: bool,
}

pub(super) struct SupervisedRunParts {
    pub(super) program_label: String,
    pub(super) child: platform::SupervisedAsyncChild,
    pub(super) tree: platform::ProcessTreeHandle,
    pub(super) stdout_sink: Arc<std::sync::Mutex<Vec<u8>>>,
    pub(super) stderr_sink: Arc<std::sync::Mutex<Vec<u8>>>,
    pub(super) pipe_monitor: platform::PipeEofMonitor,
    pub(super) stdout_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pub(super) stderr_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

pub(super) fn take_sink_bytes(sink: &Arc<std::sync::Mutex<Vec<u8>>>) -> Vec<u8> {
    let mut guard = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

pub(super) async fn poll_stream_task(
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
) -> Result<DrainOutcome, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let out_timed_out = poll_stream_task(
        stdout_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stdout_eof(),
        || pipe_monitor.mark_stdout_failed(),
    )
    .await?;
    let err_timed_out = poll_stream_task(
        stderr_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stderr_eof(),
        || pipe_monitor.mark_stderr_failed(),
    )
    .await?;
    Ok(DrainOutcome {
        timed_out: out_timed_out || err_timed_out,
    })
}
