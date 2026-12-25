//! Windows Win32 常量、C ABI 结构体、kernel32 FFI、RAII 句柄与 Job Object 封装

use super::super::process_probe::{
    parse_windows_system_directory, query_windows_system_directory_wide_with,
};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::RawHandle;

pub(super) type WinHandle = RawHandle;
pub(super) const INVALID_HANDLE_VALUE: WinHandle = (-1isize) as WinHandle;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS: u32 = 1;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
// PROCESS_SET_QUOTA (0x0100) | PROCESS_TERMINATE (0x0001) | SYNCHRONIZE (0x0010_0000)
const PROCESS_ASSIGN_JOB_ACCESS: u32 = 0x0010_0101;
pub(super) const CREATE_SUSPENDED: u32 = 0x0000_0004;
pub(super) const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
pub(super) const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
pub(super) const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
pub(super) const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
pub(super) const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
pub(super) const GENERIC_READ: u32 = 0x8000_0000;
pub(super) const FILE_SHARE_READ: u32 = 0x0000_0001;
pub(super) const FILE_SHARE_WRITE: u32 = 0x0000_0002;
pub(super) const OPEN_EXISTING: u32 = 3;
pub(super) const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
pub(super) const WAIT_OBJECT_0: u32 = 0;
pub(super) const WAIT_TIMEOUT: u32 = 0x0000_0102;
#[allow(dead_code)]
pub(super) const INFINITE: u32 = u32::MAX;
pub(super) const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
pub(super) const ERROR_ACCESS_DENIED: i32 = 5;

pub(super) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct JobObjectBasicAccountingInformation {
    total_user_time: i64,
    total_kernel_time: i64,
    this_period_total_user_time: i64,
    this_period_total_kernel_time: i64,
    total_page_fault_count: u32,
    total_processes: u32,
    active_processes: u32,
    total_terminated_processes: u32,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct SecurityAttributes {
    pub(super) n_length: u32,
    pub(super) lp_security_descriptor: *mut std::ffi::c_void,
    pub(super) b_inherit_handle: i32,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct StartupInfoW {
    pub(super) cb: u32,
    pub(super) lp_reserved: *mut u16,
    pub(super) lp_desktop: *mut u16,
    pub(super) lp_title: *mut u16,
    pub(super) dw_x: u32,
    pub(super) dw_y: u32,
    pub(super) dw_x_size: u32,
    pub(super) dw_y_size: u32,
    pub(super) dw_x_count_chars: u32,
    pub(super) dw_y_count_chars: u32,
    pub(super) dw_fill_attribute: u32,
    pub(super) dw_flags: u32,
    pub(super) w_show_window: u16,
    pub(super) cb_reserved2: u16,
    pub(super) lp_reserved2: *mut u8,
    pub(super) h_std_input: WinHandle,
    pub(super) h_std_output: WinHandle,
    pub(super) h_std_error: WinHandle,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct StartupInfoExW {
    pub(super) startup_info: StartupInfoW,
    pub(super) lp_attribute_list: *mut std::ffi::c_void,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct ProcessInformation {
    pub(super) h_process: WinHandle,
    pub(super) h_thread: WinHandle,
    pub(super) dw_process_id: u32,
    pub(super) dw_thread_id: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(lp_job_attributes: *mut std::ffi::c_void, lp_name: *const u16)
        -> WinHandle;
    fn SetInformationJobObject(
        h_job: WinHandle,
        job_object_information_class: u32,
        lp_job_object_information: *const std::ffi::c_void,
        cb_job_object_information_length: u32,
    ) -> i32;
    fn QueryInformationJobObject(
        h_job: WinHandle,
        job_object_information_class: u32,
        lp_job_object_information: *mut std::ffi::c_void,
        cb_job_object_information_length: u32,
        lp_return_length: *mut u32,
    ) -> i32;
    pub(super) fn AssignProcessToJobObject(h_job: WinHandle, h_process: WinHandle) -> i32;
    fn TerminateJobObject(h_job: WinHandle, u_exit_code: u32) -> i32;
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> WinHandle;
    fn CloseHandle(h_object: WinHandle) -> i32;
    pub(super) fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *const SecurityAttributes,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: WinHandle,
    ) -> WinHandle;
    pub(super) fn CreatePipe(
        h_read_pipe: *mut WinHandle,
        h_write_pipe: *mut WinHandle,
        lp_pipe_attributes: *const SecurityAttributes,
        n_size: u32,
    ) -> i32;
    pub(super) fn SetHandleInformation(h_object: WinHandle, dw_mask: u32, dw_flags: u32) -> i32;
    pub(super) fn InitializeProcThreadAttributeList(
        lp_attribute_list: *mut std::ffi::c_void,
        dw_attribute_count: u32,
        dw_flags: u32,
        lp_size: *mut usize,
    ) -> i32;
    pub(super) fn UpdateProcThreadAttribute(
        lp_attribute_list: *mut std::ffi::c_void,
        dw_flags: u32,
        attribute: usize,
        lp_value: *const std::ffi::c_void,
        cb_size: usize,
        lp_previous_value: *mut std::ffi::c_void,
        lp_return_size: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(lp_attribute_list: *mut std::ffi::c_void);
    pub(super) fn CreateProcessW(
        lp_application_name: *const u16,
        lp_command_line: *mut u16,
        lp_process_attributes: *const SecurityAttributes,
        lp_thread_attributes: *const SecurityAttributes,
        b_inherit_handles: i32,
        dw_creation_flags: u32,
        lp_environment: *const u16,
        lp_current_directory: *const u16,
        lp_startup_info: *const StartupInfoExW,
        lp_process_information: *mut ProcessInformation,
    ) -> i32;
    pub(super) fn ResumeThread(h_thread: WinHandle) -> u32;
    pub(super) fn TerminateProcess(h_process: WinHandle, u_exit_code: u32) -> i32;
    pub(super) fn WaitForSingleObject(h_handle: WinHandle, dw_milliseconds: u32) -> u32;
    #[allow(dead_code)]
    pub(super) fn WaitForMultipleObjects(
        n_count: u32,
        lp_handles: *const WinHandle,
        b_wait_all: i32,
        dw_milliseconds: u32,
    ) -> u32;
    pub(super) fn GetExitCodeProcess(h_process: WinHandle, lp_exit_code: *mut u32) -> i32;
    #[allow(dead_code)]
    pub(super) fn CreateEventW(
        lp_event_attributes: *const SecurityAttributes,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> WinHandle;
    #[allow(dead_code)]
    pub(super) fn SetEvent(h_event: WinHandle) -> i32;
    pub(super) fn MoveFileExW(
        lp_existing_file_name: *const u16,
        lp_new_file_name: *const u16,
        dw_flags: u32,
    ) -> i32;
    pub(super) fn GetFileInformationByHandle(
        h_file: WinHandle,
        lp_file_information: *mut ByHandleFileInformation,
    ) -> i32;
    pub(super) fn GetFinalPathNameByHandleW(
        h_file: WinHandle,
        lpsz_file_path: *mut u16,
        cch_file_path: u32,
        dw_flags: u32,
    ) -> u32;
    fn GetSystemDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
    pub(super) fn GetFileType(h_file: WinHandle) -> u32;
    pub(super) fn SetFileInformationByHandle(
        h_file: WinHandle,
        file_information_class: u32,
        lp_file_information: *const std::ffi::c_void,
        dw_buffer_size: u32,
    ) -> i32;
}

pub(super) const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
pub(super) const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
pub(super) const FILE_SHARE_DELETE: u32 = 0x0000_0004;
pub(super) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub(super) const VOLUME_NAME_DOS: u32 = 0x0;
pub(super) const DELETE_ACCESS: u32 = 0x0001_0000;
pub(super) const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
pub(super) const FILE_TYPE_DISK: u32 = 0x0001;
pub(super) const FILE_BASIC_INFO_CLASS: u32 = 0;
pub(super) const FILE_DISPOSITION_INFO_CLASS: u32 = 4;

/// Win32 `FILE_BASIC_INFO` 精确 ABI 布局（用于在已打开句柄上清除 `FILE_ATTRIBUTE_READONLY`，零路径重解析）
#[repr(C)]
pub(super) struct FileBasicInfo {
    pub(super) creation_time: i64,
    pub(super) last_access_time: i64,
    pub(super) last_write_time: i64,
    pub(super) change_time: i64,
    pub(super) file_attributes: u32,
}

const _: () = {
    assert!(std::mem::size_of::<FileBasicInfo>() == 40);
    assert!(std::mem::offset_of!(FileBasicInfo, file_attributes) == 32);
};

#[repr(C)]
pub(super) struct FileDispositionInfo {
    pub(super) delete_file: u8,
}

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
pub(super) struct ByHandleFileInformation {
    pub(super) dw_file_attributes: u32,
    pub(super) ft_creation_time: WinFileTime,
    pub(super) ft_last_access_time: WinFileTime,
    pub(super) ft_last_write_time: WinFileTime,
    pub(super) dw_volume_serial_number: u32,
    pub(super) n_file_size_high: u32,
    pub(super) n_file_size_low: u32,
    pub(super) n_number_of_links: u32,
    pub(super) n_file_index_high: u32,
    pub(super) n_file_index_low: u32,
}

pub(super) struct OwnedWinHandle(pub(super) WinHandle);

unsafe impl Send for OwnedWinHandle {}
unsafe impl Sync for OwnedWinHandle {}

impl OwnedWinHandle {
    pub(super) fn raw(&self) -> WinHandle {
        self.0
    }

    pub(super) fn into_raw(mut self) -> WinHandle {
        let raw = self.0;
        self.0 = std::ptr::null_mut();
        raw
    }
}

impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

pub(super) struct AttrListGuard {
    pub(super) storage: Vec<usize>,
    pub(super) initialized: bool,
}

impl Drop for AttrListGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                DeleteProcThreadAttributeList(self.storage.as_mut_ptr().cast::<std::ffi::c_void>());
            }
            self.initialized = false;
        }
    }
}

/// Windows Job Object RAII 句柄（配置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）
pub(super) struct WindowsJobHandle {
    pub(super) handle: WinHandle,
}

unsafe impl Send for WindowsJobHandle {}
unsafe impl Sync for WindowsJobHandle {}

impl Drop for WindowsJobHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

impl WindowsJobHandle {
    pub(super) fn create_kill_on_close() -> std::io::Result<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let job = Self { handle };
        let info = JobObjectExtendedLimitInformation {
            basic_limit_information: JobObjectBasicLimitInformation {
                limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            },
            ..Default::default()
        };
        let ok = unsafe {
            SetInformationJobObject(
                job.handle,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<std::ffi::c_void>(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }

    pub(super) fn assign_pid(&self, pid: u32) -> std::io::Result<()> {
        let proc_raw = unsafe { OpenProcess(PROCESS_ASSIGN_JOB_ACCESS, 0, pid) };
        if proc_raw.is_null() || proc_raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let proc_guard = OwnedWinHandle(proc_raw);
        let ok = unsafe { AssignProcessToJobObject(self.handle, proc_guard.0) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn active_processes(&self) -> std::io::Result<u32> {
        let mut info = JobObjectBasicAccountingInformation::default();
        let mut ret_len: u32 = 0;
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle,
                JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS,
                (&mut info as *mut JobObjectBasicAccountingInformation).cast::<std::ffi::c_void>(),
                std::mem::size_of::<JobObjectBasicAccountingInformation>() as u32,
                &mut ret_len,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.active_processes)
    }

    pub(super) fn terminate(&self) -> std::io::Result<super::super::ProcessSignalOutcome> {
        if let Ok(0) = self.active_processes() {
            return Ok(super::super::ProcessSignalOutcome::AlreadyExited);
        }
        let ok = unsafe { TerminateJobObject(self.handle, 1) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(super::super::ProcessSignalOutcome::Signaled)
    }
}

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
pub(super) struct WinFileTime {
    pub(super) dw_low_date_time: u32,
    pub(super) dw_high_date_time: u32,
}

pub(super) fn os_str_to_wide_no_nul(s: &std::ffi::OsStr) -> std::io::Result<Vec<u16>> {
    let wide: Vec<u16> = s.encode_wide().collect();
    if wide.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Windows process argument/environment contains embedded NUL",
        ));
    }
    Ok(wide)
}

pub(super) fn os_str_to_wide_nul(s: &std::ffi::OsStr) -> std::io::Result<Vec<u16>> {
    let mut wide = os_str_to_wide_no_nul(s)?;
    wide.push(0);
    Ok(wide)
}

/// 通过 `kernel32.dll` 的 Win32 FFI `GetSystemDirectoryW` 获取操作系统真实系统目录
/// （支持动态缓冲区扩容与截断校验，绝不信任可被劫持的继承环境变量 `SystemRoot`）
pub(super) fn query_windows_system_directory(
) -> Result<(std::path::PathBuf, Option<std::path::PathBuf>), String> {
    let wide = query_windows_system_directory_wide_with(260, |buf| {
        let cap = u32::try_from(buf.len())
            .map_err(|_| "Win32 GetSystemDirectoryW 缓冲区长度超出 u32 范围".to_string())?;
        // SAFETY: buf.as_mut_ptr() 指向长度为 cap 的有效可写 UTF-16 缓冲区，仅在同步调用期间借用
        let rc = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), cap) };
        if rc == 0 {
            return Err(format!(
                "调用 Win32 GetSystemDirectoryW 获取系统目录失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(rc)
    })?;
    let (system32_str, windows_root_opt) = parse_windows_system_directory(&wide)?;
    Ok((
        std::path::PathBuf::from(system32_str),
        windows_root_opt.map(std::path::PathBuf::from),
    ))
}
