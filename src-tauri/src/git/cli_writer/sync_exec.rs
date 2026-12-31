//! 同步 Git 子进程执行与未确认进程树保留计数。

use super::clone_command::BoundedByteTail;
use super::clone_registry::lock_std_mutex;
use super::process_io::{drain_streams_bounded, StreamDrainOutcome, WriteProcessTreeGuard};
use super::sync_command::{SyncGitExecOutcome, SyncProcessCleanupOutcome};
use super::sync_progress::{SyncFrameEmitter, SyncStderrIncrementalConsumer};
use super::{
    MAX_SYNC_DIAGNOSTIC_TAIL_BYTES, PIPE_DRAIN_TIMEOUT, POST_KILL_CONFIRM_TIMEOUT,
    PROCESS_TERM_GRACE,
};
use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState};
use crate::ipc::{AppError, SyncAuthMode};
use crate::platform;
use crate::platform::PlatformTarget;
use std::ffi::OsStr;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

/// 当前仍处于后台持续监管重试清理的未确认同步进程树计数（供诊断与单元测试验证监管责任保留）
static UNCONFIRMED_SYNC_PROCESS_COUNT: AtomicUsize = AtomicUsize::new(0);

/// 测试专用：累计进入后台未确认进程树监管链路的次数（单调递增，避免并发回收时序抖动）
#[cfg(test)]
static RETAINED_UNCONFIRMED_SYNC_PROCESS_TOTAL: AtomicUsize = AtomicUsize::new(0);

/// 测试专用：在真实完成进程树终止后注入的退出未确认/终止失败结果（W3A-R3-P1-10）
#[cfg(test)]
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SyncExecTerminationFault {
    ExitUnconfirmed(String),
    TerminationFailed(String),
}

/// stdout 原始字节块实时观察者类型别名
pub(super) type SyncStdoutChunkObserver = Box<dyn FnMut(&[u8]) + Send>;

/// 同步 Git 子进程执行的可选实时观测与测试故障注入参数
#[derive(Default)]
pub(super) struct SyncExecOptions {
    /// stdout 原始字节块实时观察者（严格在 64 KiB 诊断尾部裁剪之前接收全部原始块，W3A-R3-P1-06）
    pub(super) on_stdout_chunk: Option<SyncStdoutChunkObserver>,
    /// 测试专用：真实终止测试子进程后替换清理确认状态以验证监管回收链路（W3A-R3-P1-10）
    #[cfg(test)]
    pub(super) termination_fault: Option<SyncExecTerminationFault>,
}

/// 返回当前仍由后台持续监管的未确认同步进程树数量
pub fn unconfirmed_sync_process_tree_count() -> usize {
    UNCONFIRMED_SYNC_PROCESS_COUNT.load(Ordering::Acquire)
}

/// 测试专用：返回累计进入未确认进程树监管链路的次数
#[cfg(test)]
pub(crate) fn retained_unconfirmed_sync_process_total_for_test() -> usize {
    RETAINED_UNCONFIRMED_SYNC_PROCESS_TOTAL.load(Ordering::Acquire)
}

/// 保留未能确认退出的 `ProcessTreeHandle` 监管责任：
/// 严禁设置 `completed_cleanly = true` 提前丢弃监管句柄；交由后台有界退避重试终结，
/// 仍未确认时在作用域退出前触发 `drop_kill_sync()` 兜底（无活跃 Tokio 运行时则立即同步兜底）。
fn retain_unconfirmed_sync_process_tree(
    mut tree: platform::ProcessTreeHandle,
    root_exited_early: bool,
) {
    #[cfg(test)]
    RETAINED_UNCONFIRMED_SYNC_PROCESS_TOTAL.fetch_add(1, Ordering::AcqRel);
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        UNCONFIRMED_SYNC_PROCESS_COUNT.fetch_add(1, Ordering::AcqRel);
        rt.spawn(async move {
            struct RetainedCountGuard;
            impl Drop for RetainedCountGuard {
                fn drop(&mut self) {
                    UNCONFIRMED_SYNC_PROCESS_COUNT.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _count_guard = RetainedCountGuard;
            for attempt in 0..3u32 {
                let delay_ms = 100u64.saturating_mul(1u64 << attempt);
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                let outcome = tree
                    .terminate_tree_async(
                        root_exited_early,
                        PROCESS_TERM_GRACE,
                        POST_KILL_CONFIRM_TIMEOUT,
                        || {},
                    )
                    .await;
                if outcome == platform::TerminationOutcome::ConfirmedExited {
                    return;
                }
            }
            tree.drop_kill_sync();
        });
    } else {
        tree.drop_kill_sync();
    }
}

/// 在全平台受监管进程树边界内执行远程同步 Git 子进程：
/// - 实时消费 stderr 推送进度与 `AuthWaiting` 帧；
/// - 取消/超时/失败以及正常退出后均严格核验整棵进程树退出状态，绝不静默丢弃二次终止结果；
/// - 一旦出现 `TerminationFailed` 或 `ExitUnconfirmed`，绝不设置 `completed_cleanly = true` 提前结算，
///   保留进程树监管责任并明确向上汇报退出未确认状态；
/// - 全程使用 `std::pin::pin!` + `std::future::poll_fn`（零 `tokio::select!`）。
pub(super) async fn run_sync_git_command(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    emitter: Arc<SyncFrameEmitter>,
    auth_mode: SyncAuthMode,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<SyncGitExecOutcome, AppError> {
    run_sync_git_command_with_pre_spawn(
        env_state,
        cmd,
        emitter,
        auth_mode,
        cancel,
        timeout,
        || Ok(()),
    )
    .await
}

/// 支持在紧邻 `spawn_supervised_async` 前执行零 `.await` 同步守卫（并可返回跨越 spawn 边界的 `SessionLaunchPermit`）的同步子进程执行器
pub(super) async fn run_sync_git_command_with_pre_spawn<F, P>(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    emitter: Arc<SyncFrameEmitter>,
    auth_mode: SyncAuthMode,
    cancel: &CancellationToken,
    timeout: Duration,
    pre_spawn_check: F,
) -> Result<SyncGitExecOutcome, AppError>
where
    F: FnOnce() -> Result<P, AppError>,
{
    run_sync_git_command_with_options(
        env_state,
        cmd,
        emitter,
        auth_mode,
        cancel,
        timeout,
        pre_spawn_check,
        SyncExecOptions::default(),
    )
    .await
}

/// 支持紧邻 spawn 前零 `.await` 同步守卫、未裁剪 stdout 原始字节块实时观察者与测试终止故障注入的同步子进程执行器（W3A-R3-P1-06 / W3A-R3-P1-10）
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_sync_git_command_with_options<F, P>(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    emitter: Arc<SyncFrameEmitter>,
    auth_mode: SyncAuthMode,
    cancel: &CancellationToken,
    timeout: Duration,
    pre_spawn_check: F,
    options: SyncExecOptions,
) -> Result<SyncGitExecOutcome, AppError>
where
    F: FnOnce() -> Result<P, AppError>,
{
    let SyncExecOptions {
        mut on_stdout_chunk,
        #[cfg(test)]
        mut termination_fault,
    } = options;

    if cancel.is_cancelled() {
        return Ok(SyncGitExecOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            spawned: false,
            root_succeeded: false,
            cleanup_outcome: SyncProcessCleanupOutcome::ConfirmedExited,
            stdout_truncated: false,
            stdout_stream_incomplete: false,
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

    if cancel.is_cancelled() {
        return Ok(SyncGitExecOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            spawned: false,
            root_succeeded: false,
            cleanup_outcome: SyncProcessCleanupOutcome::ConfirmedExited,
            stdout_truncated: false,
            stdout_stream_incomplete: false,
        });
    }
    let launch_permit = pre_spawn_check()?;
    // W3A-R2-P1-14：在同步守卫完成后、持有会话启动许可期间原子复核取消并获取取消启动门控，杜绝 pre_spawn_check 期间取消后仍 spawn
    let Some(cancel_permit) = cancel.try_acquire_spawn_permit() else {
        drop(launch_permit);
        return Ok(SyncGitExecOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            spawned: false,
            root_succeeded: false,
            cleanup_outcome: SyncProcessCleanupOutcome::ConfirmedExited,
            stdout_truncated: false,
            stdout_stream_incomplete: false,
        });
    };
    let spawn_res = platform::spawn_supervised_async(cmd);
    drop(cancel_permit);
    drop(launch_permit);
    let (mut child, mut tree) = spawn_res.map_err(|err| {
        AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
    })?;

    let stdout_tail = Arc::new(StdMutex::new(BoundedByteTail::new(
        MAX_SYNC_DIAGNOSTIC_TAIL_BYTES,
    )));
    let extract_closed = Arc::new(AtomicBool::new(false));
    let effective_auth_mode =
        super::sync_progress::effective_sync_auth_mode(auth_mode, env_state.is_d0_isolated());
    let stderr_consumer = Arc::new(StdMutex::new(SyncStderrIncrementalConsumer::new(
        Arc::clone(&emitter),
        effective_auth_mode,
        Arc::clone(&extract_closed),
        MAX_SYNC_DIAGNOSTIC_TAIL_BYTES,
    )));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let out_tail_ref = Arc::clone(&stdout_tail);
    let mut stdout_task = child.spawn_stdout_consumer(
        move |chunk| {
            // W3A-R3-P1-06：先于 64 KiB 尾部裁剪将完整原始字节块喂给流式观察者
            if let Some(observer) = on_stdout_chunk.as_mut() {
                observer(chunk);
            }
            lock_std_mutex(&out_tail_ref).push_bytes(chunk);
        },
        pipe_monitor.clone(),
    );
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }

    let err_consumer_ref = Arc::clone(&stderr_consumer);
    let mut stderr_task = child.spawn_stderr_consumer(
        move |chunk| {
            lock_std_mutex(&err_consumer_ref).push_bytes(chunk);
        },
        pipe_monitor.clone(),
    );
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
        sink_closed: Some(Arc::clone(&extract_closed)),
        completed_cleanly: false,
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let mut cancelled = false;
    let mut timed_out = false;
    let mut stream_drain_timed_out = false;
    let mut status_opt: Option<std::process::ExitStatus> = None;
    let mut wait_err_detail: Option<String> = None;

    let wait_outcome = {
        let mut cancel_fut = std::pin::pin!(cancel.cancelled());
        let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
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
        match res {
            Ok(status) => {
                status_opt = Some(status);
                let drain_res = {
                    let mut cancel_fut = std::pin::pin!(cancel.cancelled());
                    let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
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
                            return std::task::Poll::Ready(Ok(StreamDrainOutcome {
                                timed_out: false,
                            }));
                        }
                        if timeout_fut.as_mut().poll(cx).is_ready() {
                            timed_out = true;
                            return std::task::Poll::Ready(Ok(StreamDrainOutcome {
                                timed_out: false,
                            }));
                        }
                        drain_fut.as_mut().poll(cx)
                    })
                    .await
                };
                match drain_res {
                    Ok(drain_outcome) => {
                        if drain_outcome.timed_out {
                            stream_drain_timed_out = true;
                            timed_out = true;
                        }
                    }
                    Err(err) => {
                        stream_drain_timed_out = true;
                        wait_err_detail = Some(err.message);
                    }
                }
            }
            Err(err) => {
                wait_err_detail = Some(format!(
                    "Failed waiting for process '{program_label}': {err}"
                ));
            }
        }
    }

    let needs_explicit_termination = cancelled
        || timed_out
        || stream_drain_timed_out
        || wait_err_detail.is_some()
        || !status_opt.is_some_and(|s| s.success());

    let mut cleanup_outcome = SyncProcessCleanupOutcome::ExitUnconfirmed(
        "Missing supervised process tree handle".to_string(),
    );

    if needs_explicit_termination {
        extract_closed.store(true, Ordering::SeqCst);
        let root_exited_early = status_opt.is_some();
        if let Some(tree) = guard.tree.as_mut() {
            let real_term_outcome = tree
                .terminate_tree_async(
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
                .await;
            // W3A-R3-P1-10：先真实终止并清理测试子进程确保零失控残留，再按测试注入故障进入真实未确认监管回收链路
            #[cfg(test)]
            let term_outcome = match termination_fault.take() {
                Some(SyncExecTerminationFault::ExitUnconfirmed(detail)) => {
                    let _ = real_term_outcome;
                    platform::TerminationOutcome::ExitUnconfirmed(detail)
                }
                Some(SyncExecTerminationFault::TerminationFailed(detail)) => {
                    let _ = real_term_outcome;
                    platform::TerminationOutcome::TerminationFailed(detail)
                }
                None => real_term_outcome,
            };
            #[cfg(not(test))]
            let term_outcome = real_term_outcome;
            match term_outcome {
                platform::TerminationOutcome::ConfirmedExited => {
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
                    .await;
                    match post_drain {
                        Ok(out)
                            if !out.timed_out
                                && !pipe_monitor.has_read_failure()
                                && pipe_monitor.all_pipes_eof() =>
                        {
                            cleanup_outcome = SyncProcessCleanupOutcome::ConfirmedExited;
                            guard.completed_cleanly = true;
                        }
                        Ok(_) => {
                            cleanup_outcome = SyncProcessCleanupOutcome::ExitUnconfirmed(
                                "Post-termination stdout/stderr drain did not confirm EOF"
                                    .to_string(),
                            );
                        }
                        Err(err) => {
                            cleanup_outcome = SyncProcessCleanupOutcome::ExitUnconfirmed(format!(
                                "Post-termination stream drain failed: {}",
                                err.message
                            ));
                        }
                    }
                }
                platform::TerminationOutcome::TerminationFailed(detail) => {
                    let _ = child.start_kill();
                    if status_opt.is_none() {
                        let _ =
                            tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
                    }
                    if let Some(h) = stdout_task.take() {
                        h.abort();
                    }
                    if let Some(h) = stderr_task.take() {
                        h.abort();
                    }
                    cleanup_outcome = SyncProcessCleanupOutcome::TerminationFailed(detail);
                }
                platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                    let _ = child.start_kill();
                    if status_opt.is_none() {
                        let _ =
                            tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
                    }
                    if let Some(h) = stdout_task.take() {
                        h.abort();
                    }
                    if let Some(h) = stderr_task.take() {
                        h.abort();
                    }
                    cleanup_outcome = SyncProcessCleanupOutcome::ExitUnconfirmed(detail);
                }
            }
        }
        // R1-P1-09：退出未确认或终止失败时绝不设置 `completed_cleanly = true`，将进程树句柄移交后台持续监管
        if cleanup_outcome.is_unconfirmed() {
            if let Some(retained_tree) = guard.tree.take() {
                retain_unconfirmed_sync_process_tree(retained_tree, status_opt.is_some());
            }
        }
    } else {
        // 即使根进程正常 0 退出，也必须严格核验整棵进程树退出及二次终止结果，绝不静默丢弃
        if let Some(tree) = guard.tree.as_mut() {
            let confirm_outcome = tree
                .confirm_tree_exited_async(true, Duration::from_millis(80), || {
                    if status_opt.is_none() {
                        if let Ok(Some(exit_status)) = child.try_wait() {
                            status_opt = Some(exit_status);
                        }
                    }
                })
                .await;
            if confirm_outcome == platform::TerminationOutcome::ConfirmedExited
                && !pipe_monitor.has_read_failure()
                && pipe_monitor.all_pipes_eof()
            {
                cleanup_outcome = SyncProcessCleanupOutcome::ConfirmedExited;
                guard.completed_cleanly = true;
            } else {
                // 正常退出后发现残留后代或管道异常：必须执行二次整树终止并严格消费结果，绝不 `let _ = ...` 静默丢弃
                let second_term = tree
                    .terminate_tree_async(
                        true,
                        PROCESS_TERM_GRACE,
                        POST_KILL_CONFIRM_TIMEOUT,
                        || {},
                    )
                    .await;
                match second_term {
                    platform::TerminationOutcome::ConfirmedExited => {
                        let post_drain = drain_streams_bounded(
                            &mut stdout_task,
                            &mut stderr_task,
                            &pipe_monitor,
                            PIPE_DRAIN_TIMEOUT,
                            true,
                        )
                        .await;
                        match post_drain {
                            Ok(out)
                                if !out.timed_out
                                    && !pipe_monitor.has_read_failure()
                                    && pipe_monitor.all_pipes_eof() =>
                            {
                                cleanup_outcome = SyncProcessCleanupOutcome::ConfirmedExited;
                                guard.completed_cleanly = true;
                            }
                            Ok(_) => {
                                cleanup_outcome = SyncProcessCleanupOutcome::ExitUnconfirmed(
                                    "Secondary cleanup after root exit did not confirm pipe EOF"
                                        .to_string(),
                                );
                            }
                            Err(err) => {
                                cleanup_outcome =
                                    SyncProcessCleanupOutcome::ExitUnconfirmed(format!(
                                        "Secondary cleanup stream drain after root exit failed: {}",
                                        err.message
                                    ));
                            }
                        }
                    }
                    platform::TerminationOutcome::TerminationFailed(detail) => {
                        if let Some(h) = stdout_task.take() {
                            h.abort();
                        }
                        if let Some(h) = stderr_task.take() {
                            h.abort();
                        }
                        cleanup_outcome = SyncProcessCleanupOutcome::TerminationFailed(detail);
                    }
                    platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                        if let Some(h) = stdout_task.take() {
                            h.abort();
                        }
                        if let Some(h) = stderr_task.take() {
                            h.abort();
                        }
                        cleanup_outcome = SyncProcessCleanupOutcome::ExitUnconfirmed(detail);
                    }
                }
            }
        }
        #[cfg(test)]
        if let Some(fault) = termination_fault.take() {
            guard.completed_cleanly = false;
            cleanup_outcome = match fault {
                SyncExecTerminationFault::ExitUnconfirmed(detail) => {
                    SyncProcessCleanupOutcome::ExitUnconfirmed(detail)
                }
                SyncExecTerminationFault::TerminationFailed(detail) => {
                    SyncProcessCleanupOutcome::TerminationFailed(detail)
                }
            };
        }
        if cleanup_outcome.is_unconfirmed() {
            if let Some(retained_tree) = guard.tree.take() {
                retain_unconfirmed_sync_process_tree(retained_tree, true);
            }
        }
    }

    if let Some(wait_detail) = wait_err_detail {
        cleanup_outcome = match cleanup_outcome {
            SyncProcessCleanupOutcome::ConfirmedExited => {
                SyncProcessCleanupOutcome::ExitUnconfirmed(wait_detail)
            }
            SyncProcessCleanupOutcome::TerminationFailed(existing) => {
                SyncProcessCleanupOutcome::TerminationFailed(format!("{wait_detail} ({existing})"))
            }
            SyncProcessCleanupOutcome::ExitUnconfirmed(existing) => {
                SyncProcessCleanupOutcome::ExitUnconfirmed(format!("{wait_detail} ({existing})"))
            }
        };
    }

    let (stdout_bytes, stdout_truncated) = {
        let mut tail = lock_std_mutex(&stdout_tail);
        let truncated = tail.is_truncated();
        (tail.take_bytes(), truncated)
    };
    let stdout_stream_incomplete = !pipe_monitor.is_stdout_eof()
        || pipe_monitor.has_read_failure()
        || stream_drain_timed_out;
    let stderr_bytes = lock_std_mutex(&stderr_consumer).finish_and_take_tail();
    extract_closed.store(true, Ordering::SeqCst);

    let root_succeeded = !needs_explicit_termination && status_opt.is_some_and(|s| s.success());
    let success = root_succeeded && !cleanup_outcome.is_unconfirmed();
    Ok(SyncGitExecOutcome {
        output: CommandOutput {
            status_code: status_opt.and_then(|s| s.code()),
            success,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            cancelled,
            timed_out,
            stream_drain_timed_out,
        },
        spawned: true,
        root_succeeded,
        cleanup_outcome,
        stdout_truncated,
        stdout_stream_incomplete,
    })
}
