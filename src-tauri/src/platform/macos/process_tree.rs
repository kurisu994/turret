//! macOS 进程树监管状态、根进程回收上界与整树发信号/存活检查

use super::super::process_tree_identity::{
    decide_tracked_target_action, evaluate_root_pgid_exit_state, resolve_effective_reap_wall_bound,
    should_signal_root_pgid, ProcessStartTime, RootPgidExitCheck, TrackedTargetDecision,
};
use super::process_identity::{
    current_pgrp, current_wall_start_time, getpgid_checked, probe_pgid_alive,
    query_process_identity_state, read_process_start_time, record_reap_bound_once,
    send_signal_pgid, send_signal_pid, snapshot_descendants_with_identity,
};

pub(crate) struct OsProcessTreeState {
    pub(super) root_pid: Option<u32>,
    pub(super) root_start_time: Option<ProcessStartTime>,
    pub(super) fallback_root_start_time: Option<ProcessStartTime>,
    pub(super) last_matched_wall: Option<ProcessStartTime>,
    pub(super) reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
    pub(super) token: super::super::ProcessTreeToken,
    pub(super) tracked_pids: std::collections::BTreeMap<u32, ProcessStartTime>,
    pub(super) signal_sent: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl OsProcessTreeState {
    pub(crate) fn new(token: super::super::ProcessTreeToken) -> Self {
        Self {
            root_pid: None,
            root_start_time: None,
            fallback_root_start_time: current_wall_start_time(),
            last_matched_wall: None,
            reap_bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
            token,
            tracked_pids: std::collections::BTreeMap::new(),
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

    /// 在真正向进程树发射 SIGTERM/SIGKILL 前置位已发信号标志
    pub(super) fn mark_signal_sent(&self) {
        if let Some(flag) = self.signal_sent.as_ref() {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    #[allow(dead_code)]
    pub(super) fn reap_bound_handle(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>> {
        std::sync::Arc::clone(&self.reap_bound)
    }

    pub(super) fn current_reap_bound(&self) -> Option<ProcessStartTime> {
        *self
            .reap_bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn root_pid(&self) -> Option<u32> {
        self.root_pid
    }

    pub(crate) fn attach_pid(&mut self, pid: u32) {
        self.root_pid = Some(pid);
        self.root_start_time = read_process_start_time(pid);
        self.last_matched_wall = None;
        let mut guard = self
            .reap_bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    /// 在根进程提前退出/回收瞬间单调锁定回收时刻上界（首次写入后永不放宽）
    pub(crate) fn record_root_exited_early(&mut self) {
        record_reap_bound_once(&self.reap_bound, current_wall_start_time());
    }

    /// 使用回收前采样的精确上界单调锁定回收时刻（严格不晚于内核回收时刻，首次写入后永不放宽）
    pub(in super::super) fn record_root_exited_early_with_bound(
        &mut self,
        bound: Option<ProcessStartTime>,
    ) {
        record_reap_bound_once(&self.reap_bound, bound);
    }

    #[allow(dead_code)]
    pub(crate) fn has_reap_bound(&self) -> bool {
        self.current_reap_bound().is_some()
    }

    #[allow(dead_code)]
    pub(in super::super) fn recorded_reap_bound(&self) -> Option<ProcessStartTime> {
        self.current_reap_bound()
    }

    #[allow(dead_code)]
    pub(crate) fn has_root_start_time(&self) -> bool {
        self.root_start_time.is_some()
    }

    pub(super) fn effective_root_start_bound(&self) -> Option<ProcessStartTime> {
        self.root_start_time.or(self.fallback_root_start_time)
    }

    /// 查询根进程四态身份并在严格受控条件下单调锁定回收时刻上界：
    /// - 一旦 `root_exited_early == true` 或已有更早回收上界，绝不以当前墙钟放宽上界；
    /// - 严禁在观测到 `DefinitelyExited | Changed` 后再采样当前墙钟，仅使用回收前已实证 `Matched` 时的采样上界。
    pub(super) fn query_root_identity_and_maybe_record_reap_bound(
        &mut self,
        root_pid: u32,
        root_exited_early: bool,
        root_observed_matched: &mut bool,
        pre_reap_wall_candidate: Option<ProcessStartTime>,
    ) -> super::super::ProcessIdentityState {
        let before_probe_wall = if !root_exited_early {
            current_wall_start_time()
        } else {
            None
        };
        let state = query_process_identity_state(root_pid, self.root_start_time);
        if !root_exited_early && state == super::super::ProcessIdentityState::Matched {
            *root_observed_matched = true;
            if before_probe_wall.is_some() {
                self.last_matched_wall = before_probe_wall;
            }
        }
        let recorded = self.current_reap_bound();
        let candidate = if recorded.is_none()
            && !root_exited_early
            && *root_observed_matched
            && matches!(
                state,
                super::super::ProcessIdentityState::DefinitelyExited
                    | super::super::ProcessIdentityState::Changed
            ) {
            pre_reap_wall_candidate.or(self.last_matched_wall)
        } else {
            None
        };
        let resolved = resolve_effective_reap_wall_bound(
            recorded,
            root_exited_early,
            *root_observed_matched,
            state,
            candidate,
        );
        if recorded.is_none() && resolved.is_some() {
            record_reap_bound_once(&self.reap_bound, resolved);
        }
        state
    }

    /// 在不放宽既有回收上界的前提下先采样回收前时间上界、再执行 `try_reap` 并返回当前根进程四态身份
    pub(super) fn reap_and_query_root_identity<F: FnMut()>(
        &mut self,
        root_pid: u32,
        root_exited_early: bool,
        root_observed_matched: &mut bool,
        try_reap: &mut F,
    ) -> super::super::ProcessIdentityState {
        let mut pre_reap_wall = None;
        if !root_exited_early {
            let before_probe_wall = current_wall_start_time();
            if query_process_identity_state(root_pid, self.root_start_time)
                == super::super::ProcessIdentityState::Matched
            {
                *root_observed_matched = true;
                // 仅在实证根进程尚未被回收的瞬间先采样上界再执行 try_reap()，
                // 确保记录上界严格 <= 实际内核回收时刻，不受回收后调度延迟影响。
                let sampled = current_wall_start_time().or(before_probe_wall);
                if sampled.is_some() {
                    self.last_matched_wall = sampled;
                }
                pre_reap_wall = sampled;
            }
        }
        try_reap();
        self.query_root_identity_and_maybe_record_reap_bound(
            root_pid,
            root_exited_early,
            root_observed_matched,
            pre_reap_wall,
        )
    }

    pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
        let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
            return Ok(Vec::new());
        };
        let root_identity = query_process_identity_state(pid, self.root_start_time);
        snapshot_descendants_with_identity(
            pid,
            root_identity,
            self.effective_root_start_bound(),
            self.root_start_time,
            self.current_reap_bound(),
            &self.token,
            std::time::Duration::from_millis(200),
        )
        .map(|items| items.into_iter().map(|(desc, _)| desc).collect())
    }

    pub(super) fn signal_tree(
        &mut self,
        root_pid: u32,
        sig: std::ffi::c_int,
        root_exited_early: bool,
        root_observed_matched: &mut bool,
    ) -> std::io::Result<()> {
        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let mut first_err: Option<std::io::Error> = None;

        let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
            root_pid,
            root_exited_early,
            root_observed_matched,
            None,
        );
        if should_signal_root_pgid(root_pid, root_pid, self_pid, own_pgid, root_identity) {
            if let Err(err) = send_signal_pgid(root_pid, sig) {
                first_err = Some(err);
            }
        }

        // 脱组后代严禁发送进程组信号；发送信号前必须二次核验 `(pid, cand_start)` 未漂移；
        // `Unverifiable` 严禁发信号且保留追踪以阻止后续误报 ConfirmedExited。
        let targets: Vec<(u32, ProcessStartTime)> =
            self.tracked_pids.iter().map(|(&p, &s)| (p, s)).collect();
        let mut stale_pids = Vec::new();
        for (desc, recorded_start) in targets {
            if desc <= 1 || desc == self_pid {
                stale_pids.push(desc);
                continue;
            }
            let identity = query_process_identity_state(desc, Some(recorded_start));
            match decide_tracked_target_action(identity) {
                TrackedTargetDecision::SignalAndKeep => {
                    let Some(pgid) = getpgid_checked(desc) else {
                        continue;
                    };
                    if own_pgid == Some(pgid) {
                        stale_pids.push(desc);
                        continue;
                    }
                    let recheck_identity = query_process_identity_state(desc, Some(recorded_start));
                    match decide_tracked_target_action(recheck_identity) {
                        TrackedTargetDecision::SignalAndKeep => {
                            if let Err(err) = send_signal_pid(desc, sig) {
                                if first_err.is_none() {
                                    first_err = Some(err);
                                }
                            }
                        }
                        TrackedTargetDecision::RemoveWithoutSignal => {
                            stale_pids.push(desc);
                        }
                        TrackedTargetDecision::KeepWithoutSignalUnverifiable => {}
                    }
                }
                TrackedTargetDecision::RemoveWithoutSignal => {
                    stale_pids.push(desc);
                }
                TrackedTargetDecision::KeepWithoutSignalUnverifiable => {}
            }
        }
        for stale in stale_pids {
            self.tracked_pids.remove(&stale);
        }

        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub(super) fn check_all_targets_exited(
        &mut self,
        root_pid: u32,
        root_exited_early: bool,
        root_observed_matched: &mut bool,
        last_probe_err: &mut Option<String>,
    ) -> bool {
        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
            root_pid,
            root_exited_early,
            root_observed_matched,
            None,
        );
        let pgid_alive =
            match evaluate_root_pgid_exit_state(root_pid, self_pid, own_pgid, root_identity, || {
                probe_pgid_alive(root_pid).map_err(|err| err.to_string())
            }) {
                RootPgidExitCheck::Exited => false,
                RootPgidExitCheck::StillAliveOwned => true,
                RootPgidExitCheck::Unconfirmed(detail) => {
                    *last_probe_err = Some(detail);
                    true
                }
            };
        let mut still_alive = std::collections::BTreeMap::new();
        for (&desc, &recorded_start) in &self.tracked_pids {
            let identity = query_process_identity_state(desc, Some(recorded_start));
            match decide_tracked_target_action(identity) {
                TrackedTargetDecision::SignalAndKeep => {
                    still_alive.insert(desc, recorded_start);
                }
                TrackedTargetDecision::RemoveWithoutSignal => {}
                TrackedTargetDecision::KeepWithoutSignalUnverifiable => {
                    *last_probe_err = Some(format!(
                        "unable to verify descendant process pid {desc} identity"
                    ));
                    still_alive.insert(desc, recorded_start);
                }
            }
        }
        self.tracked_pids = still_alive;
        !pgid_alive && self.tracked_pids.is_empty()
    }
}
