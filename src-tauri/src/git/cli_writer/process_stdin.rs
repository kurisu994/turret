//! 通过临时 stdin 文件向 Git 子进程投递输入并等待退出。

use super::process_io::{
    drain_streams_bounded, read_async_stream_into, take_sink_bytes, StreamDrainOutcome,
    WriteProcessTreeGuard,
};
use super::{PIPE_DRAIN_TIMEOUT, POST_KILL_CONFIRM_TIMEOUT, PROCESS_TERM_GRACE};
use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::PlatformTarget;
use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

/// 在全平台进程树监管边界内执行带临时文件 stdin 的子进程（支持整树终止、有界排流与退出确认）
pub(crate) async fn run_command_with_stdin_file(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    stdin_file: fs::File,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<CommandOutput, AppError> {
    run_command_with_stdin_file_with_pre_spawn(
        env_state,
        cmd,
        stdin_file,
        cancel,
        timeout,
        None,
        || Ok(()),
    )
    .await
}

/// 在全平台进程树监管边界内执行带临时文件 stdin 的子进程，并在紧邻 `spawn` 前同步执行 `pre_spawn_check`（W4A-R1-P1-16）：
/// - 严格遵循 `SessionLaunchPermit -> CancelSpawnPermit` 锁序跨越 `spawn` 边界，杜绝探针与启动之间被并发关仓、换代、外部锁或取消穿透；
/// - 可选 `spawned_flag` 在子进程实际启动成功瞬间置为 `true`，便于上层准确区分启动前取消与启动后取消。
pub(crate) async fn run_command_with_stdin_file_with_pre_spawn<F, P>(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    stdin_file: fs::File,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
    spawned_flag: Option<&AtomicBool>,
    pre_spawn_check: F,
) -> Result<CommandOutput, AppError>
where
    F: FnOnce() -> Result<P, AppError>,
{
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(CommandOutput {
            status_code: None,
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: true,
            timed_out: false,
            stream_drain_timed_out: false,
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

    let mut tree = platform::ProcessTreeHandle::prepare(&mut cmd);
    let mut tokio_cmd = tokio::process::Command::from(cmd);
    tokio_cmd
        .kill_on_drop(true)
        .stdin(Stdio::from(stdin_file))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // 紧邻 spawn 前零 `.await` 复核：先获取外部会话/锁启动许可，再原子获取取消启动许可，跨越 spawn 后释放
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(CommandOutput {
            status_code: None,
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: true,
            timed_out: false,
            stream_drain_timed_out: false,
        });
    }
    let launch_permit = pre_spawn_check()?;
    let cancel_permit = match cancel {
        Some(tok) => match tok.try_acquire_spawn_permit() {
            Some(p) => Some(p),
            None => {
                drop(launch_permit);
                return Ok(CommandOutput {
                    status_code: None,
                    success: false,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    cancelled: true,
                    timed_out: false,
                    stream_drain_timed_out: false,
                });
            }
        },
        None => None,
    };
    let spawn_result = tokio_cmd.spawn();
    drop(cancel_permit);
    drop(launch_permit);

    let mut child = spawn_result.map_err(|err| {
        AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
    })?;
    if let Some(flag) = spawned_flag {
        flag.store(true, Ordering::Release);
    }
    if let Some(pid) = child.id() {
        tree.attach_pid(pid);
    }

    let stdout_sink = Arc::new(StdMutex::new(Vec::new()));
    let stderr_sink = Arc::new(StdMutex::new(Vec::new()));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let mut stdout_task = child.stdout.take().map(|stream| {
        tokio::spawn(read_async_stream_into(
            stream,
            Arc::clone(&stdout_sink),
            pipe_monitor.stdout_flag(),
            pipe_monitor.stdout_failed_flag(),
        ))
    });
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }
    let mut stderr_task = child.stderr.take().map(|stream| {
        tokio::spawn(read_async_stream_into(
            stream,
            Arc::clone(&stderr_sink),
            pipe_monitor.stderr_flag(),
            pipe_monitor.stderr_failed_flag(),
        ))
    });
    if stderr_task.is_none() {
        pipe_monitor.mark_stderr_eof();
    }
    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let mut guard = WriteProcessTreeGuard {
        tree: Some(tree),
        stdout_abort: stdout_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        stderr_abort: stderr_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        extract_abort: None,
        forward_abort: None,
        sink_closed: None,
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
        let mut wait_fut = std::pin::pin!(async {
            if let Some(tree) = guard.tree.as_mut() {
                tree.wait_tokio_child(&mut child).await
            } else {
                child.wait().await
            }
        });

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
            if let Some(tree) = guard.tree.as_mut() {
                if let Ok(Some(exit_status)) = tree.try_wait_tokio_child(&mut child) {
                    status_opt = Some(exit_status);
                }
            } else if let Ok(Some(exit_status)) = child.try_wait() {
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
                    let _ = tokio::time::timeout(Duration::from_millis(100), async {
                        if let Some(tree) = guard.tree.as_mut() {
                            tree.wait_tokio_child(&mut child).await
                        } else {
                            child.wait().await
                        }
                    })
                    .await;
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
                guard.completed_cleanly = true;
                return Err(AppError::io_error(format!(
                    "Failed to terminate process tree for '{program_label}': {detail}"
                )));
            }
        }

        if status_opt.is_none() {
            if let Ok(Ok(status)) = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree) = guard.tree.as_mut() {
                    tree.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await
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

    Ok(CommandOutput {
        status_code: status_opt.and_then(|s| s.code()),
        success,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        cancelled,
        timed_out,
        stream_drain_timed_out,
    })
}
