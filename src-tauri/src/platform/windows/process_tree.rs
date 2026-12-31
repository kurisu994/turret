//! Windows 进程树监管状态、Job/taskkill 探活与单步进程树控制

use super::super::process_io::run_command_output_bounded;
use super::super::process_probe::{
    classify_windows_taskkill_output, classify_windows_tasklist_output,
};
use super::super::process_tree_identity::ProcessStartTime;
use super::super::WindowsSupervisionOps;
use super::ffi::WindowsJobHandle;
use super::set_std_creation_flags;

pub(crate) struct OsProcessTreeState {
    pub(super) job: Option<WindowsJobHandle>,
    pub(super) job_assigned: bool,
    pub(super) root_pid: Option<u32>,
    pub(super) signal_sent: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

pub(super) struct WindowsSyncOps<'a> {
    pub(super) state: &'a mut OsProcessTreeState,
}

impl WindowsSupervisionOps for WindowsSyncOps<'_> {
    fn terminate_job(&mut self) -> std::io::Result<super::super::ProcessSignalOutcome> {
        let Some(job) = self.state.job.as_ref() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Missing Windows Job Object handle",
            ));
        };
        job.terminate()
    }

    fn terminate_root_fallback(
        &mut self,
        pid: u32,
    ) -> std::io::Result<super::super::ProcessSignalOutcome> {
        terminate_taskkill_bounded(pid, std::time::Duration::from_secs(2))
    }

    fn is_tree_alive(&mut self, pid: u32) -> std::io::Result<bool> {
        if self.state.job_assigned {
            let Some(job) = self.state.job.as_ref() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Missing Windows Job Object handle",
                ));
            };
            return job.active_processes().map(|count| count > 0);
        }
        is_tasklist_alive_bounded(pid, std::time::Duration::from_secs(2))
    }
}

pub(super) fn terminate_taskkill_bounded(
    pid: u32,
    timeout: std::time::Duration,
) -> std::io::Result<super::super::ProcessSignalOutcome> {
    let pid_str = pid.to_string();
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/F", "/T", "/PID", &pid_str]);
    set_std_creation_flags(&mut cmd, super::super::CREATE_NO_WINDOW);
    let output = run_command_output_bounded(cmd, timeout)?;
    classify_windows_taskkill_output(&output)
}

pub(super) fn is_tasklist_alive_bounded(
    pid: u32,
    timeout: std::time::Duration,
) -> std::io::Result<bool> {
    let mut cmd = std::process::Command::new("tasklist");
    cmd.args(["/FI", &format!("PID eq {pid}"), "/NH"]);
    set_std_creation_flags(&mut cmd, super::super::CREATE_NO_WINDOW);
    let output = run_command_output_bounded(cmd, timeout)?;
    classify_windows_tasklist_output(pid, &output)
}

pub(in super::super) fn sample_reap_bound() -> Option<ProcessStartTime> {
    None
}

impl OsProcessTreeState {
    pub(crate) fn new(_token: super::super::ProcessTreeToken) -> Self {
        Self {
            job: WindowsJobHandle::create_kill_on_close().ok(),
            job_assigned: false,
            root_pid: None,
            signal_sent: None,
        }
    }

    pub(super) fn from_assigned_job(pid: u32, job: WindowsJobHandle) -> Self {
        Self {
            job: Some(job),
            job_assigned: true,
            root_pid: Some(pid),
            signal_sent: None,
        }
    }

    /// 绑定终止信号发射观测标志（W3A-R3-P1-02）
    pub(crate) fn set_signal_sent_flag(
        &mut self,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.signal_sent = Some(flag);
    }

    /// 在实际触发 Job Object / taskkill 终止前标记已发终止信号
    #[allow(dead_code)]
    pub(super) fn mark_signal_sent(&self) {
        if let Some(flag) = self.signal_sent.as_ref() {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(crate) fn root_pid(&self) -> Option<u32> {
        self.root_pid
    }

    pub(crate) fn attach_pid(&mut self, pid: u32) {
        self.root_pid = Some(pid);
        if let Some(job) = self.job.as_ref() {
            self.job_assigned = job.assign_pid(pid).is_ok();
        }
    }

    pub(crate) fn record_root_exited_early(&mut self) {}

    pub(in super::super) fn record_root_exited_early_with_bound(
        &mut self,
        _bound: Option<ProcessStartTime>,
    ) {
    }

    #[allow(dead_code)]
    pub(crate) fn has_reap_bound(&self) -> bool {
        false
    }

    #[allow(dead_code)]
    pub(in super::super) fn recorded_reap_bound(&self) -> Option<ProcessStartTime> {
        None
    }

    #[allow(dead_code)]
    pub(crate) fn has_root_start_time(&self) -> bool {
        self.root_pid.is_some()
    }

    pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
        Ok(Vec::new())
    }
}

pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
    let _ = cmd;
}

pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
    let _ = force_kill;
    terminate_taskkill_bounded(pid, std::time::Duration::from_secs(2)).map(|_| ())
}

#[cfg(not(platform_branch_harness))]
pub(crate) async fn terminate_process_tree_step_async(
    pid: u32,
    force_kill: bool,
) -> std::io::Result<super::super::ProcessSignalOutcome> {
    let _ = force_kill;
    let pid_str = pid.to_string();
    let mut std_cmd = std::process::Command::new("taskkill");
    std_cmd
        .args(["/F", "/T", "/PID", &pid_str])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    set_std_creation_flags(&mut std_cmd, super::super::CREATE_NO_WINDOW);
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "taskkill timed out"))??;
    classify_windows_taskkill_output(&output)
}

pub(crate) fn is_process_alive(pid: u32) -> bool {
    is_tasklist_alive_bounded(pid, std::time::Duration::from_secs(2)).unwrap_or(false)
}

#[cfg(not(platform_branch_harness))]
pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
    let mut std_cmd = std::process::Command::new("tasklist");
    std_cmd
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    set_std_creation_flags(&mut std_cmd, super::super::CREATE_NO_WINDOW);
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "tasklist timed out"))??;
    classify_windows_tasklist_output(pid, &output)
}
