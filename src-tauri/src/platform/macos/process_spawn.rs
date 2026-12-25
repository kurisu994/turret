//! macOS 受监管同步/异步子进程封装、进程组准备与单步终止探活

#[cfg(not(platform_branch_harness))]
use super::super::process_io::{read_tokio_stream_into, read_tokio_stream_with_consumer};
use super::super::process_tree_identity::ProcessStartTime;
use super::ffi::{SIGKILL, SIGTERM};
#[cfg(not(platform_branch_harness))]
use super::process_identity::probe_pgid_alive;
use super::process_identity::{
    current_wall_start_time, probe_pid_alive, record_reap_bound_once, send_signal_pgid,
};
use super::process_tree::OsProcessTreeState;

#[allow(dead_code)]
pub(crate) struct OsSupervisedStdChild {
    child: std::process::Child,
    stdout: Option<std::fs::File>,
    stderr: Option<std::fs::File>,
    reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
}

#[allow(dead_code)]
pub(crate) fn spawn_supervised_std(
    mut cmd: std::process::Command,
    token: super::super::ProcessTreeToken,
) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    let mut state = OsProcessTreeState::new(token);
    state.attach_pid(child.id());
    let reap_bound = state.reap_bound_handle();
    let stdout = child
        .stdout
        .take()
        .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
    let stderr = child
        .stderr
        .take()
        .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
    Ok((
        OsSupervisedStdChild {
            child,
            stdout,
            stderr,
            reap_bound,
        },
        state,
    ))
}

#[allow(dead_code)]
impl OsSupervisedStdChild {
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
        self.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
        self.stderr.take()
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        // 先于内核 waitpid 采样回收上界，确保记录时刻严格 <= 实际内核回收时刻
        let pre_reap_bound = current_wall_start_time();
        let result = self.child.try_wait()?;
        if result.is_some() {
            record_reap_bound_once(&self.reap_bound, pre_reap_bound);
        }
        Ok(result)
    }

    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill()
    }
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(crate) struct OsSupervisedAsyncChild {
    child: tokio::process::Child,
    reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(crate) fn spawn_supervised_async(
    cmd: std::process::Command,
    token: super::super::ProcessTreeToken,
) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
    let mut tokio_cmd = tokio::process::Command::from(cmd);
    tokio_cmd
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = tokio_cmd.spawn()?;
    let mut state = OsProcessTreeState::new(token);
    if let Some(pid) = child.id() {
        state.attach_pid(pid);
    }
    let reap_bound = state.reap_bound_handle();
    Ok((OsSupervisedAsyncChild { child, reap_bound }, state))
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
impl OsSupervisedAsyncChild {
    pub(crate) fn id(&self) -> Option<u32> {
        self.child.id()
    }

    pub(crate) fn spawn_stdout_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        let stream = self.child.stdout.take()?;
        Some(tokio::spawn(read_tokio_stream_into(
            stream,
            sink,
            monitor.stdout_flag(),
            monitor.stdout_failed_flag(),
        )))
    }

    pub(crate) fn spawn_stderr_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        let stream = self.child.stderr.take()?;
        Some(tokio::spawn(read_tokio_stream_into(
            stream,
            sink,
            monitor.stderr_flag(),
            monitor.stderr_failed_flag(),
        )))
    }

    pub(crate) fn spawn_stdout_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let stream = self.child.stdout.take()?;
        Some(tokio::spawn(read_tokio_stream_with_consumer(
            stream,
            on_chunk,
            monitor.stdout_flag(),
            monitor.stdout_failed_flag(),
        )))
    }

    pub(crate) fn spawn_stderr_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let stream = self.child.stderr.take()?;
        Some(tokio::spawn(read_tokio_stream_with_consumer(
            stream,
            on_chunk,
            monitor.stderr_flag(),
            monitor.stderr_failed_flag(),
        )))
    }

    pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        // 每次 poll 实际调用 waitpid(WNOHANG) 前采样上界：Pending 时丢弃（不锁死早退时间戳），
        // 仅在真正回收子进程的同一次 poll 中写入，保证严格 <= 内核回收时刻且覆盖等待期间派生的合法孤儿
        let reap_bound = &self.reap_bound;
        let mut wait_fut = std::pin::pin!(self.child.wait());
        std::future::poll_fn(|cx| {
            let pre_reap_bound = current_wall_start_time();
            match std::future::Future::poll(wait_fut.as_mut(), cx) {
                std::task::Poll::Ready(Ok(status)) => {
                    record_reap_bound_once(reap_bound, pre_reap_bound);
                    std::task::Poll::Ready(Ok(status))
                }
                other => other,
            }
        })
        .await
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let pre_reap_bound = current_wall_start_time();
        let result = self.child.try_wait()?;
        if result.is_some() {
            record_reap_bound_once(&self.reap_bound, pre_reap_bound);
        }
        Ok(result)
    }

    pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
        self.child.start_kill()
    }
}

pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
    let sig = if force_kill { SIGKILL } else { SIGTERM };
    send_signal_pgid(pid, sig).map(|_| ())
}

#[cfg(not(platform_branch_harness))]
pub(crate) async fn terminate_process_tree_step_async(
    pid: u32,
    force_kill: bool,
) -> std::io::Result<super::super::ProcessSignalOutcome> {
    let sig = if force_kill { SIGKILL } else { SIGTERM };
    send_signal_pgid(pid, sig)
}

pub(crate) fn is_process_alive(pid: u32) -> bool {
    probe_pid_alive(pid).unwrap_or(false)
}

#[cfg(not(platform_branch_harness))]
pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
    probe_pgid_alive(pid)
}
