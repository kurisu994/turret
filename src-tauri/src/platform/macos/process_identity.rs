//! macOS 进程身份探测、信号原语、KERN_PROCARGS2 令牌检查与后代快照

use super::super::env::{
    parse_macos_procargs2_env_stripped, parse_macos_procargs2_has_tree_tokens,
};
use super::super::process_io::run_command_output_bounded;
use super::super::process_probe::compute_posix_descendants;
use super::super::process_tree_identity::{
    can_admit_macos_sip_stripped_candidate, classify_process_identity_state, parse_ps_tree_output,
    verify_candidate_descendant_identity, CandidateIdentityCheck, ProcessStartTime,
};
use super::ffi::{
    geteuid, getpgid, getpgrp, kill, proc_pidinfo, sysctl, ProcBsdInfo, CTL_KERN, ENOMEM, EPERM,
    ESRCH, KERN_PROCARGS2, PROC_PIDTBSDINFO,
};

fn read_proc_bsd_info(pid: u32) -> Option<ProcBsdInfo> {
    let raw_pid = std::ffi::c_int::try_from(pid).ok()?;
    if raw_pid <= 0 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<ProcBsdInfo>::zeroed();
    let expected_size = std::mem::size_of::<ProcBsdInfo>() as std::ffi::c_int;
    let rc = unsafe {
        proc_pidinfo(
            raw_pid,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<std::ffi::c_void>(),
            expected_size,
        )
    };
    if rc != expected_size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid {
        return None;
    }
    Some(info)
}

pub(super) fn read_process_start_time(pid: u32) -> Option<ProcessStartTime> {
    let info = read_proc_bsd_info(pid)?;
    Some(ProcessStartTime::MacOs {
        sec: info.pbi_start_tvsec,
        usec: info.pbi_start_tvusec,
    })
}

pub(super) fn current_wall_start_time() -> Option<ProcessStartTime> {
    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(ProcessStartTime::MacOs {
        sec: dur.as_secs(),
        usec: u64::from(dur.subsec_micros()),
    })
}

pub(in super::super) fn sample_reap_bound() -> Option<ProcessStartTime> {
    current_wall_start_time()
}

pub(super) fn current_pgrp() -> Option<u32> {
    let pg = unsafe { getpgrp() };
    (pg > 0).then_some(pg as u32)
}

pub(super) fn getpgid_checked(pid: u32) -> Option<u32> {
    let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
        return None;
    };
    if raw_pid <= 0 {
        return None;
    }
    let pg = unsafe { getpgid(raw_pid) };
    (pg > 0).then_some(pg as u32)
}

fn send_signal_raw(
    target: std::ffi::c_int,
    sig: std::ffi::c_int,
) -> std::io::Result<super::super::ProcessSignalOutcome> {
    let rc = unsafe { kill(target, sig) };
    if rc == 0 {
        return Ok(super::super::ProcessSignalOutcome::Signaled);
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(ESRCH) => Ok(super::super::ProcessSignalOutcome::AlreadyExited),
        Some(EPERM) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("kill({target}, {sig}) permission denied: {err}"),
        )),
        _ => Err(err),
    }
}

pub(super) fn send_signal_pgid(
    pgid: u32,
    sig: std::ffi::c_int,
) -> std::io::Result<super::super::ProcessSignalOutcome> {
    let raw = std::ffi::c_int::try_from(pgid)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int"))?;
    if raw <= 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to signal PGID <= 1",
        ));
    }
    send_signal_raw(-raw, sig)
}

pub(super) fn send_signal_pid(
    pid: u32,
    sig: std::ffi::c_int,
) -> std::io::Result<super::super::ProcessSignalOutcome> {
    let raw = std::ffi::c_int::try_from(pid)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int"))?;
    if raw <= 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to signal PID <= 1",
        ));
    }
    send_signal_raw(raw, sig)
}

fn probe_raw(target: std::ffi::c_int) -> std::io::Result<bool> {
    let rc = unsafe { kill(target, 0) };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(ESRCH) => Ok(false),
        Some(EPERM) => Ok(true),
        _ => Err(err),
    }
}

pub(super) fn probe_pgid_alive(pgid: u32) -> std::io::Result<bool> {
    let raw = std::ffi::c_int::try_from(pgid)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int"))?;
    if raw <= 1 {
        return Ok(false);
    }
    probe_raw(-raw)
}

pub(super) fn probe_pid_alive(pid: u32) -> std::io::Result<bool> {
    let raw = std::ffi::c_int::try_from(pid)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int"))?;
    if raw <= 1 {
        return Ok(false);
    }
    probe_raw(raw)
}

pub(super) fn query_process_identity_state(
    pid: u32,
    recorded_start: Option<ProcessStartTime>,
) -> super::super::ProcessIdentityState {
    let initial_alive = probe_pid_alive(pid).map_err(|_| ());
    if initial_alive != Ok(true) {
        return classify_process_identity_state(initial_alive, recorded_start, None);
    }
    if let Some(current_start) = read_process_start_time(pid) {
        return classify_process_identity_state(Ok(true), recorded_start, Some(current_start));
    }
    // 读取启动时间失败后复查内核存活态：仅当内核明确返回 ESRCH（Ok(false)）才判定 DefinitelyExited；
    // 进程仍存活或探活出错一律保留为 Unverifiable，严禁折叠为已退出。
    let recheck_alive = probe_pid_alive(pid).map_err(|_| ());
    classify_process_identity_state(recheck_alive, recorded_start, None)
}

fn macos_pid_has_tree_tokens(pid: u32, token: &super::super::ProcessTreeToken) -> bool {
    if token.tree_id.is_empty() || token.nonce.is_empty() {
        return false;
    }
    let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
        return false;
    };
    if raw_pid <= 1 {
        return false;
    }
    let mut mib = [CTL_KERN, KERN_PROCARGS2, raw_pid];
    let mut size: usize = 0;
    let rc = unsafe {
        sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return false;
    }
    let mut buf_size = size;
    for attempt in 0..2 {
        let mut buf = vec![0u8; buf_size];
        let mut actual_size = buf.len();
        let rc2 = unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                &mut actual_size,
                std::ptr::null(),
                0,
            )
        };
        if rc2 == 0 {
            let used = actual_size.min(buf.len());
            buf.truncate(used);
            return parse_macos_procargs2_has_tree_tokens(&buf, &token.tree_id, &token.nonce);
        }
        let err = std::io::Error::last_os_error();
        if attempt == 0 && err.raw_os_error() == Some(ENOMEM) {
            buf_size = buf_size.saturating_mul(2).max(4096);
            continue;
        }
        return false;
    }
    false
}

fn snapshot_ps_tree_rows(
    timeout: std::time::Duration,
) -> std::io::Result<Vec<super::super::PsTreeRow>> {
    let tree_cmd = {
        let mut c = std::process::Command::new("/bin/ps");
        c.args(["-ax", "-o", "pid=,ppid=,pgid="])
            .env("LC_ALL", "C")
            .env("LANG", "C");
        c
    };
    let tree_out = run_command_output_bounded(tree_cmd, timeout)?;
    if !tree_out.status.success() {
        return Err(std::io::Error::other(format!(
            "ps -ax failed with {:?}",
            tree_out.status.code()
        )));
    }
    Ok(parse_ps_tree_output(&tree_out.stdout))
}

fn macos_pid_env_stripped(pid: u32) -> bool {
    let Ok(raw_pid) = std::ffi::c_int::try_from(pid) else {
        return false;
    };
    if raw_pid <= 1 {
        return false;
    }
    let mut mib = [CTL_KERN, KERN_PROCARGS2, raw_pid];
    let mut size: usize = 0;
    let rc = unsafe {
        sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return false;
    }
    let mut buf_size = size;
    for attempt in 0..2 {
        let mut buf = vec![0u8; buf_size];
        let mut actual_size = buf.len();
        let rc2 = unsafe {
            sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                &mut actual_size,
                std::ptr::null(),
                0,
            )
        };
        if rc2 == 0 {
            let used = actual_size.min(buf.len());
            return parse_macos_procargs2_env_stripped(&buf[..used]);
        }
        let err = std::io::Error::last_os_error();
        if attempt == 0 && err.raw_os_error() == Some(ENOMEM) {
            buf_size = buf_size.saturating_mul(2).max(4096);
            continue;
        }
        return false;
    }
    false
}

pub(super) fn snapshot_descendants_with_identity(
    root_pid: u32,
    root_identity: super::super::ProcessIdentityState,
    root_start_bound: Option<ProcessStartTime>,
    root_exact_start: Option<ProcessStartTime>,
    root_reap_wall_bound: Option<ProcessStartTime>,
    token: &super::super::ProcessTreeToken,
    timeout: std::time::Duration,
) -> std::io::Result<Vec<(u32, ProcessStartTime)>> {
    let Some(root_start) = root_start_bound else {
        return Ok(Vec::new());
    };
    let rows = snapshot_ps_tree_rows(timeout)?;
    let self_pid = std::process::id();
    let own_pgid = current_pgrp();
    let self_euid = unsafe { geteuid() };
    let has_token = !token.tree_id.is_empty() && !token.nonce.is_empty();
    let mut env_pids = Vec::new();
    let mut discovered_starts = std::collections::HashMap::new();

    for &row in &rows {
        if row.pid <= 1 || row.pid == self_pid || own_pgid == Some(row.pgid) {
            continue;
        }
        let Some(bsd_info) = read_proc_bsd_info(row.pid) else {
            continue;
        };
        let cand_start = ProcessStartTime::MacOs {
            sec: bsd_info.pbi_start_tvsec,
            usec: bsd_info.pbi_start_tvusec,
        };
        // 冻结首次发现候选时读取的 cand_start，严禁在后续过滤阶段丢弃并重读覆盖基线；
        // 即使早于根进程也先记录基线，避免后续 ppid/pgid 候选因缺失基线被误判为 Unverifiable
        discovered_starts.insert(row.pid, cand_start);
        if !cand_start.is_not_older_than_root(root_start) {
            continue;
        }

        let token_matched = has_token && macos_pid_has_tree_tokens(row.pid, token);
        let sip_eligible_prefilter = !token_matched
            && root_identity == super::super::ProcessIdentityState::DefinitelyExited
            && row.pgid == root_pid
            && row.pid != root_pid
            && bsd_info.pbi_pgid == root_pid
            && bsd_info.pbi_uid == self_euid
            && matches!(
                (root_exact_start, root_reap_wall_bound),
                (Some(lower), Some(upper))
                    if cand_start.is_within_root_lifetime_bounds(lower, upper)
            );
        let sip_matched = sip_eligible_prefilter
            && can_admit_macos_sip_stripped_candidate(
                root_identity,
                row,
                root_pid,
                macos_pid_env_stripped(row.pid),
                Some(bsd_info.pbi_uid),
                self_euid,
                cand_start,
                root_exact_start,
                root_reap_wall_bound,
            );

        if (token_matched || sip_matched) && read_process_start_time(row.pid) == Some(cand_start) {
            env_pids.push(row.pid);
        }
    }

    let candidates = compute_posix_descendants(
        &rows,
        &env_pids,
        root_pid,
        root_identity,
        self_pid,
        own_pgid,
    );
    let mut filtered = Vec::with_capacity(candidates.len());
    for pid in candidates {
        if pid <= 1 || pid == self_pid {
            continue;
        }
        let Some(pg) = getpgid_checked(pid) else {
            continue;
        };
        if own_pgid == Some(pg) {
            continue;
        }
        let first_start = discovered_starts.get(&pid).copied();
        let (probe_alive, current_start) = match read_process_start_time(pid) {
            Some(ts) => (Ok(true), Some(ts)),
            None => match probe_pid_alive(pid) {
                Ok(false) => (Ok(false), None),
                Ok(true) => (Ok(true), None),
                Err(err) => return Err(err),
            },
        };
        match verify_candidate_descendant_identity(
            first_start,
            probe_alive,
            current_start,
            root_start,
        ) {
            CandidateIdentityCheck::Keep(baseline_start) => {
                filtered.push((pid, baseline_start));
            }
            CandidateIdentityCheck::Skip => continue,
            CandidateIdentityCheck::Unverifiable => {
                return Err(std::io::Error::other(format!(
                    "unable to verify candidate descendant process pid {pid} identity"
                )));
            }
        }
    }
    Ok(filtered)
}

/// 仅在尚未锁定回收上界时单调写入一次，严禁以更晚时刻覆盖或放宽上界
pub(super) fn record_reap_bound_once(
    slot: &std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
    bound: Option<ProcessStartTime>,
) {
    let Some(ts) = bound else {
        return;
    };
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_none() {
        *guard = Some(ts);
    }
}
