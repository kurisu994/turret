//! 克隆子进程监督执行、进程树退出状态与结果回收。

use super::clone_command::{BoundedByteTail, CloneStderrIncrementalConsumer};
use super::clone_frames::CloneFrameEmitter;
use super::clone_registry::lock_std_mutex;
use super::process_io::{drain_streams_bounded, StreamDrainOutcome, WriteProcessTreeGuard};
use super::{
    MAX_CLONE_DIAGNOSTIC_TAIL_BYTES, PIPE_DRAIN_TIMEOUT, POST_KILL_CONFIRM_TIMEOUT,
    PROCESS_TERM_GRACE,
};
use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::PlatformTarget;
use std::ffi::OsStr;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

/// 克隆进程树退出确认显式三态（严禁在 `StartedExitUnconfirmed` 状态下进入暂存目录清理）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloneProcessTreeExitState {
    /// 子进程尚未启动（例如 spawn 前取消或 spawn 失败），不存在需确认退出的进程树
    NotStarted,
    /// 子进程已启动，尚未严格证明整棵进程树（含关闭管道的后代）已退出
    StartedExitUnconfirmed,
    /// 已通过平台进程树监管能力严格证明整棵进程树完全退出且无管道读取失败
    ConfirmedTreeExited,
}

impl CloneProcessTreeExitState {
    /// 仅当未启动或已严格确认整树退出时，才允许进入暂存目录安全清理
    pub(super) fn can_safely_cleanup(self) -> bool {
        matches!(self, Self::NotStarted | Self::ConfirmedTreeExited)
    }
}

/// 克隆受监管进程句柄保留器：当根进程正常退出但仍存在未确认退出的后代进程时保留至最终裁决，
/// 确保 Verifying/Delivering 阶段取消或失败时仍能通过平台监管能力显式终止并核验整棵进程树。
struct CloneRetainedSupervision {
    child: platform::SupervisedAsyncChild,
    pub(super) pipe_monitor: platform::PipeEofMonitor,
    pub(super) stdout_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pub(super) stderr_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pub(super) guard: WriteProcessTreeGuard,
    pub(super) status_opt: Option<std::process::ExitStatus>,
}

impl CloneRetainedSupervision {
    async fn terminate_and_confirm_exited(
        &mut self,
        grace: Duration,
        confirm_timeout: Duration,
    ) -> (CloneProcessTreeExitState, Option<String>) {
        if self.status_opt.is_none() {
            if let Ok(Some(exit_status)) = self.child.try_wait() {
                self.status_opt = Some(exit_status);
            }
        }
        let root_exited_early = self.status_opt.is_some();
        let term_outcome = if let Some(tree) = self.guard.tree.as_mut() {
            tree.terminate_tree_async(root_exited_early, grace, confirm_timeout, || {
                if self.status_opt.is_none() {
                    if let Ok(Some(exit_status)) = self.child.try_wait() {
                        self.status_opt = Some(exit_status);
                    }
                }
            })
            .await
        } else {
            return (
                CloneProcessTreeExitState::StartedExitUnconfirmed,
                Some("Missing supervised process tree handle".to_string()),
            );
        };

        match term_outcome {
            platform::TerminationOutcome::ConfirmedExited => {
                if self.status_opt.is_none() {
                    if let Ok(Ok(status)) =
                        tokio::time::timeout(confirm_timeout, self.child.wait()).await
                    {
                        self.status_opt = Some(status);
                    }
                }
                let post_drain = drain_streams_bounded(
                    &mut self.stdout_task,
                    &mut self.stderr_task,
                    &self.pipe_monitor,
                    PIPE_DRAIN_TIMEOUT,
                    true,
                )
                .await;
                self.guard.completed_cleanly = true;
                match post_drain {
                    Ok(out)
                        if !out.timed_out
                            && !self.pipe_monitor.has_read_failure()
                            && self.pipe_monitor.all_pipes_eof() =>
                    {
                        (CloneProcessTreeExitState::ConfirmedTreeExited, None)
                    }
                    Ok(_) => (
                        CloneProcessTreeExitState::StartedExitUnconfirmed,
                        Some(
                            "Post-termination stdout/stderr drain did not confirm EOF".to_string(),
                        ),
                    ),
                    Err(err) => (
                        CloneProcessTreeExitState::StartedExitUnconfirmed,
                        Some(err.message),
                    ),
                }
            }
            platform::TerminationOutcome::TerminationFailed(detail)
            | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                let _ = self.child.start_kill();
                if self.status_opt.is_none() {
                    let _ =
                        tokio::time::timeout(Duration::from_millis(100), self.child.wait()).await;
                }
                if let Some(handle) = self.stdout_task.take() {
                    handle.abort();
                    if !self.pipe_monitor.is_stdout_eof() {
                        self.pipe_monitor.mark_stdout_failed();
                    }
                }
                if let Some(handle) = self.stderr_task.take() {
                    handle.abort();
                    if !self.pipe_monitor.is_stderr_eof() {
                        self.pipe_monitor.mark_stderr_failed();
                    }
                }
                self.guard.completed_cleanly = true;
                (
                    CloneProcessTreeExitState::StartedExitUnconfirmed,
                    Some(detail),
                )
            }
        }
    }

    pub(super) fn disarm_on_completed(mut self) {
        self.guard.completed_cleanly = true;
    }
}

pub(super) struct CloneGitExecOutcome {
    pub(super) output: CommandOutput,
    tree_exit_state: CloneProcessTreeExitState,
    pub(super) termination_detail: Option<String>,
    retained_supervision: Option<CloneRetainedSupervision>,
}

impl CloneGitExecOutcome {
    /// 进入暂存目录清理前的最终整树退出裁决：
    /// 仅在 `NotStarted` 或通过平台监管能力明确证明 `ConfirmedTreeExited` 后才允许清理，
    /// 否则保持 `StartedExitUnconfirmed`，由上层统一返回 `RetainedUncertain`。
    pub(super) async fn resolve_tree_exit_before_cleanup(&mut self) -> CloneProcessTreeExitState {
        if self.tree_exit_state.can_safely_cleanup() {
            return self.tree_exit_state;
        }
        if let Some(mut sup) = self.retained_supervision.take() {
            let (state, detail) = sup
                .terminate_and_confirm_exited(PROCESS_TERM_GRACE, POST_KILL_CONFIRM_TIMEOUT)
                .await;
            self.tree_exit_state = state;
            if detail.is_some() && self.termination_detail.is_none() {
                self.termination_detail = detail;
            }
        }
        self.tree_exit_state
    }

    pub(super) fn disarm_on_completed(mut self) {
        if let Some(sup) = self.retained_supervision.take() {
            sup.disarm_on_completed();
        }
    }
}

/// 在全平台受监管进程树边界内执行 `git clone --progress`，增量消费 stderr 并以显式三态确认整棵进程树退出
pub(super) async fn run_clone_git_command(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    emitter: Arc<CloneFrameEmitter>,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<CloneGitExecOutcome, AppError> {
    if cancel.is_cancelled() {
        return Ok(CloneGitExecOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            tree_exit_state: CloneProcessTreeExitState::NotStarted,
            termination_detail: None,
            retained_supervision: None,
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

    let (mut child, mut tree) =
        platform::spawn_supervised_async_with_stderr_pty(cmd).map_err(|err| {
            AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
        })?;

    // 子进程已启动：初始退出状态严格为 `StartedExitUnconfirmed`，绝不预设为已退出
    // 退出状态只能由后续终止裁决写入，绝不预设为已退出
    let mut tree_exit_state;
    let mut termination_detail: Option<String> = None;

    let stdout_tail = Arc::new(StdMutex::new(BoundedByteTail::new(
        MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
    )));
    let extract_closed = Arc::new(AtomicBool::new(false));
    let stderr_consumer = Arc::new(StdMutex::new(CloneStderrIncrementalConsumer::new(
        Arc::clone(&emitter),
        Arc::clone(&extract_closed),
        MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
    )));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let out_tail_ref = Arc::clone(&stdout_tail);
    let mut stdout_task = child.spawn_stdout_consumer(
        move |chunk| {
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
        // 严禁经 `?` 提前退出跳过进程树终止确认；wait 失败记录错误并转入下方统一终止裁决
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

    let mut retained_supervision: Option<CloneRetainedSupervision> = None;

    if needs_explicit_termination {
        extract_closed.store(true, Ordering::SeqCst);
        let mut sup = CloneRetainedSupervision {
            child,
            pipe_monitor,
            stdout_task,
            stderr_task,
            guard,
            status_opt,
        };
        let (state, detail) = sup
            .terminate_and_confirm_exited(PROCESS_TERM_GRACE, POST_KILL_CONFIRM_TIMEOUT)
            .await;
        tree_exit_state = state;
        status_opt = sup.status_opt;
        if sup.pipe_monitor.has_read_failure() {
            tree_exit_state = CloneProcessTreeExitState::StartedExitUnconfirmed;
            if termination_detail.is_none() {
                termination_detail = Some(format!(
                    "Pipe read failure prevented verifying EOF for '{program_label}'"
                ));
            }
        }
        if let Some(d) = detail {
            termination_detail = Some(d);
        }
        if let Some(wait_detail) = wait_err_detail {
            termination_detail = Some(match termination_detail {
                Some(existing) => format!("{wait_detail} ({existing})"),
                None => wait_detail,
            });
        }
    } else {
        // 即使根进程正常退出且管道已达 EOF，也必须通过平台进程组/后代探测确认整棵进程树已退出；
        // 若仍有脱离管道的后代存活，保持 `StartedExitUnconfirmed` 并保留受监管句柄直至最终裁决。
        let confirm_outcome = if let Some(tree) = guard.tree.as_mut() {
            tree.confirm_tree_exited_async(true, Duration::from_millis(80), || {
                if status_opt.is_none() {
                    if let Ok(Some(exit_status)) = child.try_wait() {
                        status_opt = Some(exit_status);
                    }
                }
            })
            .await
        } else {
            platform::TerminationOutcome::ExitUnconfirmed(
                "Missing supervised process tree handle".to_string(),
            )
        };

        if confirm_outcome == platform::TerminationOutcome::ConfirmedExited
            && !pipe_monitor.has_read_failure()
            && pipe_monitor.all_pipes_eof()
        {
            tree_exit_state = CloneProcessTreeExitState::ConfirmedTreeExited;
            guard.completed_cleanly = true;
        } else {
            tree_exit_state = CloneProcessTreeExitState::StartedExitUnconfirmed;
            termination_detail = match confirm_outcome {
                platform::TerminationOutcome::ExitUnconfirmed(detail)
                | platform::TerminationOutcome::TerminationFailed(detail) => Some(detail),
                platform::TerminationOutcome::ConfirmedExited => Some(format!(
                    "Pipe state prevented confirming EOF for '{program_label}'"
                )),
            };
            retained_supervision = Some(CloneRetainedSupervision {
                child,
                pipe_monitor,
                stdout_task,
                stderr_task,
                guard,
                status_opt,
            });
        }
    }

    let stdout_bytes = lock_std_mutex(&stdout_tail).take_bytes();
    let stderr_bytes = lock_std_mutex(&stderr_consumer).finish_and_take_tail();
    extract_closed.store(true, Ordering::SeqCst);

    let success = !needs_explicit_termination && status_opt.is_some_and(|s| s.success());

    Ok(CloneGitExecOutcome {
        output: CommandOutput {
            status_code: status_opt.and_then(|s| s.code()),
            success,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            cancelled,
            timed_out,
            stream_drain_timed_out,
        },
        tree_exit_state,
        termination_detail,
        retained_supervision,
    })
}
