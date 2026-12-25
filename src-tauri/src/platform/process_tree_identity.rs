//! 进程树令牌、启动时间身份核验、回收上界与根进程组判定

use super::*;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PsTreeRow {
    pub(super) pid: u32,
    pub(super) ppid: u32,
    pub(super) pgid: u32,
}

#[allow(dead_code)]
pub(super) fn parse_ps_tree_output(raw: &[u8]) -> Vec<PsTreeRow> {
    let text = String::from_utf8_lossy(raw);
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(p), Some(pp), Some(pg)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (p.parse::<u32>(), pp.parse::<u32>(), pg.parse::<u32>())
        {
            rows.push(PsTreeRow { pid, ppid, pgid });
        }
    }
    rows
}

pub(super) const PROCESS_TREE_ID_ENV: &str = "TURRET_PROCESS_TREE_ID";
pub(super) const PROCESS_TREE_NONCE_ENV: &str = "TURRET_PROCESS_TREE_NONCE";

/// 进程树高熵双因子追踪令牌（同时注入子进程环境并在扫描时联合精确校验）
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ProcessTreeToken {
    pub(crate) tree_id: String,
    pub(crate) nonce: String,
}

pub(super) fn mix_entropy_u64(domain: u64, seq: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};

    let state = std::collections::hash_map::RandomState::new();
    let mut hasher = state.build_hasher();
    hasher.write_u64(domain);
    hasher.write_u64(seq);
    hasher.write_u32(std::process::id());
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(now_nanos);
    let stack_probe = 0u8;
    hasher.write_usize(std::ptr::addr_of!(stack_probe) as usize);
    hasher.finish()
}

pub(super) fn next_process_tree_token() -> ProcessTreeToken {
    let pid = std::process::id();
    let seq = PROCESS_TREE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id_hi = mix_entropy_u64(0x5455_5252_4554_4944, seq);
    let id_lo = mix_entropy_u64(0x4944_5f4c_4f5f_3031, seq);
    let nonce_hi = mix_entropy_u64(0x5455_5252_4554_4e43, seq);
    let nonce_lo = mix_entropy_u64(0x4e43_5f4c_4f5f_3032, seq);
    ProcessTreeToken {
        tree_id: format!("{pid}-{seq}-{id_hi:016x}{id_lo:016x}"),
        nonce: format!("{nonce_hi:016x}{nonce_lo:016x}"),
    }
}

/// POSIX 进程启动时间戳（用于防 PID 复用误杀及过滤早于根进程的无关进程）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub(super) enum ProcessStartTime {
    /// macOS `proc_bsdinfo` 启动时间（Unix 纪元秒 + 微秒）
    MacOs { sec: u64, usec: u64 },
    /// Linux `/proc/<pid>/stat` 第 22 字段 `starttime`（jiffies）
    LinuxJiffies(u64),
}

impl ProcessStartTime {
    /// 校验候选后代进程启动时间是否不早于根进程（macOS 允许 1 秒抖动，Linux 严格 `>=`）
    #[allow(dead_code)]
    pub(super) fn is_not_older_than_root(self, root_start: Self) -> bool {
        match (self, root_start) {
            (Self::MacOs { sec: cand_sec, .. }, Self::MacOs { sec: root_sec, .. }) => {
                cand_sec >= root_sec.saturating_sub(1)
            }
            (Self::LinuxJiffies(cand), Self::LinuxJiffies(root)) => cand >= root,
            _ => false,
        }
    }

    /// 严格校验候选进程启动时间是否落在 `[root_start, root_reap_wall_bound]` 闭区间内
    #[allow(dead_code)]
    pub(super) fn is_within_root_lifetime_bounds(
        self,
        root_start: Self,
        root_reap_wall_bound: Self,
    ) -> bool {
        match (self, root_start, root_reap_wall_bound) {
            (
                Self::MacOs {
                    sec: cand_sec,
                    usec: cand_usec,
                },
                Self::MacOs {
                    sec: root_sec,
                    usec: root_usec,
                },
                Self::MacOs {
                    sec: bound_sec,
                    usec: bound_usec,
                },
            ) => {
                let cand = (cand_sec, cand_usec);
                let lower = (root_sec, root_usec);
                let upper = (bound_sec, bound_usec);
                lower <= upper && cand >= lower && cand <= upper
            }
            (Self::LinuxJiffies(cand), Self::LinuxJiffies(root), Self::LinuxJiffies(bound)) => {
                root <= bound && cand >= root && cand <= bound
            }
            _ => false,
        }
    }

    /// 比较两个同平台启动时间戳是否满足 `self <= other`
    #[allow(dead_code)]
    pub(super) fn is_not_after(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::MacOs {
                    sec: lhs_sec,
                    usec: lhs_usec,
                },
                Self::MacOs {
                    sec: rhs_sec,
                    usec: rhs_usec,
                },
            ) => (lhs_sec, lhs_usec) <= (rhs_sec, rhs_usec),
            (Self::LinuxJiffies(lhs), Self::LinuxJiffies(rhs)) => lhs <= rhs,
            _ => false,
        }
    }
}

/// 根进程回收前采样的单调时间上界快照：
/// 在调用 `try_wait` / `wait` 之前采样，确认根进程被内核回收后再锁定至 `ProcessTreeHandle`，
/// 确保记录上界严格不晚于实际内核回收时刻，不受回收后调度延迟影响。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReapBoundSnapshot {
    timestamp: Option<ProcessStartTime>,
}

impl ReapBoundSnapshot {
    pub(super) fn from_raw(timestamp: Option<ProcessStartTime>) -> Self {
        Self { timestamp }
    }

    pub(super) fn into_raw(self) -> Option<ProcessStartTime> {
        self.timestamp
    }

    /// 返回当前快照是否捕获了有效的平台时间戳（Windows 依赖 Job Object，恒为 `false`）
    #[allow(dead_code)]
    pub(crate) fn is_captured(&self) -> bool {
        self.timestamp.is_some()
    }

    /// 校验当前时间上界是否严格不晚于目标快照（`self <= other`）
    #[allow(dead_code)]
    pub(crate) fn is_not_after(self, other: Self) -> bool {
        match (self.timestamp, other.timestamp) {
            (Some(lhs), Some(rhs)) => lhs.is_not_after(rhs),
            _ => false,
        }
    }
}

/// POSIX 进程身份核验四态结果（严格区分身份匹配、PID 复用变更、确认已退出与无法核验）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum ProcessIdentityState {
    /// 目标进程存活且当前启动时间与记录值严格一致
    Matched,
    /// 目标数字 PID 当前已指向启动时间不同的进程（发生 PID 复用）
    Changed,
    /// 内核明确返回 `ESRCH`（不存在该进程），确认原进程已退出
    DefinitelyExited,
    /// 进程存活或探活结果不明，但无法读取或比对启动时间（严禁折叠为已退出或放行信号）
    Unverifiable,
}

/// 结合内核存活探测结果与启动时间比对结果，严格推导进程身份四态
#[allow(dead_code)]
pub(super) fn classify_process_identity_state(
    probe_alive: Result<bool, ()>,
    recorded_start: Option<ProcessStartTime>,
    current_start: Option<ProcessStartTime>,
) -> ProcessIdentityState {
    match probe_alive {
        Ok(false) => ProcessIdentityState::DefinitelyExited,
        Err(()) => ProcessIdentityState::Unverifiable,
        Ok(true) => match (recorded_start, current_start) {
            (Some(expected), Some(actual)) if expected == actual => ProcessIdentityState::Matched,
            (Some(_), Some(_)) => ProcessIdentityState::Changed,
            _ => ProcessIdentityState::Unverifiable,
        },
    }
}

/// 已追踪后代目标在四态身份核验下的处置决策
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum TrackedTargetDecision {
    /// 身份严格匹配：允许发送信号并继续追踪
    SignalAndKeep,
    /// 确认已退出或 PID 已被无关进程复用：拒绝发信号并移出追踪
    RemoveWithoutSignal,
    /// 身份无法核验：拒绝发送未验证信号并保留追踪，阻止误判 `ConfirmedExited`
    KeepWithoutSignalUnverifiable,
}

/// 根据四态进程身份判定追踪目标是否允许发信号及是否移出追踪集合
#[allow(dead_code)]
pub(super) fn decide_tracked_target_action(state: ProcessIdentityState) -> TrackedTargetDecision {
    match state {
        ProcessIdentityState::Matched => TrackedTargetDecision::SignalAndKeep,
        ProcessIdentityState::DefinitelyExited | ProcessIdentityState::Changed => {
            TrackedTargetDecision::RemoveWithoutSignal
        }
        ProcessIdentityState::Unverifiable => TrackedTargetDecision::KeepWithoutSignalUnverifiable,
    }
}

/// 根据四态进程身份核验结果判断是否允许向目标发送信号（仅 `Matched` 放行，其余三态一律拒绝）
#[allow(dead_code)]
pub(super) fn verify_process_identity_before_signal(state: ProcessIdentityState) -> bool {
    state == ProcessIdentityState::Matched
}

/// 判断是否允许向指定 PGID 发送进程组信号：
/// 仅允许对原始根进程组 `root_pid`（非自身/当前进程组且 `> 1`）且根进程身份严格为 `Matched` 时放行；
/// 若根进程已退出（`DefinitelyExited`）、已复用（`Changed`）或无法核验（`Unverifiable`），一律拒绝向数字 PGID 发信号。
#[allow(dead_code)]
pub(super) fn should_signal_root_pgid(
    pgid: u32,
    root_pid: u32,
    self_pid: u32,
    own_pgid: Option<u32>,
    root_identity: ProcessIdentityState,
) -> bool {
    if pgid <= 1 || pgid != root_pid || pgid == self_pid || own_pgid == Some(pgid) {
        return false;
    }
    root_identity == ProcessIdentityState::Matched
}

/// 解析 Linux `/proc/<pid>/stat` 第 22 字段 `starttime`（跳过含空格或嵌套括号的 `comm` 后取 0-based 第 19 项）
#[allow(dead_code)]
pub(super) fn parse_linux_proc_stat_starttime(raw: &str) -> Option<u64> {
    let close_paren = raw.rfind(')')?;
    let after_comm = raw.get(close_paren + 1..)?;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// 解析 Linux `/proc/uptime` 首列开机秒数并按 `clk_tck` 换算为 jiffies 上界（向上取整并补齐截断步长，避免低估同 tick 进程启动时刻）
#[allow(dead_code)]
pub(super) fn parse_linux_uptime_to_jiffies(raw: &str, clk_tck: u64) -> Option<u64> {
    if clk_tck == 0 {
        return None;
    }
    let first = raw.split_whitespace().next()?;
    let (secs_str, frac_str) = match first.split_once('.') {
        Some((s, f)) => (s, Some(f)),
        None => (first, None),
    };
    if secs_str.is_empty() || !secs_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = secs_str.parse::<u64>().ok()?;
    let whole_jiffies = secs.checked_mul(clk_tck)?;
    let frac_jiffies = match frac_str {
        Some(frac) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut nanos: u64 = 0;
            let mut digits = 0usize;
            let mut has_extra_nonzero = false;
            for b in frac.bytes() {
                if digits < 9 {
                    nanos = nanos * 10 + u64::from(b - b'0');
                    digits += 1;
                } else if b != b'0' {
                    has_extra_nonzero = true;
                }
            }
            while digits < 9 {
                nanos *= 10;
                digits += 1;
            }
            if has_extra_nonzero {
                nanos = nanos.saturating_add(1);
            }
            let scaled = u128::from(nanos) * u128::from(clk_tck);
            let ceil_ticks = scaled.div_ceil(1_000_000_000);
            u64::try_from(ceil_ticks).ok()?
        }
        None => 0,
    };
    let truncation_slack = clk_tck.div_ceil(100);
    Some(
        whole_jiffies
            .saturating_add(frac_jiffies)
            .saturating_add(truncation_slack),
    )
}

/// 候选后代进程身份过滤决策（严格保留首次发现时的 `cand_start`，禁止重读覆盖身份基线）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum CandidateIdentityCheck {
    /// 身份与首次基线一致（或经家族树首次确立且不早于根），允许纳入追踪
    Keep(ProcessStartTime),
    /// 候选已退出、发生 PID 复用漂移或早于根进程，安全忽略
    Skip,
    /// 候选仍存活但无法核验身份，必须报错阻断误判 `ConfirmedExited`
    Unverifiable,
}

/// 核验候选后代进程身份：
/// - 若 `discovered_start` 为 `Some(baseline)`，必须验证当前存活态与 `current_start` 严格等于 `baseline`，
///   禁止丢弃 `baseline` 并重新读取新值作为身份基线；
/// - 若 `discovered_start` 为 `None`（首次发现时未能取得可靠启动时间），严禁使用后读时间 `current_start`
///   建立身份基线：仅当内核明确返回 `ESRCH`（`probe_alive == Ok(false)`）才安全忽略，其余一律返回 `Unverifiable`。
#[allow(dead_code)]
pub(super) fn verify_candidate_descendant_identity(
    discovered_start: Option<ProcessStartTime>,
    probe_alive: Result<bool, ()>,
    current_start: Option<ProcessStartTime>,
    root_start: ProcessStartTime,
) -> CandidateIdentityCheck {
    let Some(baseline) = discovered_start else {
        return match probe_alive {
            Ok(false) => CandidateIdentityCheck::Skip,
            Ok(true) | Err(()) => CandidateIdentityCheck::Unverifiable,
        };
    };

    match classify_process_identity_state(probe_alive, Some(baseline), current_start) {
        ProcessIdentityState::Matched => {
            if baseline.is_not_older_than_root(root_start) {
                CandidateIdentityCheck::Keep(baseline)
            } else {
                CandidateIdentityCheck::Skip
            }
        }
        ProcessIdentityState::DefinitelyExited | ProcessIdentityState::Changed => {
            CandidateIdentityCheck::Skip
        }
        ProcessIdentityState::Unverifiable => CandidateIdentityCheck::Unverifiable,
    }
}

/// 推导生效的根进程回收时刻上界（单调只写一次，严禁放宽）：
/// - 若句柄已锁定 `recorded_reap_bound`（例如提前退出回收瞬间记录），必须原样保留，严禁被更晚墙钟覆盖；
/// - 若 `root_exited_early == true`（调用方已提前回收根进程），严禁使用进入终止流程时的当前墙钟时间补写上界；
/// - 仅当 `!root_exited_early` 且当前终止流程内已实证根进程处于 `Matched` 态（`allow_capture_current_reap == true`），
///   并在本次回收后首次观测到 `DefinitelyExited | Changed` 时，才允许使用当前回收时刻锁定上界。
#[allow(dead_code)]
pub(super) fn resolve_effective_reap_wall_bound(
    recorded_reap_bound: Option<ProcessStartTime>,
    root_exited_early: bool,
    allow_capture_current_reap: bool,
    root_identity: ProcessIdentityState,
    current_reap_wall_candidate: Option<ProcessStartTime>,
) -> Option<ProcessStartTime> {
    if recorded_reap_bound.is_some() {
        return recorded_reap_bound;
    }
    if root_exited_early || !allow_capture_current_reap {
        return None;
    }
    if matches!(
        root_identity,
        ProcessIdentityState::DefinitelyExited | ProcessIdentityState::Changed
    ) {
        current_reap_wall_candidate
    } else {
        None
    }
}

/// 判定 macOS SIP 剥离 `envp` 兜底候选是否满足全部严格准入条件：
/// 仅在 `root_identity == DefinitelyExited && row.pgid == root_pid && row.pid != root_pid && env_stripped`
/// 且候选与当前进程同 UID、且首次发现时的 `cand_start` 严格满足 `root_start <= cand_start <= root_reap_wall_bound` 时放行。
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(super) fn can_admit_macos_sip_stripped_candidate(
    root_identity: ProcessIdentityState,
    row: PsTreeRow,
    root_pid: u32,
    env_stripped: bool,
    cand_uid: Option<u32>,
    self_uid: u32,
    cand_start: ProcessStartTime,
    root_start: Option<ProcessStartTime>,
    root_reap_wall_bound: Option<ProcessStartTime>,
) -> bool {
    if root_identity != ProcessIdentityState::DefinitelyExited {
        return false;
    }
    if row.pid <= 1 || row.pid == root_pid || row.pgid != root_pid {
        return false;
    }
    if !env_stripped {
        return false;
    }
    if cand_uid != Some(self_uid) {
        return false;
    }
    let (Some(lower), Some(upper)) = (root_start, root_reap_wall_bound) else {
        return false;
    };
    cand_start.is_within_root_lifetime_bounds(lower, upper)
}

/// POSIX 根进程组退出确认结果（供 `check_all_targets_exited` 与跨平台单测共用）
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum RootPgidExitCheck {
    /// 根进程组已确认无存活成员（或因安全边界不探测自身进程组）
    Exited,
    /// 根身份已匹配且进程组仍有活跃成员，属已知待终止成员
    StillAliveOwned,
    /// 无法确认根进程组已清空（根已退出/复用但 PGID 仍存活、根身份无法核验、或探活失败），严禁放行 `ConfirmedExited`
    Unconfirmed(String),
}

/// 结合根进程四态身份与 `probe_pgid_alive(root_pid)` 评估根进程组退出状态：
/// - 绝不在根已退出（`DefinitelyExited`）或 PID 复用（`Changed`）时直接跳过 PGID 探活当 `false` 放行；
/// - 凡无法证明归属但 `probe_pgid_alive(root_pid) == Ok(true)` 的场景严禁发信号，必须返回 `Unconfirmed` 阻断 `ConfirmedExited`。
#[allow(dead_code)]
pub(super) fn evaluate_root_pgid_exit_state(
    root_pid: u32,
    self_pid: u32,
    own_pgid: Option<u32>,
    root_identity: ProcessIdentityState,
    probe_pgid: impl FnOnce() -> Result<bool, String>,
) -> RootPgidExitCheck {
    if root_pid <= 1 || root_pid == self_pid || own_pgid == Some(root_pid) {
        return RootPgidExitCheck::Exited;
    }
    match root_identity {
        ProcessIdentityState::Matched => match probe_pgid() {
            Ok(false) => RootPgidExitCheck::Exited,
            Ok(true) => RootPgidExitCheck::StillAliveOwned,
            Err(err) => RootPgidExitCheck::Unconfirmed(err),
        },
        ProcessIdentityState::DefinitelyExited => match probe_pgid() {
            Ok(false) => RootPgidExitCheck::Exited,
            Ok(true) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} exited, but process group {root_pid} still has live member(s) whose ownership cannot be proven"
            )),
            Err(err) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} exited, and probing process group {root_pid} failed: {err}"
            )),
        },
        ProcessIdentityState::Changed => match probe_pgid() {
            Ok(false) => RootPgidExitCheck::Exited,
            Ok(true) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} was reused, while process group {root_pid} still has live member(s); refusing to signal or confirm exit"
            )),
            Err(err) => RootPgidExitCheck::Unconfirmed(format!(
                "root process pid {root_pid} was reused, and probing process group {root_pid} failed: {err}"
            )),
        },
        ProcessIdentityState::Unverifiable => RootPgidExitCheck::Unconfirmed(format!(
            "unable to verify root process pid {root_pid} identity"
        )),
    }
}
