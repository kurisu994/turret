//! POSIX 后代展开、Windows 系统目录与平台进程探测输出分类

use super::*;

/// 展开受监管 POSIX 后代 PID 集合：
/// 仅当 `root_identity == ProcessIdentityState::Matched` 时才允许以数字 `root_pid` 或 `pgid == root_pid` 展开；
/// 若根已退出、已被 PID 复用或无法核验，禁止以该数字 PID/PGID 展开，仅以经双因子高熵令牌验证的 `env_matched_pids` 展开。
#[allow(dead_code)]
pub(super) fn compute_posix_descendants(
    rows: &[PsTreeRow],
    env_matched_pids: &[u32],
    root_pid: u32,
    root_identity: ProcessIdentityState,
    self_pid: u32,
    own_pgid: Option<u32>,
) -> Vec<u32> {
    let mut by_pid = std::collections::HashMap::with_capacity(rows.len());
    let mut children_by_ppid: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::new();
    for &row in rows {
        by_pid.insert(row.pid, row);
        children_by_ppid.entry(row.ppid).or_default().push(row.pid);
    }

    let mut matched = std::collections::BTreeSet::new();
    let mut queue = std::collections::VecDeque::new();

    if root_identity == ProcessIdentityState::Matched {
        if root_pid > 1 && root_pid != self_pid && own_pgid != Some(root_pid) {
            queue.push_back(root_pid);
        }

        for &row in rows {
            if row.pid > 1
                && row.pid != self_pid
                && own_pgid != Some(row.pgid)
                && row.pgid == root_pid
                && matched.insert(row.pid)
            {
                queue.push_back(row.pid);
            }
        }
    }

    for &pid in env_matched_pids {
        if pid <= 1 || pid == self_pid || pid == root_pid {
            continue;
        }
        if let Some(row) = by_pid.get(&pid) {
            if own_pgid == Some(row.pgid) {
                continue;
            }
        }
        if matched.insert(pid) {
            queue.push_back(pid);
        }
    }

    while let Some(parent_pid) = queue.pop_front() {
        if let Some(children) = children_by_ppid.get(&parent_pid) {
            for &child_pid in children {
                if child_pid <= 1 || child_pid == self_pid || child_pid == root_pid {
                    continue;
                }
                if let Some(row) = by_pid.get(&child_pid) {
                    if own_pgid == Some(row.pgid) {
                        continue;
                    }
                }
                if matched.insert(child_pid) {
                    queue.push_back(child_pid);
                }
            }
        }
    }

    matched.remove(&root_pid);
    matched.into_iter().collect()
}

/// 判断 POSIX 文件/目录权限位是否具备 world-writable 标志（`mode & 0o002 != 0`）
#[allow(dead_code)]
pub(super) fn is_unix_mode_world_writable(mode: u32) -> bool {
    (mode & 0o002) != 0
}

/// 校验并规范化 Windows `SystemRoot` 环境变量：
/// 缺失或为空时缺省 `C:\Windows`；显式指定时必须是本地 ASCII 盘符绝对路径且禁止包含控制字符、UNC 前缀或 `..` 目录穿越段。
#[allow(dead_code)]
pub(super) fn parse_windows_system_root(raw: Option<&str>) -> Result<String, String> {
    const DEFAULT_SYSTEM_ROOT: &str = r"C:\Windows";
    let Some(value) = raw else {
        return Ok(DEFAULT_SYSTEM_ROOT.to_string());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_SYSTEM_ROOT.to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("SystemRoot 环境变量包含非法控制字符".to_string());
    }
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive_prefix {
        return Err(format!(
            "SystemRoot 环境变量不是受信任的本地驱动器绝对路径: '{trimmed}'"
        ));
    }
    if trimmed.split(['\\', '/']).any(|seg| seg == "..") {
        return Err(format!(
            "SystemRoot 环境变量不允许包含上级目录穿越段 '..': '{trimmed}'"
        ));
    }
    let normalized = trimmed.replace('/', "\\");
    let without_trailing = normalized.trim_end_matches('\\');
    if without_trailing.len() == 2 && without_trailing.as_bytes()[1] == b':' {
        Ok(format!("{without_trailing}\\"))
    } else {
        Ok(without_trailing.to_string())
    }
}

/// 基于 `SystemRoot` 环境变量值构造严格校验后的 Windows `System32` 目录路径字符串
#[allow(dead_code)]
pub(super) fn build_windows_system32_path_checked(raw: Option<&str>) -> Result<String, String> {
    let root = parse_windows_system_root(raw)?;
    if root.ends_with('\\') {
        Ok(format!("{root}System32"))
    } else {
        Ok(format!("{root}\\System32"))
    }
}

/// 基于 `SystemRoot` 环境变量值构造受信任 Windows `System32` 目录（非法值安全回退至 `C:\Windows\System32`）
#[allow(dead_code)]
pub(super) fn build_windows_system32_path_fallback(raw: Option<&str>) -> String {
    build_windows_system32_path_checked(raw).unwrap_or_else(|_| r"C:\Windows\System32".to_string())
}

/// Win32 `GetSystemDirectoryW` 宽字符缓冲区安全上限（匹配 Win32 扩展路径上限 32767 + NUL）
#[allow(dead_code)]
pub(super) const MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN: usize = 32_768;

/// 通过可注入的 Win32 宽字符目录查询回调执行动态扩容、截断校验与错误返回
#[allow(dead_code)]
pub(super) fn query_windows_system_directory_wide_with(
    initial_cap: usize,
    mut query_fn: impl FnMut(&mut [u16]) -> Result<u32, String>,
) -> Result<Vec<u16>, String> {
    let mut cap = initial_cap.clamp(1, MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN);
    for _ in 0..4 {
        let mut buf = vec![0u16; cap];
        let written = query_fn(&mut buf)?;
        if written == 0 {
            return Err("Win32 GetSystemDirectoryW 返回空长度".to_string());
        }
        let written_usize = written as usize;
        if written_usize < buf.len() {
            if buf[written_usize] != 0 {
                return Err(
                    "Win32 GetSystemDirectoryW 输出缺少 NUL 终止符，疑似发生截断".to_string(),
                );
            }
            let slice = &buf[..written_usize];
            if slice.is_empty() || slice.contains(&0) {
                return Err("Win32 GetSystemDirectoryW 返回包含嵌入 NUL 的非法系统目录".to_string());
            }
            return Ok(slice.to_vec());
        }
        // written >= buf.len() 表示缓冲区不足或可能截断；按所需长度 + 1 动态扩容重试
        let next_cap = written_usize.saturating_add(1);
        if next_cap > MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN {
            return Err(format!(
                "Win32 GetSystemDirectoryW 所需缓冲区长度 {next_cap} 超过安全上限 {MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN}"
            ));
        }
        cap = next_cap;
    }
    Err("Win32 GetSystemDirectoryW 在多次动态扩容后仍发生缓冲区不足或截断".to_string())
}

/// 校验并规范化 Win32 `GetSystemDirectoryW` 返回的 UTF-16 系统目录，返回 `(system32_dir, windows_root_dir)`
#[allow(dead_code)]
pub(super) fn parse_windows_system_directory(
    raw_wide: &[u16],
) -> Result<(String, Option<String>), String> {
    if raw_wide.is_empty() {
        return Err("Win32 GetSystemDirectoryW 返回空系统目录路径".to_string());
    }
    if raw_wide.contains(&0) {
        return Err("Win32 GetSystemDirectoryW 系统目录路径包含嵌入 NUL".to_string());
    }
    let decoded = String::from_utf16(raw_wide)
        .map_err(|_| "Win32 GetSystemDirectoryW 返回非法 UTF-16 系统目录路径".to_string())?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return Err("Win32 GetSystemDirectoryW 返回纯空白系统目录路径".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Win32 GetSystemDirectoryW 返回包含控制字符的非法路径".to_string());
    }
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive_prefix {
        return Err(format!(
            "Win32 GetSystemDirectoryW 返回非本地驱动器绝对路径: '{trimmed}'"
        ));
    }
    if trimmed.split(['\\', '/']).any(|seg| seg == "..") {
        return Err(format!(
            "Win32 GetSystemDirectoryW 返回路径不允许包含 '..': '{trimmed}'"
        ));
    }
    let normalized = trimmed.replace('/', "\\");
    let without_trailing = normalized.trim_end_matches('\\');
    let system_dir = if without_trailing.len() == 2 && without_trailing.as_bytes()[1] == b':' {
        format!("{without_trailing}\\")
    } else {
        without_trailing.to_string()
    };

    let windows_root = system_dir.rfind('\\').and_then(|idx| {
        if idx <= 2 {
            None
        } else {
            Some(system_dir[..idx].to_string())
        }
    });
    Ok((system_dir, windows_root))
}

#[allow(dead_code)]
pub(super) fn classify_unix_kill_output(
    output: &std::process::Output,
) -> std::io::Result<ProcessSignalOutcome> {
    if output.status.success() {
        return Ok(ProcessSignalOutcome::Signaled);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such process") || lower.contains("esrch") {
        return Ok(ProcessSignalOutcome::AlreadyExited);
    }
    if lower.contains("operation not permitted") || lower.contains("eperm") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("/bin/kill permission denied: {}", stderr.trim()),
        ));
    }
    Err(std::io::Error::other(format!(
        "/bin/kill failed with {:?}: {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[allow(dead_code)]
pub(super) fn classify_unix_probe_output(output: &std::process::Output) -> std::io::Result<bool> {
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such process") || lower.contains("esrch") {
        return Ok(false);
    }
    if lower.contains("operation not permitted") || lower.contains("eperm") {
        return Ok(true);
    }
    Err(std::io::Error::other(format!(
        "/bin/kill -0 failed with {:?}: {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[allow(dead_code)]
pub(super) fn classify_windows_taskkill_output(
    output: &std::process::Output,
) -> std::io::Result<ProcessSignalOutcome> {
    if output.status.success() {
        return Ok(ProcessSignalOutcome::Signaled);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lower_err = stderr.to_ascii_lowercase();
    let lower_out = stdout.to_ascii_lowercase();
    if output.status.code() == Some(128)
        || lower_err.contains("not found")
        || lower_err.contains("no running instance")
        || lower_out.contains("not found")
        || lower_out.contains("no running instance")
    {
        return Ok(ProcessSignalOutcome::AlreadyExited);
    }
    Err(std::io::Error::other(format!(
        "taskkill failed with {:?}: {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[allow(dead_code)]
pub(super) fn classify_windows_tasklist_output(
    pid: u32,
    output: &std::process::Output,
) -> std::io::Result<bool> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(std::io::Error::other(format!(
            "tasklist failed with {:?}: {}",
            output.status.code(),
            stderr.trim()
        )));
    }
    let pid_str = pid.to_string();
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.split_whitespace().any(|token| token == pid_str))
}
