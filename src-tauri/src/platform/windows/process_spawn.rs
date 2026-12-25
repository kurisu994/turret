//! Windows 命令行构造、挂起态 Job Object 绑定与受监管同步子进程封装

use super::super::env::build_windows_env_block_from_wide;
use super::ffi::{
    os_str_to_wide_no_nul, os_str_to_wide_nul, query_windows_system_directory,
    AssignProcessToJobObject, AttrListGuard, CreateFileW, CreatePipe, CreateProcessW,
    GetExitCodeProcess, InitializeProcThreadAttributeList, OwnedWinHandle, ProcessInformation,
    ResumeThread, SecurityAttributes, SetHandleInformation, StartupInfoExW, StartupInfoW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, WinHandle, WindowsJobHandle,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER,
    EXTENDED_STARTUPINFO_PRESENT, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GENERIC_READ, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, OPEN_EXISTING,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use super::process_tree::OsProcessTreeState;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::os::windows::process::ExitStatusExt;

static SPAWN_HANDLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn push_windows_quoted_arg(out: &mut Vec<u16>, units: &[u16]) {
    out.push(b'"' as u16);
    let mut backslashes = 0usize;
    for &u in units {
        if u == b'\\' as u16 {
            backslashes += 1;
            out.push(u);
        } else if u == b'"' as u16 {
            for _ in 0..=backslashes {
                out.push(b'\\' as u16);
            }
            out.push(u);
            backslashes = 0;
        } else {
            backslashes = 0;
            out.push(u);
        }
    }
    for _ in 0..backslashes {
        out.push(b'\\' as u16);
    }
    out.push(b'"' as u16);
}

fn build_windows_command_line(cmd: &std::process::Command) -> std::io::Result<Vec<u16>> {
    let mut out = Vec::new();
    let prog_wide = os_str_to_wide_no_nul(cmd.get_program())?;
    if prog_wide.contains(&(b'"' as u16)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Windows executable path contains embedded quote",
        ));
    }
    let prog_needs_quotes = prog_wide.is_empty()
        || prog_wide
            .iter()
            .any(|&u| u == b' ' as u16 || u == b'\t' as u16);
    if prog_needs_quotes {
        push_windows_quoted_arg(&mut out, &prog_wide);
    } else {
        out.extend_from_slice(&prog_wide);
    }

    for arg in cmd.get_args() {
        out.push(b' ' as u16);
        let arg_wide = os_str_to_wide_no_nul(arg)?;
        let needs_quotes = arg_wide.is_empty()
            || arg_wide
                .iter()
                .any(|&u| u == b' ' as u16 || u == b'\t' as u16 || u == b'"' as u16);
        if needs_quotes {
            push_windows_quoted_arg(&mut out, &arg_wide);
        } else {
            out.extend_from_slice(&arg_wide);
        }
    }
    out.push(0);
    Ok(out)
}

fn build_windows_environment_block(
    cmd: &std::process::Command,
    env_cleared: bool,
) -> std::io::Result<(Vec<u16>, Option<std::ffi::OsString>)> {
    use std::os::windows::ffi::OsStringExt;

    let parent_env: Vec<(Vec<u16>, Vec<u16>)> = if env_cleared {
        Vec::new()
    } else {
        std::env::vars_os()
            .filter_map(|(k, v)| {
                let k_w = os_str_to_wide_no_nul(&k).ok()?;
                let v_w = os_str_to_wide_no_nul(&v).ok()?;
                Some((k_w, v_w))
            })
            .collect()
    };

    let mut cmd_env = Vec::new();
    for (k, v_opt) in cmd.get_envs() {
        let k_w = os_str_to_wide_no_nul(k)?;
        let v_w = v_opt.map(os_str_to_wide_no_nul).transpose()?;
        cmd_env.push((k_w, v_w));
    }

    let (block, effective_path_wide) =
        build_windows_env_block_from_wide(parent_env, cmd_env, env_cleared)?;
    let effective_path = effective_path_wide.map(|v_w| std::ffi::OsString::from_wide(&v_w));
    Ok((block, effective_path))
}

fn resolve_windows_program_path(
    program: &std::ffi::OsStr,
    cwd: Option<&std::path::Path>,
    effective_path: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    let prog_wide: Vec<u16> = program.encode_wide().collect();
    let has_sep_or_drive = prog_wide
        .iter()
        .any(|&u| u == b'/' as u16 || u == b'\\' as u16 || u == b':' as u16);
    if has_sep_or_drive {
        let prog_path = std::path::Path::new(program);
        let candidate = if prog_path.is_relative() {
            match cwd {
                Some(dir) => dir.join(prog_path),
                None => prog_path.to_path_buf(),
            }
        } else {
            prog_path.to_path_buf()
        };
        if std::fs::metadata(&candidate).is_ok_and(|m| m.is_file()) {
            return Some(candidate);
        }
        if candidate.extension().is_none() {
            let mut with_exe = candidate.into_os_string();
            with_exe.push(".exe");
            let exe_path = std::path::PathBuf::from(with_exe);
            if std::fs::metadata(&exe_path).is_ok_and(|m| m.is_file()) {
                return Some(exe_path);
            }
        }
        return None;
    }

    let has_dot = prog_wide.contains(&(b'.' as u16));
    let mut search_dirs: Vec<std::path::PathBuf> = effective_path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    if let Ok((system32_dir, _)) = query_windows_system_directory() {
        search_dirs.push(system32_dir);
    }
    for dir in search_dirs {
        let direct = dir.join(program);
        if std::fs::metadata(&direct).is_ok_and(|m| m.is_file()) {
            return Some(direct);
        }
        if !has_dot {
            let mut with_exe = std::ffi::OsString::from(program);
            with_exe.push(".exe");
            let exe_path = dir.join(with_exe);
            if std::fs::metadata(&exe_path).is_ok_and(|m| m.is_file()) {
                return Some(exe_path);
            }
        }
    }
    None
}

pub(super) struct WindowsSpawnedProcess {
    pub(super) h_process: OwnedWinHandle,
    pub(super) pid: u32,
    pub(super) job: WindowsJobHandle,
    pub(super) stdout_file: std::fs::File,
    pub(super) stderr_file: std::fs::File,
}

pub(super) fn spawn_windows_suspended_and_assign_job(
    cmd: &std::process::Command,
    env_cleared: bool,
) -> std::io::Result<WindowsSpawnedProcess> {
    let job = WindowsJobHandle::create_kill_on_close()?;
    let (env_block, effective_path) = build_windows_environment_block(cmd, env_cleared)?;
    let app_name_wide = resolve_windows_program_path(
        cmd.get_program(),
        cmd.get_current_dir(),
        effective_path.as_deref(),
    )
    .map(|resolved| os_str_to_wide_nul(resolved.as_os_str()))
    .transpose()?;
    let mut cmd_line_wide = build_windows_command_line(cmd)?;
    let cwd_wide = cmd
        .get_current_dir()
        .map(|dir| os_str_to_wide_nul(dir.as_os_str()))
        .transpose()?;

    let non_inherit_sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: std::ptr::null_mut(),
        b_inherit_handle: 0,
    };
    let nul_wide: Vec<u16> = "\\\\.\\NUL\0".encode_utf16().collect();
    let raw_stdin = unsafe {
        CreateFileW(
            nul_wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &non_inherit_sa,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if raw_stdin.is_null() || raw_stdin == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let h_stdin = OwnedWinHandle(raw_stdin);

    let mut stdout_read_raw: WinHandle = std::ptr::null_mut();
    let mut stdout_write_raw: WinHandle = std::ptr::null_mut();
    if unsafe {
        CreatePipe(
            &mut stdout_read_raw,
            &mut stdout_write_raw,
            &non_inherit_sa,
            0,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let stdout_read = OwnedWinHandle(stdout_read_raw);
    let stdout_write = OwnedWinHandle(stdout_write_raw);

    let mut stderr_read_raw: WinHandle = std::ptr::null_mut();
    let mut stderr_write_raw: WinHandle = std::ptr::null_mut();
    if unsafe {
        CreatePipe(
            &mut stderr_read_raw,
            &mut stderr_write_raw,
            &non_inherit_sa,
            0,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let stderr_read = OwnedWinHandle(stderr_read_raw);
    let stderr_write = OwnedWinHandle(stderr_write_raw);

    let mut pi = ProcessInformation {
        h_process: std::ptr::null_mut(),
        h_thread: std::ptr::null_mut(),
        dw_process_id: 0,
        dw_thread_id: 0,
    };

    let create_result = {
        let _spawn_guard = SPAWN_HANDLE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        for h in [h_stdin.raw(), stdout_write.raw(), stderr_write.raw()] {
            let ok = unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }

        let mut handle_list: [WinHandle; 3] =
            [h_stdin.raw(), stdout_write.raw(), stderr_write.raw()];
        let mut attr_size: usize = 0;
        let size_ok = unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size)
        };
        if size_ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) || attr_size == 0 {
                return Err(err);
            }
        }
        let word_len = attr_size.div_ceil(std::mem::size_of::<usize>()).max(1);
        let mut attr_guard = AttrListGuard {
            storage: vec![0usize; word_len],
            initialized: false,
        };
        let list_ptr = attr_guard.storage.as_mut_ptr().cast::<std::ffi::c_void>();
        if unsafe { InitializeProcThreadAttributeList(list_ptr, 1, 0, &mut attr_size) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        attr_guard.initialized = true;

        let attr_ok = unsafe {
            UpdateProcThreadAttribute(
                list_ptr,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handle_list.as_mut_ptr().cast::<std::ffi::c_void>(),
                std::mem::size_of_val(&handle_list),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if attr_ok == 0 {
            return Err(std::io::Error::last_os_error());
        }

        let startup_info = StartupInfoExW {
            startup_info: StartupInfoW {
                cb: std::mem::size_of::<StartupInfoExW>() as u32,
                lp_reserved: std::ptr::null_mut(),
                lp_desktop: std::ptr::null_mut(),
                lp_title: std::ptr::null_mut(),
                dw_x: 0,
                dw_y: 0,
                dw_x_size: 0,
                dw_y_size: 0,
                dw_x_count_chars: 0,
                dw_y_count_chars: 0,
                dw_fill_attribute: 0,
                dw_flags: STARTF_USESTDHANDLES,
                w_show_window: 0,
                cb_reserved2: 0,
                lp_reserved2: std::ptr::null_mut(),
                h_std_input: h_stdin.raw(),
                h_std_output: stdout_write.raw(),
                h_std_error: stderr_write.raw(),
            },
            lp_attribute_list: list_ptr,
        };

        let creation_flags = CREATE_SUSPENDED
            | super::super::CREATE_NO_WINDOW
            | CREATE_UNICODE_ENVIRONMENT
            | EXTENDED_STARTUPINFO_PRESENT;

        let ok = unsafe {
            CreateProcessW(
                app_name_wide
                    .as_ref()
                    .map_or(std::ptr::null(), |v| v.as_ptr()),
                cmd_line_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                creation_flags,
                env_block.as_ptr(),
                cwd_wide.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                &startup_info,
                &mut pi,
            )
        };
        let res = if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        };
        drop(attr_guard);
        drop(h_stdin);
        drop(stdout_write);
        drop(stderr_write);
        res
    };
    create_result?;

    let h_process = OwnedWinHandle(pi.h_process);
    let h_thread = OwnedWinHandle(pi.h_thread);

    if unsafe { AssignProcessToJobObject(job.handle, h_process.raw()) } == 0 {
        let err = std::io::Error::last_os_error();
        unsafe {
            let _ = TerminateProcess(h_process.raw(), 1);
        }
        return Err(err);
    }

    if unsafe { ResumeThread(h_thread.raw()) } == u32::MAX {
        let err = std::io::Error::last_os_error();
        unsafe {
            let _ = TerminateProcess(h_process.raw(), 1);
        }
        return Err(err);
    }
    drop(h_thread);

    let stdout_file = unsafe { std::fs::File::from_raw_handle(stdout_read.into_raw()) };
    let stderr_file = unsafe { std::fs::File::from_raw_handle(stderr_read.into_raw()) };

    Ok(WindowsSpawnedProcess {
        h_process,
        pid: pi.dw_process_id,
        job,
        stdout_file,
        stderr_file,
    })
}

pub(super) fn try_wait_win_handle(
    h_process: WinHandle,
    cached: &mut Option<std::process::ExitStatus>,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    if let Some(status) = *cached {
        return Ok(Some(status));
    }
    let wait_rc = unsafe { WaitForSingleObject(h_process, 0) };
    if wait_rc == WAIT_OBJECT_0 {
        let mut code: u32 = 0;
        if unsafe { GetExitCodeProcess(h_process, &mut code) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let status = std::process::ExitStatus::from_raw(code);
        *cached = Some(status);
        Ok(Some(status))
    } else if wait_rc == WAIT_TIMEOUT {
        Ok(None)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(super) fn kill_win_handle(
    h_process: WinHandle,
    cached: &Option<std::process::ExitStatus>,
) -> std::io::Result<()> {
    if cached.is_some() || unsafe { WaitForSingleObject(h_process, 0) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    if unsafe { TerminateProcess(h_process, 1) } != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
        && unsafe { WaitForSingleObject(h_process, 0) } == WAIT_OBJECT_0
    {
        return Ok(());
    }
    Err(err)
}

#[allow(dead_code)]
pub(crate) struct OsSupervisedStdChild {
    h_process: OwnedWinHandle,
    pid: u32,
    stdout_file: Option<std::fs::File>,
    stderr_file: Option<std::fs::File>,
    exit_status: Option<std::process::ExitStatus>,
}

#[allow(dead_code)]
pub(crate) fn spawn_supervised_std(
    mut cmd: std::process::Command,
    _token: super::super::ProcessTreeToken,
) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
    let env_cleared = super::super::is_command_env_cleared(&mut cmd);
    let spawned = spawn_windows_suspended_and_assign_job(&cmd, env_cleared)?;
    let state = OsProcessTreeState::from_assigned_job(spawned.pid, spawned.job);
    let child = OsSupervisedStdChild {
        h_process: spawned.h_process,
        pid: spawned.pid,
        stdout_file: Some(spawned.stdout_file),
        stderr_file: Some(spawned.stderr_file),
        exit_status: None,
    };
    Ok((child, state))
}

#[allow(dead_code)]
impl OsSupervisedStdChild {
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
        self.stdout_file.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
        self.stderr_file.take()
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        try_wait_win_handle(self.h_process.raw(), &mut self.exit_status)
    }

    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        kill_win_handle(self.h_process.raw(), &self.exit_status)
    }
}
