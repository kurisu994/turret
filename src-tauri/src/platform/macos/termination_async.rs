//! macOS 进程树异步终止策略与非破坏性退出确认

use super::super::process_termination::{
    finalize_termination_with_pipes, PosixPipeConfirmationTracker,
};
use super::ffi::{SIGKILL, SIGTERM};
use super::process_identity::snapshot_descendants_with_identity;
use super::process_tree::OsProcessTreeState;

impl OsProcessTreeState {
    pub(crate) async fn terminate_tree_async(
        &mut self,
        root_exited_early: bool,
        grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        pipe_monitor: &super::super::PipeEofMonitor,
        mut try_reap: impl FnMut(),
    ) -> super::super::TerminationOutcome {
        let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
            try_reap();
            return finalize_termination_with_pipes(
                super::super::TerminationOutcome::ConfirmedExited,
                "POSIX",
                0,
                pipe_monitor,
                0,
            );
        };
        let scan_timeout = std::time::Duration::from_millis(200);
        let poll_interval = std::time::Duration::from_millis(15);
        let mut scan_err: Option<String> = None;
        let mut pipe_tracker = PosixPipeConfirmationTracker::default();
        let mut root_observed_matched = false;

        let initial_root_identity = self.reap_and_query_root_identity(
            pid,
            root_exited_early,
            &mut root_observed_matched,
            &mut try_reap,
        );
        match snapshot_descendants_with_identity(
            pid,
            initial_root_identity,
            self.effective_root_start_bound(),
            self.root_start_time,
            self.current_reap_bound(),
            &self.token,
            scan_timeout,
        ) {
            Ok(descendants) => {
                for (d, ts) in descendants {
                    self.tracked_pids.entry(d).or_insert(ts);
                }
            }
            Err(err) => {
                scan_err = Some(err.to_string());
            }
        }

        let mut probe_err = None;
        let initial_exited = self.check_all_targets_exited(
            pid,
            root_exited_early,
            &mut root_observed_matched,
            &mut probe_err,
        );
        if scan_err.is_none() {
            scan_err = probe_err;
        }

        if initial_exited && scan_err.is_none() {
            // 必须在任何 yield_now().await 之前同步锁定 unknown_holder_observed，防止未知持管者在 yield 期间关管被误判 ConfirmedExited
            if let Some(outcome) =
                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
            {
                try_reap();
                return outcome;
            }
            tokio::task::yield_now().await;
            let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
            let pipe_start = tokio::time::Instant::now();
            loop {
                let root_identity = self.reap_and_query_root_identity(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    &mut try_reap,
                );
                if pipe_monitor.has_read_failure() {
                    try_reap();
                    return super::super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("POSIX", pid),
                    );
                }
                match snapshot_descendants_with_identity(
                    pid,
                    root_identity,
                    self.effective_root_start_bound(),
                    self.root_start_time,
                    self.current_reap_bound(),
                    &self.token,
                    scan_timeout,
                ) {
                    Ok(more) if more.is_empty() => {
                        let mut fast_probe_err = None;
                        if self.check_all_targets_exited(
                            pid,
                            root_exited_early,
                            &mut root_observed_matched,
                            &mut fast_probe_err,
                        ) {
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
                        } else {
                            scan_err = fast_probe_err;
                            break;
                        }
                    }
                    Ok(more) => {
                        for (d, ts) in more {
                            self.tracked_pids.entry(d).or_insert(ts);
                        }
                        break;
                    }
                    Err(err) => {
                        scan_err = Some(err.to_string());
                        break;
                    }
                }
                let elapsed = pipe_start.elapsed();
                if elapsed >= pipe_deadline {
                    try_reap();
                    let detail = if pipe_monitor.has_read_failure() {
                        pipe_monitor.read_failure_diagnostic("POSIX", pid)
                    } else if pipe_monitor.all_pipes_eof() && pipe_tracker.unknown_holder_observed()
                    {
                        super::super::unknown_pipe_holder_diagnostic("POSIX", pid)
                    } else {
                        pipe_monitor.eof_timeout_diagnostic("POSIX", pid, pipe_deadline.as_millis())
                    };
                    return super::super::TerminationOutcome::ExitUnconfirmed(detail);
                }
                tokio::time::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed))).await;
            }
        }

        self.mark_signal_sent();
        let term_err = self
            .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
            .err();

        let grace_start = tokio::time::Instant::now();
        loop {
            let _ = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            let mut loop_err = None;
            if self.check_all_targets_exited(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut loop_err,
            ) {
                let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    None,
                );
                match snapshot_descendants_with_identity(
                    pid,
                    root_identity,
                    self.effective_root_start_bound(),
                    self.root_start_time,
                    self.current_reap_bound(),
                    &self.token,
                    scan_timeout,
                ) {
                    Ok(more) if more.is_empty() => {
                        scan_err = None;
                        // 先同步判定并锁定 unknown_holder_observed，严禁先 yield 再判定
                        if let Some(outcome) =
                            pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                        {
                            try_reap();
                            return outcome;
                        }
                        tokio::task::yield_now().await;
                    }
                    Ok(more) => {
                        scan_err = None;
                        for (d, ts) in more {
                            self.tracked_pids.entry(d).or_insert(ts);
                        }
                    }
                    Err(err) => {
                        scan_err = Some(err.to_string());
                    }
                }
            } else if loop_err.is_some() {
                scan_err = loop_err;
            }
            let elapsed = grace_start.elapsed();
            if elapsed >= grace {
                break;
            }
            tokio::time::sleep(poll_interval.min(grace.saturating_sub(elapsed))).await;
        }

        let pre_kill_root_identity = self.query_root_identity_and_maybe_record_reap_bound(
            pid,
            root_exited_early,
            &mut root_observed_matched,
            None,
        );
        match snapshot_descendants_with_identity(
            pid,
            pre_kill_root_identity,
            self.effective_root_start_bound(),
            self.root_start_time,
            self.current_reap_bound(),
            &self.token,
            scan_timeout,
        ) {
            Ok(more) => {
                for (d, ts) in more {
                    self.tracked_pids.entry(d).or_insert(ts);
                }
            }
            Err(err) => {
                scan_err = Some(err.to_string());
            }
        }

        self.mark_signal_sent();
        if let Err(kill_err) =
            self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
        {
            try_reap();
            let detail = match term_err {
                Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                None => kill_err.to_string(),
            };
            return super::super::TerminationOutcome::TerminationFailed(format!(
                "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
            ));
        }

        let confirm_start = tokio::time::Instant::now();
        let mut last_probe_err = scan_err;
        loop {
            let _ = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            let mut iter_probe_err = None;
            let targets_exited = self.check_all_targets_exited(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut iter_probe_err,
            );
            if targets_exited {
                let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                    pid,
                    root_exited_early,
                    &mut root_observed_matched,
                    None,
                );
                match snapshot_descendants_with_identity(
                    pid,
                    root_identity,
                    self.effective_root_start_bound(),
                    self.root_start_time,
                    self.current_reap_bound(),
                    &self.token,
                    scan_timeout,
                ) {
                    Ok(more) if more.is_empty() => {
                        last_probe_err = None;
                        // 先同步判定并锁定 unknown_holder_observed，严禁先 yield 再判定
                        if let Some(outcome) =
                            pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                        {
                            try_reap();
                            return outcome;
                        }
                        tokio::task::yield_now().await;
                    }
                    Ok(more) => {
                        last_probe_err = None;
                        for (d, ts) in more {
                            self.tracked_pids.entry(d).or_insert(ts);
                        }
                        if let Err(kill_err) = self.signal_tree(
                            pid,
                            SIGKILL,
                            root_exited_early,
                            &mut root_observed_matched,
                        ) {
                            try_reap();
                            return super::super::TerminationOutcome::TerminationFailed(format!(
                                "Failed to SIGKILL newly discovered descendant for pid {pid}: {kill_err}"
                            ));
                        }
                    }
                    Err(err) => {
                        last_probe_err = Some(err.to_string());
                    }
                }
            } else if iter_probe_err.is_some() {
                last_probe_err = iter_probe_err;
            }

            let elapsed = confirm_start.elapsed();
            if elapsed >= confirm_timeout {
                try_reap();
                if targets_exited && last_probe_err.is_none() {
                    if pipe_monitor.has_read_failure() {
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    if !pipe_monitor.all_pipes_eof() {
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                confirm_timeout.as_millis(),
                            ),
                        );
                    }
                    if pipe_tracker.unknown_holder_observed() {
                        return super::super::TerminationOutcome::ExitUnconfirmed(
                            super::super::unknown_pipe_holder_diagnostic("POSIX", pid),
                        );
                    }
                }
                return super::super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                    Some(detail) => format!(
                        "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                        confirm_timeout.as_millis()
                    ),
                    None => {
                        let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                        format!(
                            "POSIX process tree pid {pid} still has live processes after {}ms SIGKILL confirmation timeout (remaining={remaining:?})",
                            confirm_timeout.as_millis()
                        )
                    }
                });
            }
            tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed))).await;
        }
    }

    pub(crate) async fn confirm_tree_exited_async(
        &mut self,
        root_exited_early: bool,
        confirm_timeout: std::time::Duration,
        pipe_monitor: &super::super::PipeEofMonitor,
        mut try_reap: impl FnMut(),
    ) -> super::super::TerminationOutcome {
        let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
            try_reap();
            return finalize_termination_with_pipes(
                super::super::TerminationOutcome::ConfirmedExited,
                "POSIX",
                0,
                pipe_monitor,
                0,
            );
        };
        let scan_timeout = std::time::Duration::from_millis(200);
        let poll_interval = std::time::Duration::from_millis(15);
        let start = tokio::time::Instant::now();
        let mut pipe_tracker = PosixPipeConfirmationTracker::default();
        let mut root_observed_matched = false;
        let mut last_probe_err: Option<String> = None;

        loop {
            let root_identity = self.reap_and_query_root_identity(
                pid,
                root_exited_early,
                &mut root_observed_matched,
                &mut try_reap,
            );
            if pipe_monitor.has_read_failure() {
                try_reap();
                return super::super::TerminationOutcome::ExitUnconfirmed(
                    pipe_monitor.read_failure_diagnostic("POSIX", pid),
                );
            }
            match snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                Ok(more) => {
                    for (d, ts) in more {
                        self.tracked_pids.entry(d).or_insert(ts);
                    }
                    let mut iter_probe_err = None;
                    let targets_exited = self.check_all_targets_exited(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut iter_probe_err,
                    );
                    if targets_exited && iter_probe_err.is_none() {
                        last_probe_err = None;
                        if let Some(outcome) =
                            pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                        {
                            try_reap();
                            return outcome;
                        }
                    } else if iter_probe_err.is_some() {
                        last_probe_err = iter_probe_err;
                    }
                }
                Err(err) => {
                    last_probe_err = Some(err.to_string());
                }
            }
            let elapsed = start.elapsed();
            if elapsed >= confirm_timeout {
                try_reap();
                return super::super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                    Some(detail) => format!(
                        "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                        confirm_timeout.as_millis()
                    ),
                    None if !pipe_monitor.all_pipes_eof() => pipe_monitor.eof_timeout_diagnostic(
                        "POSIX",
                        pid,
                        confirm_timeout.as_millis(),
                    ),
                    None if pipe_tracker.unknown_holder_observed() => {
                        super::super::unknown_pipe_holder_diagnostic("POSIX", pid)
                    }
                    None => {
                        let remaining: Vec<u32> = self.tracked_pids.keys().copied().collect();
                        format!(
                            "POSIX process tree pid {pid} still has live descendant process(es) after {}ms (remaining={remaining:?})",
                            confirm_timeout.as_millis()
                        )
                    }
                });
            }
            tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed))).await;
        }
    }
}
