//! Windows Win32 常量、C ABI 结构体、kernel32 FFI、RAII 句柄与 Job Object 封装

use super::super::filesystem::{
    build_windows_private_dacl_sddl, verify_windows_private_dacl_sddl,
};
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
pub(super) const GENERIC_WRITE: u32 = 0x4000_0000;
pub(super) const FILE_SHARE_READ: u32 = 0x0000_0001;
pub(super) const FILE_SHARE_WRITE: u32 = 0x0000_0002;
pub(super) const CREATE_NEW: u32 = 1;
pub(super) const CREATE_ALWAYS: u32 = 2;
pub(super) const OPEN_EXISTING: u32 = 3;
pub(super) const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
pub(super) const READ_CONTROL: u32 = 0x0002_0000;
pub(super) const TOKEN_QUERY: u32 = 0x0008;
pub(super) const TOKEN_USER_CLASS: u32 = 1;
pub(super) const SDDL_REVISION_1: u32 = 1;
pub(super) const SE_FILE_OBJECT: u32 = 1;
pub(super) const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
pub(super) const FIND_STREAM_INFO_STANDARD: u32 = 0;
pub(super) const WAIT_OBJECT_0: u32 = 0;
pub(super) const WAIT_TIMEOUT: u32 = 0x0000_0102;
#[allow(dead_code)]
pub(super) const INFINITE: u32 = u32::MAX;
#[allow(dead_code)]
pub(super) const ERROR_INVALID_FUNCTION: i32 = 1;
pub(super) const ERROR_ACCESS_DENIED: i32 = 5;
pub(super) const ERROR_HANDLE_EOF: i32 = 38;
#[allow(dead_code)]
pub(super) const ERROR_NOT_SUPPORTED: i32 = 50;
pub(super) const ERROR_INVALID_PARAMETER: i32 = 87;
pub(super) const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
/// Win32 卷能力标志：目标文件系统支持命名数据流（NTFS 等为 1，FAT32/exFAT 等为 0，P1-R8-08）
pub(super) const FILE_NAMED_STREAMS: u32 = 0x0004_0000;

pub(super) const FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
pub(super) const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
pub(super) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
pub(super) const NO_ERROR: u32 = 0;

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
    pub(super) fn ReplaceFileW(
        lp_replaced_file_name: *const u16,
        lp_replacement_file_name: *const u16,
        lp_backup_file_name: *const u16,
        dw_replace_flags: u32,
        lp_exclude: *mut std::ffi::c_void,
        lp_reserved: *mut std::ffi::c_void,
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
    pub(super) fn GetLastError() -> u32;
    pub(super) fn SetLastError(dw_err_code: u32);
    pub(super) fn SetFileInformationByHandle(
        h_file: WinHandle,
        file_information_class: u32,
        lp_file_information: *const std::ffi::c_void,
        dw_buffer_size: u32,
    ) -> i32;
    pub(super) fn GetCurrentProcess() -> WinHandle;
    pub(super) fn LocalFree(h_mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    pub(super) fn CreateDirectoryW(
        lp_path_name: *const u16,
        lp_security_attributes: *const SecurityAttributes,
    ) -> i32;
    pub(super) fn FindFirstStreamW(
        lp_file_name: *const u16,
        info_level: u32,
        lp_find_stream_data: *mut Win32FindStreamData,
        dw_flags: u32,
    ) -> WinHandle;
    pub(super) fn FindNextStreamW(
        h_find_stream: WinHandle,
        lp_find_stream_data: *mut Win32FindStreamData,
    ) -> i32;
    pub(super) fn FindClose(h_find_file: WinHandle) -> i32;
    pub(super) fn GetVolumeInformationByHandleW(
        h_file: WinHandle,
        lp_volume_name_buffer: *mut u16,
        n_volume_name_size: u32,
        lp_volume_serial_number: *mut u32,
        lp_maximum_component_length: *mut u32,
        lp_file_system_flags: *mut u32,
        lp_file_system_name_buffer: *mut u16,
        n_file_system_name_size: u32,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    pub(super) fn OpenProcessToken(
        process_handle: WinHandle,
        desired_access: u32,
        token_handle: *mut WinHandle,
    ) -> i32;
    pub(super) fn GetTokenInformation(
        token_handle: WinHandle,
        token_information_class: u32,
        token_information: *mut std::ffi::c_void,
        token_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
    pub(super) fn ConvertSidToStringSidW(
        sid: *mut std::ffi::c_void,
        string_sid: *mut *mut u16,
    ) -> i32;
    pub(super) fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut std::ffi::c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
    pub(super) fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
        security_descriptor: *mut std::ffi::c_void,
        requested_string_sd_revision: u32,
        security_information: u32,
        string_security_descriptor: *mut *mut u16,
        string_security_descriptor_len: *mut u32,
    ) -> i32;
    pub(super) fn GetSecurityInfo(
        handle: WinHandle,
        object_type: u32,
        security_info: u32,
        ppsid_owner: *mut *mut std::ffi::c_void,
        ppsid_group: *mut *mut std::ffi::c_void,
        pp_dacl: *mut *mut std::ffi::c_void,
        pp_sacl: *mut *mut std::ffi::c_void,
        pp_security_descriptor: *mut *mut std::ffi::c_void,
    ) -> u32;
}

/// Win32 `WIN32_FIND_STREAM_DATA` 精确 ABI 布局（固定 600 字节，用于枚举 NTFS 命名数据流 ADS，P0-R7-02）
#[repr(C)]
pub(super) struct Win32FindStreamData {
    pub(super) stream_size: i64,
    pub(super) c_stream_name: [u16; 296],
}

impl Default for Win32FindStreamData {
    fn default() -> Self {
        Self {
            stream_size: 0,
            c_stream_name: [0u16; 296],
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<Win32FindStreamData>() == 600);
    assert!(std::mem::offset_of!(Win32FindStreamData, c_stream_name) == 8);
};

#[repr(C)]
struct SidAndAttributes {
    sid: *mut std::ffi::c_void,
    attributes: u32,
}

#[repr(C)]
struct TokenUser {
    user: SidAndAttributes,
}

/// RAII 托管 Win32 `LocalAlloc` 分配缓冲（如 SDDL / SID / `GetSecurityInfo` 输出），离开作用域自动 `LocalFree`
pub(super) struct OwnedLocalAlloc(pub(super) *mut std::ffi::c_void);

impl Drop for OwnedLocalAlloc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

/// RAII 托管 Win32 `FindFirstStreamW` 搜索句柄，离开作用域自动 `FindClose`
pub(super) struct OwnedFindStreamHandle(pub(super) WinHandle);

impl Drop for OwnedFindStreamHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = FindClose(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16_lossy(slice)
}

/// 查询当前进程令牌的用户 SID 字符串（形如 `S-1-5-21-...`，供受限 Protected DACL 构造与核验使用，P1-R7-06）
pub(super) fn query_current_windows_user_sid() -> std::io::Result<String> {
    let mut token_raw: WinHandle = std::ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) };
    if ok == 0 || token_raw.is_null() || token_raw == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let token = OwnedWinHandle(token_raw);

    let mut needed: u32 = 0;
    let _ = unsafe {
        GetTokenInformation(
            token.raw(),
            TOKEN_USER_CLASS,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if (needed as usize) < std::mem::size_of::<TokenUser>() {
        return Err(std::io::Error::last_os_error());
    }
    let word_size = std::mem::size_of::<usize>();
    let word_count = (needed as usize).div_ceil(word_size);
    let mut aligned_buf: Vec<usize> = vec![0usize; word_count];
    let byte_cap = u32::try_from(word_count * word_size)
        .map_err(|_| std::io::Error::other("TOKEN_USER buffer length overflow"))?;
    let ok_info = unsafe {
        GetTokenInformation(
            token.raw(),
            TOKEN_USER_CLASS,
            aligned_buf.as_mut_ptr().cast::<std::ffi::c_void>(),
            byte_cap,
            &mut needed,
        )
    };
    if ok_info == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: aligned_buf 按 usize 对齐且长度 >= size_of::<TokenUser>()，已由 GetTokenInformation 成功填充
    let token_user = unsafe { &*(aligned_buf.as_ptr().cast::<TokenUser>()) };
    let mut sid_ptr: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(token_user.user.sid, &mut sid_ptr) } == 0
        || sid_ptr.is_null()
    {
        return Err(std::io::Error::last_os_error());
    }
    let _sid_guard = OwnedLocalAlloc(sid_ptr.cast::<std::ffi::c_void>());
    let sid_str = unsafe { wide_ptr_to_string(sid_ptr) };
    if sid_str.is_empty() {
        return Err(std::io::Error::other(
            "ConvertSidToStringSidW returned empty user SID",
        ));
    }
    Ok(sid_str)
}

/// 持有仅允许当前用户访问且阻断父目录继承（`SE_DACL_PROTECTED`）的 Windows 安全描述符（P1-R7-06）
pub(super) struct OwnedPrivateWindowsSecurityDescriptor {
    sd: OwnedLocalAlloc,
    user_sid: String,
}

impl OwnedPrivateWindowsSecurityDescriptor {
    pub(super) fn for_current_user(is_dir: bool) -> std::io::Result<Self> {
        let user_sid = query_current_windows_user_sid()?;
        let sddl = build_windows_private_dacl_sddl(&user_sid, is_dir).map_err(|msg| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
        })?;
        let sddl_wide = os_str_to_wide_nul(std::ffi::OsStr::new(&sddl))?;
        let mut sd_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd_ptr,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || sd_ptr.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            sd: OwnedLocalAlloc(sd_ptr),
            user_sid,
        })
    }

    pub(super) fn user_sid(&self) -> &str {
        &self.user_sid
    }

    pub(super) fn security_attributes(&self) -> SecurityAttributes {
        SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: self.sd.0,
            b_inherit_handle: 0,
        }
    }
}

/// 在写入第一字节前查询并严格核验已打开 Windows 文件或目录句柄实际生效的 Protected DACL 仅允许当前用户访问（P1-R7-06）
pub(super) fn verify_windows_handle_private_dacl(
    handle: WinHandle,
    expected_user_sid: &str,
) -> std::io::Result<()> {
    let mut sd_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd_ptr,
        )
    };
    if status != NO_ERROR || sd_ptr.is_null() {
        return Err(if status != NO_ERROR {
            std::io::Error::from_raw_os_error(status as i32)
        } else {
            std::io::Error::other("GetSecurityInfo returned null security descriptor")
        });
    }
    let _sd_guard = OwnedLocalAlloc(sd_ptr);

    let mut sddl_ptr: *mut u16 = std::ptr::null_mut();
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd_ptr,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut sddl_ptr,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sddl_ptr.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let _sddl_guard = OwnedLocalAlloc(sddl_ptr.cast::<std::ffi::c_void>());
    let actual_sddl = unsafe { wide_ptr_to_string(sddl_ptr) };
    verify_windows_private_dacl_sddl(&actual_sddl, expected_user_sid)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg))
}

/// 通过 Win32 `GetFinalPathNameByHandleW` 直接向内核反查已打开句柄当前对应的最终规范路径（UTF-16 单元序列，不含末尾 NUL）
pub(super) fn query_final_path_by_handle_wide(handle: WinHandle) -> std::io::Result<Vec<u16>> {
    let needed =
        unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, VOLUME_NAME_DOS) };
    if needed == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut buf = vec![0u16; (needed as usize).saturating_add(1)];
    let written = unsafe {
        GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_DOS)
    };
    if written == 0 || (written as usize) >= buf.len() {
        return Err(std::io::Error::last_os_error());
    }
    buf.truncate(written as usize);
    Ok(buf)
}

/// 基于已打开 Windows 文件句柄查询其所在卷是否支持命名数据流（`FILE_NAMED_STREAMS`）；
/// 查询失败时返回 `None`，由调用方按 fail-closed 保留原始错误（P1-R8-08）
pub(super) fn query_volume_supports_named_streams_by_handle(handle: WinHandle) -> Option<bool> {
    let mut fs_flags: u32 = 0;
    // SAFETY: handle 为已打开的有效文件句柄，其余可选输出缓冲均为 NULL 且容量为 0，fs_flags 有效可写
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut fs_flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((fs_flags & FILE_NAMED_STREAMS) != 0)
}

pub(super) const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
pub(super) const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
pub(super) const REPLACEFILE_WRITE_THROUGH: u32 = 0x1;
pub(super) const FILE_SHARE_DELETE: u32 = 0x0000_0004;
pub(super) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub(super) const VOLUME_NAME_DOS: u32 = 0x0;
pub(super) const DELETE_ACCESS: u32 = 0x0001_0000;
pub(super) const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
pub(super) const FILE_TYPE_UNKNOWN: u32 = 0x0000;
#[allow(dead_code)]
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
