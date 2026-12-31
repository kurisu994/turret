//! Windows 进程树同步/异步终止策略、退出确认与 Drop 强杀兜底

use super::super::process_termination::finalize_termination_with_pipes;
use super::super::WindowsSupervisionOps;
#[cfg(not(platform_branch_harness))]
use super::process_tree::{is_process_group_alive_async, terminate_process_tree_step_async};
use super::process_tree::{terminate_taskkill_bounded, OsProcessTreeState, WindowsSyncOps};

impl OsProcessTreeState {
    pub(crate) fn terminate_tree_sync(
        &mut self,
        root_exited_early: bool,
        _grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        pipe_monitor: &super::super::PipeEofMonitor,
        mut try_reap: impl FnMut(),
    ) -> super::super::TerminationOutcome {
        try_reap();
        let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
            return finalize_termination_with_pipes(
                super::super::TerminationOutcome::ConfirmedExited,
                "Windows",
                0,
                pipe_monitor,
                0,
            );
        };
        let policy = super::super::WindowsSupervisionPolicy {
            root_exited_early,
            job_assigned: self.job_assigned,
            confirm_timeout,
            poll_interval: std::time::Duration::from_millis(15),
        };
        let mut ops = WindowsSyncOps { state: self };

        if let Some(outcome) = super::super::start_windows_termination_step(&mut ops, pid, policy) {
            if outcome == super::super::TerminationOutcome::ConfirmedExited {
                if pipe_monitor.has_read_failure() {
                    try_reap();
                    return super::super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("Windows", pid),
                    );
                }
                if pipe_monitor.all_pipes_eof() {
                    try_reap();
                    return super::super::TerminationOutcome::ConfirmedExited;
                }
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let start = std::time::Instant::now();
                let mut last_probe_err: Option<String> = None;
                loop {
                    try_reap();
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    let alive = ops.is_tree_alive(pid);
                    if matches!(alive, Ok(false)) && pipe_monitor.all_pipes_eof() {
                        try_reap();
                        return super::super::TerminationOutcome::ConfirmedExited;
                    }
                    if let Err(err) = alive {
                        last_probe_err = Some(err.to_string());
                    }
                    let elapsed = start.elapsed();
                    if elapsed >= pipe_deadline {
                        try_reap();
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            match last_probe_err {
                                Some(detail) => format!(
                                    "Windows process tree pid {pid} exit unconfirmed: {detail}"
                                ),
                                None => pipe_monitor.eof_timeout_diagnostic(
                                    "Windows",
                                    pid,
                                    pipe_deadline.as_millis(),
                                ),
                            },
                        );
                    }
                    let remaining = pipe_deadline.saturating_sub(elapsed);
                    std::thread::sleep(policy.poll_interval.min(remaining));
                }
            }
            try_reap();
            return outcome;
        }

        let start = std::time::Instant::now();
        let mut last_probe_err = None;
        loop {
            try_reap();
            let elapsed = start.elapsed();
            match super::super::poll_windows_termination_step(
                &mut ops,
                pid,
                policy,
                elapsed,
                &mut last_probe_err,
            ) {
                super::super::WindowsPollDecision::Done(
                    super::super::TerminationOutcome::ConfirmedExited,
                ) => {
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    if pipe_monitor.all_pipes_eof() {
                        try_reap();
                        return super::super::TerminationOutcome::ConfirmedExited;
                    }
                    if elapsed >= confirm_timeout {
                        try_reap();
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.eof_timeout_diagnostic(
                                "Windows",
                                pid,
                                confirm_timeout.as_millis(),
                            ),
                        );
                    }
                    let remaining = confirm_timeout.saturating_sub(elapsed);
                    std::thread::sleep(policy.poll_interval.min(remaining));
                }
                super::super::WindowsPollDecision::Done(outcome) => {
                    try_reap();
                    return outcome;
                }
                super::super::WindowsPollDecision::ContinueAfter(dur) => {
                    std::thread::sleep(dur);
                }
            }
        }
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn terminate_tree_async(
        &mut self,
        root_exited_early: bool,
        _grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        pipe_monitor: &super::super::PipeEofMonitor,
        mut try_reap: impl FnMut(),
    ) -> super::super::TerminationOutcome {
        try_reap();
        let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
            return finalize_termination_with_pipes(
                super::super::TerminationOutcome::ConfirmedExited,
                "Windows",
                0,
                pipe_monitor,
                0,
            );
        };
        let policy = super::super::WindowsSupervisionPolicy {
            root_exited_early,
            job_assigned: self.job_assigned,
            confirm_timeout,
            poll_interval: std::time::Duration::from_millis(15),
        };

        if self.job_assigned {
            self.mark_signal_sent();
            let mut ops = WindowsSyncOps { state: self };
            if let Some(outcome) =
                super::super::start_windows_termination_step(&mut ops, pid, policy)
            {
                if outcome == super::super::TerminationOutcome::ConfirmedExited {
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    if pipe_monitor.all_pipes_eof() {
                        try_reap();
                        return super::super::TerminationOutcome::ConfirmedExited;
                    }
                    let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                    let start = tokio::time::Instant::now();
                    let mut last_probe_err: Option<String> = None;
                    loop {
                        try_reap();
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        let alive = ops.is_tree_alive(pid);
                        if matches!(alive, Ok(false)) && pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::super::TerminationOutcome::ConfirmedExited;
                        }
                        if let Err(err) = alive {
                            last_probe_err = Some(err.to_string());
                        }
                        let elapsed = start.elapsed();
                        if elapsed >= pipe_deadline {
                            try_reap();
                            return super::super::TerminationOutcome::ExitUnconfirmed(
                                match last_probe_err {
                                    Some(detail) => format!(
                                        "Windows process tree pid {pid} exit unconfirmed: {detail}"
                                    ),
                                    None => pipe_monitor.eof_timeout_diagnostic(
                                        "Windows",
                                        pid,
                                        pipe_deadline.as_millis(),
                                    ),
                                },
                            );
                        }
                        let remaining = pipe_deadline.saturating_sub(elapsed);
                        tokio::time::sleep(policy.poll_interval.min(remaining)).await;
                    }
                }
                try_reap();
                return outcome;
            }
            let start = tokio::time::Instant::now();
            let mut last_probe_err = None;
            let outcome = loop {
                try_reap();
                let elapsed = start.elapsed();
                match super::super::poll_windows_termination_step(
                    &mut ops,
                    pid,
                    policy,
                    elapsed,
                    &mut last_probe_err,
                ) {
                    super::super::WindowsPollDecision::Done(
                        super::super::TerminationOutcome::ConfirmedExited,
                    ) => {
                        if pipe_monitor.has_read_failure() {
                            break super::super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            break super::super::TerminationOutcome::ConfirmedExited;
                        }
                        if elapsed >= confirm_timeout {
                            break super::super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "Windows",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        let remaining = confirm_timeout.saturating_sub(elapsed);
                        tokio::time::sleep(policy.poll_interval.min(remaining)).await;
                    }
                    super::super::WindowsPollDecision::Done(outcome) => break outcome,
                    super::super::WindowsPollDecision::ContinueAfter(dur) => {
                        tokio::time::sleep(dur).await;
                    }
                }
            };
            try_reap();
            return outcome;
        }

        self.mark_signal_sent();
        let fallback_res = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            terminate_process_tree_step_async(pid, true),
        )
        .await;
        match fallback_res {
            Ok(Err(err)) => {
                try_reap();
                return super::super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to terminate Windows process tree fallback for pid {pid}: {err}"
                ));
            }
            Err(_) => {
                try_reap();
                return super::super::TerminationOutcome::TerminationFailed(format!(
                    "Timed out invoking taskkill fallback for pid {pid}"
                ));
            }
            Ok(Ok(super::super::ProcessSignalOutcome::AlreadyExited)) => {
                try_reap();
                return super::super::TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process pid {pid} already exited without Job Object supervision; descendant exit unconfirmed"
                ));
            }
            Ok(Ok(super::super::ProcessSignalOutcome::Signaled)) if root_exited_early => {
                try_reap();
                return super::super::TerminationOutcome::ExitUnconfirmed(format!(
                    "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
                ));
            }
            Ok(Ok(super::super::ProcessSignalOutcome::Signaled)) => {}
        }

        let start = tokio::time::Instant::now();
        let mut last_probe_err: Option<String> = None;
        loop {
            try_reap();
            let last_observed_exited = match tokio::time::timeout(
                std::time::Duration::from_secs(2),
                is_process_group_alive_async(pid),
            )
            .await
            {
                Ok(Ok(false)) => {
                    last_probe_err = None;
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    if pipe_monitor.all_pipes_eof() {
                        try_reap();
                        return super::super::TerminationOutcome::ConfirmedExited;
                    }
                    true
                }
                Ok(Ok(true)) => false,
                Ok(Err(err)) => {
                    last_probe_err = Some(err.to_string());
                    false
                }
                Err(_) => {
                    last_probe_err = Some("tasklist probe timed out".to_string());
                    false
                }
            };
            let elapsed = start.elapsed();
            if elapsed >= confirm_timeout {
                try_reap();
                if pipe_monitor.has_read_failure() && last_observed_exited {
                    return super::super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("Windows", pid),
                    );
                }
                return super::super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                    Some(detail) => format!(
                        "Windows process tree pid {pid} liveness probe failed persistently: {detail}"
                    ),
                    None if last_observed_exited && !pipe_monitor.all_pipes_eof() => {
                        pipe_monitor.eof_timeout_diagnostic(
                            "Windows",
                            pid,
                            confirm_timeout.as_millis(),
                        )
                    }
                    None => format!(
                        "Windows process tree pid {pid} exit unconfirmed after {}ms confirmation timeout (pipes_eof={})",
                        confirm_timeout.as_millis(),
                        pipe_monitor.all_pipes_eof()
                    ),
                });
            }
            let remaining = confirm_timeout.saturating_sub(elapsed);
            tokio::time::sleep(policy.poll_interval.min(remaining)).await;
        }
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn confirm_tree_exited_async(
        &mut self,
        _root_exited_early: bool,
        confirm_timeout: std::time::Duration,
        pipe_monitor: &super::super::PipeEofMonitor,
        mut try_reap: impl FnMut(),
    ) -> super::super::TerminationOutcome {
        try_reap();
        let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
            return finalize_termination_with_pipes(
                super::super::TerminationOutcome::ConfirmedExited,
                "Windows",
                0,
                pipe_monitor,
                0,
            );
        };
        if !self.job_assigned {
            return super::super::TerminationOutcome::ExitUnconfirmed(format!(
                "Windows process pid {pid} has no Job Object supervision; descendant exit unconfirmed"
            ));
        }
        let Some(job) = self.job.as_ref() else {
            return super::super::TerminationOutcome::ExitUnconfirmed(format!(
                "Missing Windows Job Object handle for pid {pid}; descendant exit unconfirmed"
            ));
        };
        let poll_interval = std::time::Duration::from_millis(15);
        let start = tokio::time::Instant::now();
        let mut last_probe_err: Option<String> = None;
        loop {
            try_reap();
            if pipe_monitor.has_read_failure() {
                return super::super::TerminationOutcome::ExitUnconfirmed(
                    pipe_monitor.read_failure_diagnostic("Windows", pid),
                );
            }
            match job.active_processes() {
                Ok(0) => {
                    if pipe_monitor.all_pipes_eof() {
                        return super::super::TerminationOutcome::ConfirmedExited;
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    last_probe_err = Some(err.to_string());
                }
            }
            let elapsed = start.elapsed();
            if elapsed >= confirm_timeout {
                return super::super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                    Some(detail) => format!(
                        "Windows process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                        confirm_timeout.as_millis()
                    ),
                    None if !pipe_monitor.all_pipes_eof() => pipe_monitor
                        .eof_timeout_diagnostic("Windows", pid, confirm_timeout.as_millis()),
                    None => format!(
                        "Windows Job Object for pid {pid} still has active descendant process(es) after {}ms",
                        confirm_timeout.as_millis()
                    ),
                });
            }
            let remaining = confirm_timeout.saturating_sub(elapsed);
            tokio::time::sleep(poll_interval.min(remaining)).await;
        }
    }

    pub(crate) fn drop_kill_sync(&mut self) {
        if self.job_assigned {
            if let Some(job) = self.job.take() {
                let _ = job.terminate();
                drop(job);
                return;
            }
        }
        let _ = self.job.take();
        if let Some(pid) = self.root_pid.filter(|&p| p > 0) {
            let _ = terminate_taskkill_bounded(pid, std::time::Duration::from_millis(250));
        }
    }
}
