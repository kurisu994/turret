//! 跨平台进程策略、命令适配器、无损换行与 OS/Git 路径分离模块

/// Windows 静默创建子进程标志，避免弹出控制台黑框
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 支持的桌面目标平台
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "lowercase"))]
pub enum PlatformTarget {
    Windows,
    #[cfg_attr(not(platform_branch_harness), serde(rename = "macos"))]
    MacOs,
    Linux,
}

/// Git 子进程认证策略：区分前台交互认证与后台静默同步
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub enum AuthMode {
    ForegroundInteractive,
    BackgroundNonInteractive,
}

/// 子进程取消策略：统一清理整棵进程树
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub enum CancellationPolicy {
    ProcessTree,
}

/// 环境 PATH 解析模式：首帧使用内置路径，异步登录 Shell 补齐完整环境
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub enum PathResolutionMode {
    BuiltinFastPaths,
    AsyncLoginShell,
}

/// 跨平台子进程执行策略
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct ProcessPolicy {
    pub target: PlatformTarget,
    pub auth_mode: AuthMode,
    pub cancellation: CancellationPolicy,
    pub path_mode: PathResolutionMode,
    pub suppress_terminal_prompt: bool,
    pub creation_flags: Option<u32>,
    pub env_overrides: Vec<(String, String)>,
}

/// 结构化 Git 命令描述，隔离策略构建与底层系统调用
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(platform_branch_harness),
    derive(serde::Serialize, serde::Deserialize)
)]
#[cfg_attr(not(platform_branch_harness), serde(rename_all = "camelCase"))]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub policy: ProcessPolicy,
}

#[path = "platform/env.rs"]
mod env;
#[path = "platform/filesystem.rs"]
mod filesystem;
#[path = "platform/process_io.rs"]
mod process_io;
#[path = "platform/process_probe.rs"]
mod process_probe;
#[path = "platform/process_termination.rs"]
mod process_termination;
#[path = "platform/process_tree_handle.rs"]
mod process_tree_handle;
#[path = "platform/process_tree_identity.rs"]
mod process_tree_identity;
#[path = "platform/text_path.rs"]
mod text_path;

pub use env::build_std_command;
pub use env::build_std_command_os;
#[cfg(test)]
use env::env_keys_match_for_target;
pub use env::is_command_env_cleared;
pub use env::is_git_env_key;
pub use env::strip_inherited_git_env;
pub use env::strip_unconfigured_inherited_git_env;
pub use env::INHERITED_GIT_ENV_VARS;
pub use filesystem::atomic_replace_file;
pub use filesystem::create_dir_reparse_or_symlink_for_test;
pub use filesystem::create_file_symlink_for_test;
pub use filesystem::create_special_nonregular_entry_for_test;
pub use filesystem::inspect_regular_file_nofollow;
pub use filesystem::is_dir_case_sensitive;
pub use filesystem::is_executable_file;
pub use filesystem::is_process_alive;
#[cfg(not(platform_branch_harness))]
pub use filesystem::is_process_group_alive_async;
pub use filesystem::is_symlink_or_reparse_point;
pub use filesystem::open_pinned_directory_nofollow;
pub use filesystem::open_regular_file_identity_nofollow;
pub(crate) use filesystem::os_keychain_delete_secret;
pub(crate) use filesystem::os_keychain_get_secret;
pub(crate) use filesystem::os_keychain_set_secret;
pub use filesystem::path_buf_from_raw_bytes;
pub use filesystem::prepare_process_group;
pub use filesystem::read_regular_file_nonblocking;
pub use filesystem::reject_special_non_regular_entry;
pub use filesystem::remove_special_nonregular_entry_for_test;
pub use filesystem::rename_dir_no_replace;
pub use filesystem::resolve_trusted_curl_binary;
pub use filesystem::set_executable_permissions;
pub use filesystem::split_os_path_bytes;
pub use filesystem::symlink_file_identity;
pub use filesystem::terminate_process_tree_step;
#[cfg(not(platform_branch_harness))]
pub use filesystem::terminate_process_tree_step_async;
pub use filesystem::trusted_curl_path_env;
pub use filesystem::verify_nonblocking_special_device_rejection_for_test;
pub use filesystem::FileIdentity;
pub(crate) use filesystem::NativeKeychainError;
pub use filesystem::PinnedChildEntryInfo;
pub use filesystem::PinnedDirectoryHandle;
pub use filesystem::RegularFileNoFollowInfo;
pub use process_io::ExclusiveTempDir;
use process_io::PROCESS_TREE_SEQ;
#[cfg(test)]
use process_probe::build_windows_system32_path_checked;
#[cfg(test)]
use process_probe::build_windows_system32_path_fallback;
#[cfg(test)]
use process_probe::parse_windows_system_root;
#[cfg(test)]
use process_probe::MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN;
pub use process_termination::execute_windows_termination_policy;
pub use process_termination::poll_windows_termination_step;
pub use process_termination::start_windows_termination_step;
pub(crate) use process_termination::unknown_pipe_holder_diagnostic;
pub use process_termination::OsCommandSpec;
pub use process_termination::PipeEofMonitor;
pub use process_termination::ProcessSignalOutcome;
pub use process_termination::TerminationOutcome;
pub use process_termination::WindowsPollDecision;
pub use process_termination::WindowsSupervisionOps;
pub use process_termination::WindowsSupervisionPolicy;
#[cfg(not(platform_branch_harness))]
pub(crate) use process_tree_handle::spawn_supervised_async;
pub(crate) use process_tree_handle::spawn_supervised_std;
pub use process_tree_handle::ProcessTreeHandle;
#[cfg(not(platform_branch_harness))]
pub(crate) use process_tree_handle::SupervisedAsyncChild;
pub(crate) use process_tree_handle::SupervisedStdChild;
use process_tree_identity::next_process_tree_token;
#[cfg(test)]
use process_tree_identity::verify_process_identity_before_signal;
use process_tree_identity::ProcessIdentityState;
pub(crate) use process_tree_identity::ProcessTreeToken;
use process_tree_identity::PsTreeRow;
pub use process_tree_identity::ReapBoundSnapshot;
use process_tree_identity::PROCESS_TREE_ID_ENV;
use process_tree_identity::PROCESS_TREE_NONCE_ENV;
pub use text_path::format_display_path;
pub use text_path::normalize_git_path;
pub use text_path::normalize_os_path;
pub use text_path::normalize_text;
pub use text_path::restore_text;
pub use text_path::GitRawPath;
pub use text_path::LineEnding;
pub use text_path::NormalizedPath;
pub use text_path::NormalizedText;

/// Windows 创建标志接收器 trait：由 `std::process::Command` 与记录适配器共用，消除测试与生产脱节假绿
pub trait WindowsFlagsSink {
    /// 设置 Windows 子进程创建标志（例如 `CREATE_NO_WINDOW`）
    fn set_windows_creation_flags(&mut self, flags: u32);
}

/// 最薄底层命令适配器 trait，收敛真实 std::process::Command 与跨端/测试记录适配器
pub trait ProcessCommandAdapter: WindowsFlagsSink {
    fn new_command(program: &str) -> Self;
    fn push_arg(&mut self, arg: &str);
    fn set_cwd(&mut self, cwd: &str);
    fn set_env(&mut self, key: &str, value: &str);
    fn set_creation_flags(&mut self, flags: u32);
    fn record_apply_call(&mut self) {}
}

impl WindowsFlagsSink for std::process::Command {
    fn set_windows_creation_flags(&mut self, flags: u32) {
        os_adapter::set_std_creation_flags(self, flags);
    }
}

impl ProcessCommandAdapter for std::process::Command {
    fn new_command(program: &str) -> Self {
        std::process::Command::new(program)
    }

    fn push_arg(&mut self, arg: &str) {
        self.arg(arg);
    }

    fn set_cwd(&mut self, cwd: &str) {
        self.current_dir(cwd);
    }

    fn set_env(&mut self, key: &str, value: &str) {
        self.env(key, value);
    }

    fn set_creation_flags(&mut self, flags: u32) {
        self.set_windows_creation_flags(flags);
    }
}

/// 跨端静态检查与单测共用的记录型命令适配器，捕捉最薄系统调用边界参数
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordingCommandAdapter {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub creation_flags: Option<u32>,
    pub apply_count: usize,
}

impl WindowsFlagsSink for RecordingCommandAdapter {
    fn set_windows_creation_flags(&mut self, flags: u32) {
        self.creation_flags = Some(flags);
    }
}

impl ProcessCommandAdapter for RecordingCommandAdapter {
    fn new_command(program: &str) -> Self {
        Self {
            program: program.to_string(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            creation_flags: None,
            apply_count: 0,
        }
    }

    fn push_arg(&mut self, arg: &str) {
        self.args.push(arg.to_string());
    }

    fn set_cwd(&mut self, cwd: &str) {
        self.cwd = Some(cwd.to_string());
    }

    fn set_env(&mut self, key: &str, value: &str) {
        if let Some((_, existing)) = self.env.iter_mut().find(|(k, _)| k == key) {
            *existing = value.to_string();
        } else {
            self.env.push((key.to_string(), value.to_string()));
        }
    }

    fn set_creation_flags(&mut self, flags: u32) {
        self.set_windows_creation_flags(flags);
    }

    fn record_apply_call(&mut self) {
        self.apply_count += 1;
    }
}

/// 最小操作系统适配器边界，将系统调用胶水与策略逻辑解耦
pub trait PlatformOsAdapter {
    /// 返回适配器对应的目标平台
    fn target() -> PlatformTarget;

    /// 将平台进程策略应用到底层命令适配器
    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy);
}

/// 共享的 Windows 平台策略核心实现（由生产 Windows 适配器与跨端同源测试共用）
pub fn apply_windows_os_policy_to<T: WindowsFlagsSink>(target: &mut T, policy: &ProcessPolicy) {
    if let Some(flags) = policy.creation_flags {
        target.set_windows_creation_flags(flags);
    }
}

/// 兼容适配入口：委托共享 Windows 策略函数应用进程创建标志
pub fn apply_windows_os_policy<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
    apply_windows_os_policy_to(cmd, policy);
}

/// 共享的 POSIX（macOS / Linux）平台策略应用逻辑
pub fn apply_posix_os_policy<C: ProcessCommandAdapter>(_cmd: &mut C, _policy: &ProcessPolicy) {}

#[cfg(target_os = "windows")]
pub mod os_adapter {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::os::windows::process::{CommandExt, ExitStatusExt};

    use super::env::build_windows_env_block_from_wide;
    use super::process_io::run_command_output_bounded;
    use super::process_probe::{
        classify_windows_taskkill_output, classify_windows_tasklist_output,
        parse_windows_system_directory, query_windows_system_directory_wide_with,
    };
    use super::process_termination::finalize_termination_with_pipes;
    #[cfg(not(platform_branch_harness))]
    use super::process_termination::TaskAbortGuard;
    use super::process_tree_identity::ProcessStartTime;
    use super::text_path::{
        probe_dir_case_sensitivity_readonly, strip_windows_verbatim_prefix_for_cmd,
    };
    use super::{
        apply_windows_os_policy_to, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy, WindowsSupervisionOps,
    };

    type WinHandle = RawHandle;
    const INVALID_HANDLE_VALUE: WinHandle = (-1isize) as WinHandle;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS: u32 = 1;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    // PROCESS_SET_QUOTA (0x0100) | PROCESS_TERMINATE (0x0001) | SYNCHRONIZE (0x0010_0000)
    const PROCESS_ASSIGN_JOB_ACCESS: u32 = 0x0010_0101;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    #[allow(dead_code)]
    const INFINITE: u32 = u32::MAX;
    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    const ERROR_ACCESS_DENIED: i32 = 5;

    static SPAWN_HANDLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut std::ffi::c_void,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: WinHandle,
        h_std_output: WinHandle,
        h_std_error: WinHandle,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut std::ffi::c_void,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct ProcessInformation {
        h_process: WinHandle,
        h_thread: WinHandle,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(
            lp_job_attributes: *mut std::ffi::c_void,
            lp_name: *const u16,
        ) -> WinHandle;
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
        fn AssignProcessToJobObject(h_job: WinHandle, h_process: WinHandle) -> i32;
        fn TerminateJobObject(h_job: WinHandle, u_exit_code: u32) -> i32;
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> WinHandle;
        fn CloseHandle(h_object: WinHandle) -> i32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const SecurityAttributes,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: WinHandle,
        ) -> WinHandle;
        fn CreatePipe(
            h_read_pipe: *mut WinHandle,
            h_write_pipe: *mut WinHandle,
            lp_pipe_attributes: *const SecurityAttributes,
            n_size: u32,
        ) -> i32;
        fn SetHandleInformation(h_object: WinHandle, dw_mask: u32, dw_flags: u32) -> i32;
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut std::ffi::c_void,
            dw_attribute_count: u32,
            dw_flags: u32,
            lp_size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut std::ffi::c_void,
            dw_flags: u32,
            attribute: usize,
            lp_value: *const std::ffi::c_void,
            cb_size: usize,
            lp_previous_value: *mut std::ffi::c_void,
            lp_return_size: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut std::ffi::c_void);
        fn CreateProcessW(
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
        fn ResumeThread(h_thread: WinHandle) -> u32;
        fn TerminateProcess(h_process: WinHandle, u_exit_code: u32) -> i32;
        fn WaitForSingleObject(h_handle: WinHandle, dw_milliseconds: u32) -> u32;
        #[allow(dead_code)]
        fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const WinHandle,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;
        fn GetExitCodeProcess(h_process: WinHandle, lp_exit_code: *mut u32) -> i32;
        #[allow(dead_code)]
        fn CreateEventW(
            lp_event_attributes: *const SecurityAttributes,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> WinHandle;
        #[allow(dead_code)]
        fn SetEvent(h_event: WinHandle) -> i32;
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
        fn GetFileInformationByHandle(
            h_file: WinHandle,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
        fn GetFinalPathNameByHandleW(
            h_file: WinHandle,
            lpsz_file_path: *mut u16,
            cch_file_path: u32,
            dw_flags: u32,
        ) -> u32;
        fn GetSystemDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
        fn GetFileType(h_file: WinHandle) -> u32;
        fn SetFileInformationByHandle(
            h_file: WinHandle,
            file_information_class: u32,
            lp_file_information: *const std::ffi::c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const VOLUME_NAME_DOS: u32 = 0x0;
    const DELETE_ACCESS: u32 = 0x0001_0000;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_BASIC_INFO_CLASS: u32 = 0;
    const FILE_DISPOSITION_INFO_CLASS: u32 = 4;

    /// Win32 `FILE_BASIC_INFO` 精确 ABI 布局（用于在已打开句柄上清除 `FILE_ATTRIBUTE_READONLY`，零路径重解析）
    #[repr(C)]
    struct FileBasicInfo {
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        file_attributes: u32,
    }

    const _: () = {
        assert!(std::mem::size_of::<FileBasicInfo>() == 40);
        assert!(std::mem::offset_of!(FileBasicInfo, file_attributes) == 32);
    };

    #[repr(C)]
    struct FileDispositionInfo {
        delete_file: u8,
    }

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: WinFileTime,
        ft_last_access_time: WinFileTime,
        ft_last_write_time: WinFileTime,
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    struct OwnedWinHandle(WinHandle);

    unsafe impl Send for OwnedWinHandle {}
    unsafe impl Sync for OwnedWinHandle {}

    impl OwnedWinHandle {
        fn raw(&self) -> WinHandle {
            self.0
        }

        fn into_raw(mut self) -> WinHandle {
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

    struct AttrListGuard {
        storage: Vec<usize>,
        initialized: bool,
    }

    impl Drop for AttrListGuard {
        fn drop(&mut self) {
            if self.initialized {
                unsafe {
                    DeleteProcThreadAttributeList(
                        self.storage.as_mut_ptr().cast::<std::ffi::c_void>(),
                    );
                }
                self.initialized = false;
            }
        }
    }

    /// Windows Job Object RAII 句柄（配置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）
    pub(crate) struct WindowsJobHandle {
        handle: WinHandle,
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
        fn create_kill_on_close() -> std::io::Result<Self> {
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

        fn assign_pid(&self, pid: u32) -> std::io::Result<()> {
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

        fn active_processes(&self) -> std::io::Result<u32> {
            let mut info = JobObjectBasicAccountingInformation::default();
            let mut ret_len: u32 = 0;
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS,
                    (&mut info as *mut JobObjectBasicAccountingInformation)
                        .cast::<std::ffi::c_void>(),
                    std::mem::size_of::<JobObjectBasicAccountingInformation>() as u32,
                    &mut ret_len,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(info.active_processes)
        }

        fn terminate(&self) -> std::io::Result<super::ProcessSignalOutcome> {
            if let Ok(0) = self.active_processes() {
                return Ok(super::ProcessSignalOutcome::AlreadyExited);
            }
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(super::ProcessSignalOutcome::Signaled)
        }
    }

    fn os_str_to_wide_no_nul(s: &std::ffi::OsStr) -> std::io::Result<Vec<u16>> {
        let wide: Vec<u16> = s.encode_wide().collect();
        if wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Windows process argument/environment contains embedded NUL",
            ));
        }
        Ok(wide)
    }

    fn os_str_to_wide_nul(s: &std::ffi::OsStr) -> std::io::Result<Vec<u16>> {
        let mut wide = os_str_to_wide_no_nul(s)?;
        wide.push(0);
        Ok(wide)
    }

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

    struct WindowsSpawnedProcess {
        h_process: OwnedWinHandle,
        pid: u32,
        job: WindowsJobHandle,
        stdout_file: std::fs::File,
        stderr_file: std::fs::File,
    }

    fn spawn_windows_suspended_and_assign_job(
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
                let ok =
                    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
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
                | super::CREATE_NO_WINDOW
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

    fn try_wait_win_handle(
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

    fn kill_win_handle(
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
        _token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
        let env_cleared = super::is_command_env_cleared(&mut cmd);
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

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) struct OsSupervisedAsyncChild {
        h_process: std::sync::Arc<OwnedWinHandle>,
        pid: u32,
        stdout_file: Option<std::fs::File>,
        stderr_file: Option<std::fs::File>,
        exit_status: Option<std::process::ExitStatus>,
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_async(
        mut cmd: std::process::Command,
        _token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
        let env_cleared = super::is_command_env_cleared(&mut cmd);
        let spawned = spawn_windows_suspended_and_assign_job(&cmd, env_cleared)?;
        let state = OsProcessTreeState::from_assigned_job(spawned.pid, spawned.job);
        let child = OsSupervisedAsyncChild {
            h_process: std::sync::Arc::new(spawned.h_process),
            pid: spawned.pid,
            stdout_file: Some(spawned.stdout_file),
            stderr_file: Some(spawned.stderr_file),
            exit_status: None,
        };
        Ok((child, state))
    }

    #[cfg(not(platform_branch_harness))]
    fn spawn_dedicated_file_reader(
        thread_name: &'static str,
        mut file: std::fs::File,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> tokio::task::JoinHandle<std::io::Result<()>> {
        let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
        let thread_eof = std::sync::Arc::clone(&eof_flag);
        let thread_failed = std::sync::Arc::clone(&failed_flag);
        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                use std::io::Read;

                struct ThreadFailGuard {
                    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
                    saw_eof: bool,
                }

                impl Drop for ThreadFailGuard {
                    fn drop(&mut self) {
                        if !self.saw_eof {
                            self.failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                }

                let mut guard = ThreadFailGuard {
                    failed_flag: thread_failed,
                    saw_eof: false,
                };
                let mut buf = [0u8; 8192];
                let outcome = loop {
                    match file.read(&mut buf) {
                        Ok(0) => {
                            guard.saw_eof = true;
                            thread_eof.store(true, std::sync::atomic::Ordering::Release);
                            break Ok(());
                        }
                        Ok(n) => {
                            let mut sink_guard = sink
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            sink_guard.extend_from_slice(&buf[..n]);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            guard
                                .failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                            break Err(err);
                        }
                    }
                };
                let _ = tx.send(outcome);
            });

        match spawn_res {
            Ok(_join_handle) => {
                let abort_guard =
                    TaskAbortGuard::new(eof_flag, std::sync::Arc::clone(&failed_flag));
                tokio::spawn(async move {
                    let result = match rx.await {
                        Ok(res) => res,
                        Err(_) => {
                            failed_flag.store(true, std::sync::atomic::Ordering::Release);
                            Err(std::io::Error::other(
                                "Windows pipe reader thread exited without reporting EOF",
                            ))
                        }
                    };
                    abort_guard.mark_completed();
                    result
                })
            }
            Err(err) => {
                failed_flag.store(true, std::sync::atomic::Ordering::Release);
                tokio::spawn(async move {
                    Err(std::io::Error::new(
                        err.kind(),
                        format!(
                            "Failed to spawn dedicated Windows reader thread '{thread_name}': {err}"
                        ),
                    ))
                })
            }
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    fn spawn_dedicated_file_reader_with_consumer<F>(
        thread_name: &'static str,
        mut file: std::fs::File,
        mut on_chunk: F,
        eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> tokio::task::JoinHandle<std::io::Result<()>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
        let thread_eof = std::sync::Arc::clone(&eof_flag);
        let thread_failed = std::sync::Arc::clone(&failed_flag);
        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                use std::io::Read;

                struct ThreadFailGuard {
                    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
                    saw_eof: bool,
                }

                impl Drop for ThreadFailGuard {
                    fn drop(&mut self) {
                        if !self.saw_eof {
                            self.failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                }

                let mut guard = ThreadFailGuard {
                    failed_flag: thread_failed,
                    saw_eof: false,
                };
                let mut buf = [0u8; 8192];
                let outcome = loop {
                    match file.read(&mut buf) {
                        Ok(0) => {
                            guard.saw_eof = true;
                            thread_eof.store(true, std::sync::atomic::Ordering::Release);
                            break Ok(());
                        }
                        Ok(n) => {
                            on_chunk(&buf[..n]);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            guard
                                .failed_flag
                                .store(true, std::sync::atomic::Ordering::Release);
                            break Err(err);
                        }
                    }
                };
                let _ = tx.send(outcome);
            });

        match spawn_res {
            Ok(_join_handle) => {
                let abort_guard =
                    TaskAbortGuard::new(eof_flag, std::sync::Arc::clone(&failed_flag));
                tokio::spawn(async move {
                    let result = match rx.await {
                        Ok(res) => res,
                        Err(_) => {
                            failed_flag.store(true, std::sync::atomic::Ordering::Release);
                            Err(std::io::Error::other(
                                "Windows streaming pipe reader thread exited without reporting EOF",
                            ))
                        }
                    };
                    abort_guard.mark_completed();
                    result
                })
            }
            Err(err) => {
                failed_flag.store(true, std::sync::atomic::Ordering::Release);
                tokio::spawn(async move {
                    Err(std::io::Error::new(
                        err.kind(),
                        format!(
                            "Failed to spawn dedicated Windows streaming reader thread '{thread_name}': {err}"
                        ),
                    ))
                })
            }
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    impl OsSupervisedAsyncChild {
        pub(crate) fn id(&self) -> Option<u32> {
            Some(self.pid)
        }

        pub(crate) fn spawn_stdout_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let file = self.stdout_file.take()?;
            Some(spawn_dedicated_file_reader(
                "turret-win-stdout",
                file,
                sink,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            ))
        }

        pub(crate) fn spawn_stderr_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let file = self.stderr_file.take()?;
            Some(spawn_dedicated_file_reader(
                "turret-win-stderr",
                file,
                sink,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            ))
        }

        pub(crate) fn spawn_stdout_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let file = self.stdout_file.take()?;
            Some(spawn_dedicated_file_reader_with_consumer(
                "turret-win-stdout-stream",
                file,
                on_chunk,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            ))
        }

        pub(crate) fn spawn_stderr_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let file = self.stderr_file.take()?;
            Some(spawn_dedicated_file_reader_with_consumer(
                "turret-win-stderr-stream",
                file,
                on_chunk,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            ))
        }

        pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            if let Some(status) = self.exit_status {
                return Ok(status);
            }
            let raw_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if raw_event.is_null() || raw_event == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let abort_event = std::sync::Arc::new(OwnedWinHandle(raw_event));

            struct WaitAbortGuard {
                abort_event: std::sync::Arc<OwnedWinHandle>,
                completed: bool,
            }
            impl WaitAbortGuard {
                fn mark_completed(mut self) {
                    self.completed = true;
                }
            }
            impl Drop for WaitAbortGuard {
                fn drop(&mut self) {
                    if !self.completed {
                        unsafe {
                            let _ = SetEvent(self.abort_event.raw());
                        }
                    }
                }
            }

            let drop_guard = WaitAbortGuard {
                abort_event: std::sync::Arc::clone(&abort_event),
                completed: false,
            };
            let h_process = std::sync::Arc::clone(&self.h_process);
            let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<u32>>();
            std::thread::Builder::new()
                .name("turret-win-wait".to_string())
                .spawn(move || {
                    let handles = [h_process.raw(), abort_event.raw()];
                    let wait_rc =
                        unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    let res = if wait_rc == WAIT_OBJECT_0 {
                        let mut code: u32 = 0;
                        if unsafe { GetExitCodeProcess(h_process.raw(), &mut code) } == 0 {
                            Err(std::io::Error::last_os_error())
                        } else {
                            Ok(code)
                        }
                    } else if wait_rc == WAIT_OBJECT_0 + 1 {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "Windows process wait aborted",
                        ))
                    } else {
                        Err(std::io::Error::last_os_error())
                    };
                    let _ = tx.send(res);
                })
                .map_err(|err| {
                    std::io::Error::new(
                        err.kind(),
                        format!("Failed to spawn dedicated Windows wait thread: {err}"),
                    )
                })?;

            let wait_res = rx.await.map_err(|_| {
                std::io::Error::other("Windows process wait thread exited without result")
            })?;

            drop_guard.mark_completed();
            let code = wait_res?;
            let status = std::process::ExitStatus::from_raw(code);
            self.exit_status = Some(status);
            Ok(status)
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            try_wait_win_handle(self.h_process.raw(), &mut self.exit_status)
        }

        pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
            kill_win_handle(self.h_process.raw(), &self.exit_status)
        }
    }

    pub(crate) struct OsProcessTreeState {
        job: Option<WindowsJobHandle>,
        job_assigned: bool,
        root_pid: Option<u32>,
    }

    struct WindowsSyncOps<'a> {
        state: &'a mut OsProcessTreeState,
    }

    impl WindowsSupervisionOps for WindowsSyncOps<'_> {
        fn terminate_job(&mut self) -> std::io::Result<super::ProcessSignalOutcome> {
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
        ) -> std::io::Result<super::ProcessSignalOutcome> {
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

    fn terminate_taskkill_bounded(
        pid: u32,
        timeout: std::time::Duration,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let pid_str = pid.to_string();
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/F", "/T", "/PID", &pid_str]);
        set_std_creation_flags(&mut cmd, super::CREATE_NO_WINDOW);
        let output = run_command_output_bounded(cmd, timeout)?;
        classify_windows_taskkill_output(&output)
    }

    fn is_tasklist_alive_bounded(pid: u32, timeout: std::time::Duration) -> std::io::Result<bool> {
        let mut cmd = std::process::Command::new("tasklist");
        cmd.args(["/FI", &format!("PID eq {pid}"), "/NH"]);
        set_std_creation_flags(&mut cmd, super::CREATE_NO_WINDOW);
        let output = run_command_output_bounded(cmd, timeout)?;
        classify_windows_tasklist_output(pid, &output)
    }

    pub(super) fn sample_reap_bound() -> Option<ProcessStartTime> {
        None
    }

    impl OsProcessTreeState {
        pub(crate) fn new(_token: super::ProcessTreeToken) -> Self {
            Self {
                job: WindowsJobHandle::create_kill_on_close().ok(),
                job_assigned: false,
                root_pid: None,
            }
        }

        fn from_assigned_job(pid: u32, job: WindowsJobHandle) -> Self {
            Self {
                job: Some(job),
                job_assigned: true,
                root_pid: Some(pid),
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

        pub(super) fn record_root_exited_early_with_bound(
            &mut self,
            _bound: Option<ProcessStartTime>,
        ) {
        }

        #[allow(dead_code)]
        pub(crate) fn has_reap_bound(&self) -> bool {
            false
        }

        #[allow(dead_code)]
        pub(super) fn recorded_reap_bound(&self) -> Option<ProcessStartTime> {
            None
        }

        #[allow(dead_code)]
        pub(crate) fn has_root_start_time(&self) -> bool {
            self.root_pid.is_some()
        }

        pub(crate) fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
            Ok(Vec::new())
        }

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            _grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "Windows",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let policy = super::WindowsSupervisionPolicy {
                root_exited_early,
                job_assigned: self.job_assigned,
                confirm_timeout,
                poll_interval: std::time::Duration::from_millis(15),
            };
            let mut ops = WindowsSyncOps { state: self };

            if let Some(outcome) = super::start_windows_termination_step(&mut ops, pid, policy) {
                if outcome == super::TerminationOutcome::ConfirmedExited {
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    if pipe_monitor.all_pipes_eof() {
                        try_reap();
                        return super::TerminationOutcome::ConfirmedExited;
                    }
                    let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                    let start = std::time::Instant::now();
                    let mut last_probe_err: Option<String> = None;
                    loop {
                        try_reap();
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        let alive = ops.is_tree_alive(pid);
                        if matches!(alive, Ok(false)) && pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        if let Err(err) = alive {
                            last_probe_err = Some(err.to_string());
                        }
                        let elapsed = start.elapsed();
                        if elapsed >= pipe_deadline {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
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
                match super::poll_windows_termination_step(
                    &mut ops,
                    pid,
                    policy,
                    elapsed,
                    &mut last_probe_err,
                ) {
                    super::WindowsPollDecision::Done(
                        super::TerminationOutcome::ConfirmedExited,
                    ) => {
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        if elapsed >= confirm_timeout {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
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
                    super::WindowsPollDecision::Done(outcome) => {
                        try_reap();
                        return outcome;
                    }
                    super::WindowsPollDecision::ContinueAfter(dur) => {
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
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "Windows",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            let policy = super::WindowsSupervisionPolicy {
                root_exited_early,
                job_assigned: self.job_assigned,
                confirm_timeout,
                poll_interval: std::time::Duration::from_millis(15),
            };

            if self.job_assigned {
                let mut ops = WindowsSyncOps { state: self };
                if let Some(outcome) = super::start_windows_termination_step(&mut ops, pid, policy)
                {
                    if outcome == super::TerminationOutcome::ConfirmedExited {
                        if pipe_monitor.has_read_failure() {
                            try_reap();
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                        let pipe_deadline =
                            confirm_timeout.min(std::time::Duration::from_millis(200));
                        let start = tokio::time::Instant::now();
                        let mut last_probe_err: Option<String> = None;
                        loop {
                            try_reap();
                            if pipe_monitor.has_read_failure() {
                                try_reap();
                                return super::TerminationOutcome::ExitUnconfirmed(
                                    pipe_monitor.read_failure_diagnostic("Windows", pid),
                                );
                            }
                            let alive = ops.is_tree_alive(pid);
                            if matches!(alive, Ok(false)) && pipe_monitor.all_pipes_eof() {
                                try_reap();
                                return super::TerminationOutcome::ConfirmedExited;
                            }
                            if let Err(err) = alive {
                                last_probe_err = Some(err.to_string());
                            }
                            let elapsed = start.elapsed();
                            if elapsed >= pipe_deadline {
                                try_reap();
                                return super::TerminationOutcome::ExitUnconfirmed(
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
                    match super::poll_windows_termination_step(
                        &mut ops,
                        pid,
                        policy,
                        elapsed,
                        &mut last_probe_err,
                    ) {
                        super::WindowsPollDecision::Done(
                            super::TerminationOutcome::ConfirmedExited,
                        ) => {
                            if pipe_monitor.has_read_failure() {
                                break super::TerminationOutcome::ExitUnconfirmed(
                                    pipe_monitor.read_failure_diagnostic("Windows", pid),
                                );
                            }
                            if pipe_monitor.all_pipes_eof() {
                                break super::TerminationOutcome::ConfirmedExited;
                            }
                            if elapsed >= confirm_timeout {
                                break super::TerminationOutcome::ExitUnconfirmed(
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
                        super::WindowsPollDecision::Done(outcome) => break outcome,
                        super::WindowsPollDecision::ContinueAfter(dur) => {
                            tokio::time::sleep(dur).await;
                        }
                    }
                };
                try_reap();
                return outcome;
            }

            let fallback_res = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                terminate_process_tree_step_async(pid, true),
            )
            .await;
            match fallback_res {
                Ok(Err(err)) => {
                    try_reap();
                    return super::TerminationOutcome::TerminationFailed(format!(
                        "Failed to terminate Windows process tree fallback for pid {pid}: {err}"
                    ));
                }
                Err(_) => {
                    try_reap();
                    return super::TerminationOutcome::TerminationFailed(format!(
                        "Timed out invoking taskkill fallback for pid {pid}"
                    ));
                }
                Ok(Ok(super::ProcessSignalOutcome::AlreadyExited)) => {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(format!(
                        "Windows process pid {pid} already exited without Job Object supervision; descendant exit unconfirmed"
                    ));
                }
                Ok(Ok(super::ProcessSignalOutcome::Signaled)) if root_exited_early => {
                    try_reap();
                    return super::TerminationOutcome::ExitUnconfirmed(format!(
                        "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
                    ));
                }
                Ok(Ok(super::ProcessSignalOutcome::Signaled)) => {}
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
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("Windows", pid),
                            );
                        }
                        if pipe_monitor.all_pipes_eof() {
                            try_reap();
                            return super::TerminationOutcome::ConfirmedExited;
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
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("Windows", pid),
                        );
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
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
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            try_reap();
            let Some(pid) = self.root_pid.filter(|&p| p > 0) else {
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
                    "Windows",
                    0,
                    pipe_monitor,
                    0,
                );
            };
            if !self.job_assigned {
                return super::TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process pid {pid} has no Job Object supervision; descendant exit unconfirmed"
                ));
            }
            let Some(job) = self.job.as_ref() else {
                return super::TerminationOutcome::ExitUnconfirmed(format!(
                    "Missing Windows Job Object handle for pid {pid}; descendant exit unconfirmed"
                ));
            };
            let poll_interval = std::time::Duration::from_millis(15);
            let start = tokio::time::Instant::now();
            let mut last_probe_err: Option<String> = None;
            loop {
                try_reap();
                if pipe_monitor.has_read_failure() {
                    return super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("Windows", pid),
                    );
                }
                match job.active_processes() {
                    Ok(0) => {
                        if pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ConfirmedExited;
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        last_probe_err = Some(err.to_string());
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= confirm_timeout {
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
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

    /// Windows 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Windows
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_windows_os_policy_to(cmd, policy);
        }
    }

    pub(crate) fn set_std_creation_flags(cmd: &mut std::process::Command, flags: u32) {
        cmd.creation_flags(flags);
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
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let _ = force_kill;
        let pid_str = pid.to_string();
        let mut std_cmd = std::process::Command::new("taskkill");
        std_cmd
            .args(["/F", "/T", "/PID", &pid_str])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        set_std_creation_flags(&mut std_cmd, super::CREATE_NO_WINDOW);
        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "taskkill timed out")
            })??;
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
        set_std_creation_flags(&mut std_cmd, super::CREATE_NO_WINDOW);
        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "tasklist timed out")
            })??;
        classify_windows_tasklist_output(pid, &output)
    }

    #[allow(dead_code)]
    pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        let _ = (path, mode);
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn is_non_root_user() -> bool {
        true
    }

    pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
        let _ = path;
        Ok(())
    }

    pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
    }

    pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
        let text = String::from_utf8_lossy(bytes);
        std::env::split_paths(text.as_ref())
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    }

    pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        let text = std::str::from_utf8(bytes)
            .map_err(|err| format!("Non-UTF-8 git path pointer on Windows: {err}"))?;
        Ok(std::path::PathBuf::from(text))
    }

    /// 通过 Win32 `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` 原地原子替换文件，绝不先删除旧目标文件
    pub(crate) fn atomic_replace_file(
        src: &std::path::Path,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子替换的源路径与目标路径不能为空",
            ));
        }
        let src_wide = os_str_to_wide_nul(src.as_os_str())?;
        let dst_wide = os_str_to_wide_nul(dst.as_os_str())?;
        // SAFETY: src_wide 与 dst_wide 均为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲，仅在同步调用期间借用
        let ok = unsafe {
            MoveFileExW(
                src_wide.as_ptr(),
                dst_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    fn windows_path_starts_with_ci(candidate: &std::path::Path, base: &std::path::Path) -> bool {
        let cand_lower = candidate.to_string_lossy().to_ascii_lowercase();
        let base_lower = base.to_string_lossy().to_ascii_lowercase();
        let cand_norm = cand_lower.trim_end_matches('\\');
        let base_norm = base_lower.trim_end_matches('\\');
        if cand_norm == base_norm {
            return true;
        }
        cand_norm
            .strip_prefix(base_norm)
            .is_some_and(|rest| rest.starts_with('\\'))
    }

    /// 校验单个 Windows 候选 `curl.exe` 路径：必须存在、为常规文件、非目录、非符号链接且拒绝不可信重解析
    #[allow(dead_code)]
    pub(crate) fn validate_trusted_curl_candidate(
        candidate: &std::path::Path,
        trusted_dirs: &[&std::path::Path],
    ) -> Result<std::path::PathBuf, String> {
        use std::os::windows::fs::MetadataExt;

        if !candidate.is_absolute() {
            return Err(format!(
                "拒绝非绝对路径 Windows curl 候选: '{}'",
                candidate.display()
            ));
        }

        let symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
            format!(
                "受信任 Windows curl 路径 '{}' 不存在或不可访问: {err}",
                candidate.display()
            )
        })?;
        if symlink_meta.file_type().is_dir() {
            return Err(format!(
                "拒绝目录路径作为 Windows curl 可执行文件: '{}'",
                candidate.display()
            ));
        }
        if symlink_meta.file_type().is_symlink() {
            return Err(format!(
                "拒绝符号链接作为受信任 Windows curl 可执行文件: '{}'",
                candidate.display()
            ));
        }

        let is_reparse = (symlink_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        let canonical = std::fs::canonicalize(candidate).map_err(|err| {
            format!(
                "规范化 Windows curl 路径 '{}' 失败: {err}",
                candidate.display()
            )
        })?;

        let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
        for &dir in trusted_dirs {
            if let Ok(canon_dir) = std::fs::canonicalize(dir) {
                canonical_trusted_dirs.push(canon_dir);
            }
        }
        if canonical_trusted_dirs.is_empty() {
            return Err(format!(
                "无法解析受信任 Windows 系统目录，拒绝使用 '{}'",
                candidate.display()
            ));
        }

        let in_trusted_dir = canonical_trusted_dirs
            .iter()
            .any(|dir| windows_path_starts_with_ci(&canonical, dir));
        if !in_trusted_dir {
            return Err(format!(
                "拒绝重解析或重定向到受信任目录之外的 Windows curl 路径: '{}' (规范路径 '{}')",
                candidate.display(),
                canonical.display()
            ));
        }

        if is_reparse {
            let parent_canon = candidate
                .parent()
                .and_then(|p| std::fs::canonicalize(p).ok())
                .ok_or_else(|| {
                    format!(
                        "无法核验重解析 Windows curl 父目录: '{}'",
                        candidate.display()
                    )
                })?;
            if !windows_path_starts_with_ci(&canonical, &parent_canon) {
                return Err(format!(
                    "拒绝不可信重解析点 Windows curl 路径: '{}' -> '{}'",
                    candidate.display(),
                    canonical.display()
                ));
            }
        }

        let target_meta = std::fs::metadata(&canonical).map_err(|err| {
            format!(
                "无法读取规范 Windows curl 路径 '{}' 元数据: {err}",
                canonical.display()
            )
        })?;
        if !target_meta.is_file() {
            return Err(format!(
                "拒绝非常规文件 Windows curl 路径: '{}'",
                canonical.display()
            ));
        }

        Ok(candidate.to_path_buf())
    }

    /// 通过 `kernel32.dll` 的 Win32 FFI `GetSystemDirectoryW` 获取操作系统真实系统目录
    /// （支持动态缓冲区扩容与截断校验，绝不信任可被劫持的继承环境变量 `SystemRoot`）
    fn query_windows_system_directory(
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

    /// 仅通过 Win32 `GetSystemDirectoryW` 获取操作系统真实系统目录并校验 `<System32>\curl.exe`
    /// （绝不信任可被劫持的继承环境变量 `SystemRoot`）
    pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
        use std::os::windows::fs::MetadataExt;

        let (system32_dir, windows_root_opt) = query_windows_system_directory()?;
        let candidate = system32_dir.join("curl.exe");

        if let Some(ref system_root_dir) = windows_root_opt {
            let root_meta = std::fs::symlink_metadata(system_root_dir).map_err(|err| {
                format!(
                    "Windows 系统根目录 '{}' 不存在或不可访问: {err}",
                    system_root_dir.display()
                )
            })?;
            if !root_meta.is_dir()
                || root_meta.file_type().is_symlink()
                || (root_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(format!(
                    "拒绝无效或重解析点形式的 Windows 系统根目录: '{}'",
                    system_root_dir.display()
                ));
            }
        }

        let sys32_meta = std::fs::symlink_metadata(&system32_dir).map_err(|err| {
            format!(
                "Windows System32 目录 '{}' 不存在或不可访问: {err}",
                system32_dir.display()
            )
        })?;
        if !sys32_meta.is_dir()
            || sys32_meta.file_type().is_symlink()
            || (sys32_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(format!(
                "拒绝无效或重解析点形式的 System32 目录: '{}'",
                system32_dir.display()
            ));
        }

        let winsxs_dir = windows_root_opt.map(|root| root.join("WinSxS"));
        let mut trusted_dirs: Vec<&std::path::Path> = vec![system32_dir.as_path()];
        if let Some(ref winsxs) = winsxs_dir {
            trusted_dirs.push(winsxs.as_path());
        }
        validate_trusted_curl_candidate(&candidate, &trusted_dirs)
    }

    /// 返回通过 Win32 `GetSystemDirectoryW` 获取的 Windows 最小受信任系统目录（绝不信任环境变量 `SystemRoot`）
    pub(crate) fn trusted_curl_path_env() -> String {
        query_windows_system_directory()
            .map(|(system32_dir, _)| system32_dir.to_string_lossy().into_owned())
            .unwrap_or_else(|_| r"C:\Windows\System32".to_string())
    }

    #[allow(dead_code)]
    pub(crate) fn read_regular_file_nonblocking(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        use std::os::windows::io::AsRawHandle;

        let meta = std::fs::metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path is not a regular file",
            ));
        }
        let mut file = std::fs::OpenOptions::new().read(true).open(path)?;
        // SAFETY: file.as_raw_handle() 为刚刚成功打开的有效 Windows 文件句柄（RawHandle 即 WinHandle）
        let file_type = unsafe { GetFileType(file.as_raw_handle()) };
        if file_type != FILE_TYPE_DISK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened Windows handle is not a disk regular file",
            ));
        }
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    #[allow(dead_code)]
    pub(crate) fn create_special_nonregular_entry_for_test(
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        // 指向不存在服务端的命名管道设备路径，用于验证非阻塞与非普通文件拒绝语义
        let pipe_target = std::path::PathBuf::from(format!(
            r"\\.\pipe\turret-nonblock-test-{}",
            std::process::id()
        ));
        std::os::windows::fs::symlink_file(&pipe_target, path)
    }

    #[allow(dead_code)]
    pub(crate) fn remove_special_nonregular_entry_for_test(
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    }

    #[allow(dead_code)]
    pub(crate) fn verify_nonblocking_special_device_rejection_for_test(
        temp_dir: &std::path::Path,
    ) -> Result<(), String> {
        let nul_dev = std::path::Path::new(r"\\.\NUL");
        if read_regular_file_nonblocking(nul_dev).is_ok() {
            return Err(r"read_regular_file_nonblocking unexpectedly accepted \\.\NUL".to_string());
        }
        if inspect_regular_file_nofollow(nul_dev).is_ok() {
            return Err(r"inspect_regular_file_nofollow unexpectedly accepted \\.\NUL".to_string());
        }
        let link_path = temp_dir.join(format!("turret-special-nul-link-{}", std::process::id()));
        let _ = remove_special_nonregular_entry_for_test(&link_path);
        std::os::windows::fs::symlink_file(nul_dev, &link_path).map_err(|err| {
            format!(
                "Failed creating Windows special device symlink '{}': {err}",
                link_path.display()
            )
        })?;
        let read_res = read_regular_file_nonblocking(&link_path);
        let inspect_res = inspect_regular_file_nofollow(&link_path);
        let _ = remove_special_nonregular_entry_for_test(&link_path);
        if read_res.is_ok() {
            return Err(
                r"read_regular_file_nonblocking unexpectedly accepted symlink to \\.\NUL"
                    .to_string(),
            );
        }
        if inspect_res.is_ok() {
            return Err(
                r"inspect_regular_file_nofollow unexpectedly accepted symlink to \\.\NUL"
                    .to_string(),
            );
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn create_file_symlink_for_test(
        target: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    #[allow(dead_code)]
    pub(crate) fn create_dir_reparse_or_symlink_for_test(
        target_dir: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        let template_spec = super::build_git_command_spec(
            super::PlatformTarget::Windows,
            None,
            &[],
            None,
            super::AuthMode::BackgroundNonInteractive,
            super::PathResolutionMode::BuiltinFastPaths,
        );
        let os_spec = super::OsCommandSpec {
            program: std::ffi::OsString::from("cmd.exe"),
            args: vec![
                std::ffi::OsString::from("/C"),
                std::ffi::OsString::from("mklink"),
                std::ffi::OsString::from("/J"),
                strip_windows_verbatim_prefix_for_cmd(link),
                strip_windows_verbatim_prefix_for_cmd(target_dir),
            ],
            cwd: link.parent().map(std::path::Path::to_path_buf),
            policy: template_spec.policy,
        };
        let out = super::build_std_command_os(&os_spec).output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "Windows mklink /J failed: stdout={}, stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    #[allow(dead_code)]
    const CRED_TYPE_GENERIC: u32 = 1;
    #[allow(dead_code)]
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    #[allow(dead_code)]
    const ERROR_NOT_FOUND_WIN32: i32 = 1168;
    #[allow(dead_code)]
    const ERROR_NO_SUCH_LOGON_SESSION: i32 = 1312;
    #[allow(dead_code)]
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    #[allow(dead_code)]
    const ERROR_NOT_SUPPORTED_WIN32: i32 = 50;
    #[allow(dead_code)]
    const RPC_S_SERVER_UNAVAILABLE: i32 = 1722;
    #[allow(dead_code)]
    const ERROR_INVALID_PARAMETER_WIN32: i32 = 87;

    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct WinFileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: WinFileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut std::ffi::c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[allow(dead_code)]
    #[link(name = "advapi32")]
    extern "system" {
        fn CredWriteW(credential: *mut CredentialW, flags: u32) -> i32;
        fn CredReadW(
            target_name: *const u16,
            cred_type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut std::ffi::c_void);
    }

    #[allow(dead_code)]
    struct WinCredGuard(*mut CredentialW);

    impl Drop for WinCredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: 指针由 Win32 CredReadW 分配且仅在此释放一次
                unsafe {
                    CredFree(self.0.cast::<std::ffi::c_void>());
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[allow(dead_code)]
    struct ZeroizeVecGuard(Vec<u8>);

    impl Drop for ZeroizeVecGuard {
        fn drop(&mut self) {
            for byte in self.0.iter_mut() {
                // SAFETY: byte 来自有效可变引用，write_volatile 防止编译器擦除优化
                unsafe {
                    std::ptr::write_volatile(std::ptr::from_mut(byte), 0u8);
                }
            }
            for slot in self.0.spare_capacity_mut() {
                // SAFETY: slot 指向已分配容量内的有效槽位
                unsafe {
                    std::ptr::write_volatile(slot.as_mut_ptr(), 0u8);
                }
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            self.0.clear();
        }
    }

    #[allow(dead_code)]
    fn map_win32_cred_error(code: i32) -> super::NativeKeychainError {
        match code {
            ERROR_NOT_FOUND_WIN32 => super::NativeKeychainError::NotFound,
            ERROR_ACCESS_DENIED | ERROR_NO_SUCH_LOGON_SESSION | ERROR_PRIVILEGE_NOT_HELD => {
                super::NativeKeychainError::AccessDenied(code)
            }
            ERROR_NOT_SUPPORTED_WIN32 | RPC_S_SERVER_UNAVAILABLE => {
                super::NativeKeychainError::Unavailable(code)
            }
            other => super::NativeKeychainError::Io(other),
        }
    }

    #[allow(dead_code)]
    fn last_win32_cred_error() -> super::NativeKeychainError {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        map_win32_cred_error(code)
    }

    #[allow(dead_code)]
    fn encode_utf16_nul(raw: &str) -> Result<Vec<u16>, super::NativeKeychainError> {
        if raw.contains('\0') {
            return Err(super::NativeKeychainError::Io(
                ERROR_INVALID_PARAMETER_WIN32,
            ));
        }
        let mut wide: Vec<u16> = raw.encode_utf16().collect();
        wide.push(0);
        Ok(wide)
    }

    #[allow(dead_code)]
    fn build_windows_cred_target(
        service: &str,
        account: &str,
    ) -> Result<Vec<u16>, super::NativeKeychainError> {
        let target = format!("{service}:{account}");
        encode_utf16_nul(&target)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_set_secret(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), super::NativeKeychainError> {
        let mut target_wide = build_windows_cred_target(service, account)?;
        let mut user_wide = encode_utf16_nul(account)?;
        let blob_size = u32::try_from(secret.len())
            .map_err(|_| super::NativeKeychainError::Io(ERROR_INVALID_PARAMETER_WIN32))?;
        let mut blob_guard = ZeroizeVecGuard(secret.to_vec());
        let blob_ptr = if blob_size == 0 {
            std::ptr::null_mut()
        } else {
            blob_guard.0.as_mut_ptr()
        };
        let mut cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_wide.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            last_written: WinFileTime::default(),
            credential_blob_size: blob_size,
            credential_blob: blob_ptr,
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: std::ptr::null_mut(),
            target_alias: std::ptr::null_mut(),
            user_name: user_wide.as_mut_ptr(),
        };
        // SAFETY: target_wide / user_wide 以 NUL 结尾，blob_guard 在 CredWriteW 返回后才 Drop 擦除
        let ok = unsafe { CredWriteW(&mut cred, 0) };
        let result = if ok != 0 {
            Ok(())
        } else {
            Err(last_win32_cred_error())
        };
        drop(blob_guard);
        result
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_get_secret(
        service: &str,
        account: &str,
    ) -> Result<Vec<u8>, super::NativeKeychainError> {
        let target_wide = build_windows_cred_target(service, account)?;
        let mut cred_ptr: *mut CredentialW = std::ptr::null_mut();
        // SAFETY: target_wide 为 NUL 结尾 UTF-16 串，输出指针由 WinCredGuard 保证释放
        let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = last_win32_cred_error();
            let _guard = WinCredGuard(cred_ptr);
            return Err(err);
        }
        let guard = WinCredGuard(cred_ptr);
        if guard.0.is_null() {
            return Err(super::NativeKeychainError::Io(
                ERROR_INVALID_PARAMETER_WIN32,
            ));
        }
        // SAFETY: CredReadW 成功返回非空 CREDENTIALW 指针，受 guard 生命周期保护
        let cred = unsafe { &*guard.0 };
        let len = usize::try_from(cred.credential_blob_size)
            .map_err(|_| super::NativeKeychainError::Io(ERROR_INVALID_PARAMETER_WIN32))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if cred.credential_blob.is_null() {
            return Err(super::NativeKeychainError::Io(
                ERROR_INVALID_PARAMETER_WIN32,
            ));
        }
        // SAFETY: credential_blob 非空且长度由 Win32 CredReadW 保证有效
        let bytes = unsafe { std::slice::from_raw_parts(cred.credential_blob, len).to_vec() };
        Ok(bytes)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_delete_secret(
        service: &str,
        account: &str,
    ) -> Result<(), super::NativeKeychainError> {
        let target_wide = build_windows_cred_target(service, account)?;
        // SAFETY: target_wide 为有效 NUL 结尾 UTF-16 串
        let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok != 0 {
            Ok(())
        } else {
            Err(last_win32_cred_error())
        }
    }

    /// 读取路径自身底层文件/目录身份（不跟随重解析点与符号链接）
    pub(crate) fn symlink_file_identity(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when querying file identity",
            ));
        }
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        // SAFETY: path_wide 为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲
        let raw_handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核文件/目录句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        Ok(super::FileIdentity {
            volume_id: u64::from(info.dw_volume_serial_number),
            file_id_high: 0,
            file_id_low,
        })
    }

    /// 检测路径自身是否为符号链接或任意 Windows 重解析点（含 Junction、Mount Point、AppExecLink 等，绝不跟随目标）
    pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
        use std::os::windows::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
    }

    /// 通过 Win32 `GetFinalPathNameByHandleW` 直接向内核反查已打开句柄当前对应的最终规范路径（UTF-16 单元序列）
    fn query_final_path_by_handle(handle: WinHandle) -> std::io::Result<Vec<u16>> {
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

    /// 以不跟随重解析点且不含 `FILE_SHARE_DELETE` 的方式打开单个目录句柄并核验其为真实非重解析点目录
    fn open_single_pinned_dir_handle_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<(OwnedWinHandle, super::FileIdentity)> {
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        // SAFETY: path_wide 为 NUL 结尾有效 UTF-16 路径；仅授予 FILE_SHARE_READ | FILE_SHARE_WRITE
        // （不含 FILE_SHARE_DELETE），确保当前打开的目录对象自身在句柄存活期间不可被删除或重命名；
        // 同时携带 FILE_FLAG_OPEN_REPARSE_POINT 绝不跟随 Junction/Mount Point/符号链接。
        let raw_handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核目录句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing Windows reparse point when pinning directory",
            ));
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing non-directory when pinning directory",
            ));
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        Ok((
            handle,
            super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low,
            },
        ))
    }

    /// 以不跟随任何重解析点的方式内核级打开常规文件句柄并返回 `(RegularFileNoFollowInfo, File)`：
    /// - `allow_delete_share = false`：仅授予 `FILE_SHARE_READ`（不含 `FILE_SHARE_WRITE | FILE_SHARE_DELETE`），用于原子校验并读取字节；
    /// - `allow_delete_share = true`：仅授予 `FILE_SHARE_READ | FILE_SHARE_DELETE`（不含 `FILE_SHARE_WRITE`），阻止外部原地修改同时允许 Git 原子替换。
    fn open_regular_file_handle_nofollow(
        path: &std::path::Path,
        allow_delete_share: bool,
    ) -> std::io::Result<(super::RegularFileNoFollowInfo, std::fs::File)> {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when verifying regular file identity",
            ));
        }
        // 打开句柄前先执行非跟随元数据检查，防止打开重解析点、目录或命名管道端点
        {
            use std::os::windows::fs::MetadataExt;
            let pre_meta = std::fs::symlink_metadata(path)?;
            if pre_meta.file_type().is_symlink()
                || (pre_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing Windows reparse point when expecting regular file",
                ));
            }
            if !pre_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing non-regular file when expecting regular file",
                ));
            }
        }
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        let share_mode = if allow_delete_share {
            FILE_SHARE_READ | FILE_SHARE_DELETE
        } else {
            FILE_SHARE_READ
        };
        // SAFETY: path_wide 为不含嵌入 NUL 且以 NUL 结尾的有效 UTF-16 路径缓冲；
        // 仅设 FILE_FLAG_OPEN_REPARSE_POINT（不设 FILE_FLAG_BACKUP_SEMANTICS），拒绝目录且绝不跟随重解析点
        let raw_handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ,
                share_mode,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        // SAFETY: handle 为有效打开句柄，拒绝管道/字符设备等非磁盘文件类型
        if unsafe { GetFileType(handle.raw()) } != FILE_TYPE_DISK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing non-disk Windows handle (pipe/device) when expecting regular file",
            ));
        }
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核文件句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing Windows reparse point when expecting regular file",
            ));
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing directory when expecting regular file",
            ));
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        let file_info = super::RegularFileNoFollowInfo {
            identity: super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low,
            },
            nlink: u64::from(info.n_number_of_links),
            readonly: (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0,
        };
        // SAFETY: handle.into_raw() 移交唯一所有权给 std::fs::File
        let file = unsafe { std::fs::File::from_raw_handle(handle.into_raw()) };
        Ok((file_info, file))
    }

    /// 以不跟随任何重解析点的方式内核级打开常规文件句柄并核验文件属性、硬链接数与节点身份（拒绝目录、符号链接与全部重解析点）
    pub(crate) fn inspect_regular_file_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::RegularFileNoFollowInfo> {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when verifying regular file identity",
            ));
        }
        {
            use std::os::windows::fs::MetadataExt;
            let pre_meta = std::fs::symlink_metadata(path)?;
            if pre_meta.file_type().is_symlink()
                || (pre_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing Windows reparse point when expecting regular file",
                ));
            }
            if !pre_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing non-regular file when expecting regular file",
                ));
            }
        }
        let path_wide = os_str_to_wide_nul(path.as_os_str())?;
        // 优先尝试仅 FILE_SHARE_READ（不允许并发写删）；若遇到无读权限或共享冲突再降级仅查元数据（desired_access = 0）
        let raw_handle = unsafe {
            let h = CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            );
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                h
            } else {
                CreateFileW(
                    path_wide.as_ptr(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            }
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        // SAFETY: handle 为有效打开句柄，拒绝管道/设备等非磁盘文件
        if unsafe { GetFileType(handle.raw()) } != FILE_TYPE_DISK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing non-disk Windows handle when inspecting regular file",
            ));
        }
        let mut info = ByHandleFileInformation::default();
        // SAFETY: handle 为有效内核文件句柄，info 具备精确 Win32 ABI 布局
        let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing Windows reparse point when expecting regular file",
            ));
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing directory when expecting regular file",
            ));
        }
        let file_id_low =
            (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
        Ok(super::RegularFileNoFollowInfo {
            identity: super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low,
            },
            nlink: u64::from(info.n_number_of_links),
            readonly: (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0,
        })
    }

    /// 以不跟随任何重解析点的方式内核级打开常规文件句柄并核验文件属性与节点身份（拒绝目录、符号链接与全部重解析点）
    pub(crate) fn open_regular_file_identity_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        inspect_regular_file_nofollow(path).map(|info| info.identity)
    }

    /// Windows 钉住目录句柄：
    /// - 以不含 `FILE_SHARE_DELETE` 的共享模式同时持有目标目录与全部已打开祖先目录句柄，按 Win32 `CreateFileW` 对象级共享语义阻止整条目录链对象在持有期间被删除或重命名；
    /// - 每次子项访问与子进程绑定均经 `GetFinalPathNameByHandleW` 校验内核句柄最终路径未漂移；
    /// - 注意：目录句柄本身无法替代对独立 `git.exe` 进程内部路径解析的约束，仍须配合写前/启动边界/写后非跟随校验与既有 `config` 无写共享句柄共同生效。
    pub(crate) struct OsPinnedDirectory {
        handle: OwnedWinHandle,
        _ancestor_handles: Vec<OwnedWinHandle>,
        path: std::path::PathBuf,
        final_path_wide: Vec<u16>,
        identity: super::FileIdentity,
    }

    impl OsPinnedDirectory {
        pub(crate) fn identity(&self) -> super::FileIdentity {
            self.identity
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.path
        }

        fn verify_pinned_handle_unchanged(&self) -> std::io::Result<()> {
            let live_final = query_final_path_by_handle(self.handle.raw())?;
            if live_final != self.final_path_wide {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned Windows directory final handle path drifted",
                ));
            }
            let live_dir_id = symlink_file_identity(&self.path)?;
            if live_dir_id != self.identity {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned directory identity drifted on path during verification",
                ));
            }
            Ok(())
        }

        pub(crate) fn inspect_child_entry_nofollow(
            &self,
            name: &str,
        ) -> std::io::Result<Option<super::PinnedChildEntryInfo>> {
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            let meta = match std::fs::symlink_metadata(&child_path) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err),
            };
            if is_symlink_or_reparse_point(&child_path)? {
                return Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse));
            }
            if !meta.file_type().is_file() {
                return Ok(Some(super::PinnedChildEntryInfo::OtherFileType));
            }
            let info = inspect_regular_file_nofollow(&child_path)?;
            Ok(Some(super::PinnedChildEntryInfo::RegularFile(info)))
        }

        pub(crate) fn open_child_regular_file_nofollow(
            &self,
            name: &str,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
        }

        pub(crate) fn open_child_regular_file_nofollow_os(
            &self,
            name: &std::ffi::OsStr,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            match open_regular_file_handle_nofollow(&child_path, allow_delete_share) {
                Ok(pair) => Ok(Some(pair)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn unlink_verified_child_entry_nofollow_with_barrier<FFile, FLink, FCommit>(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
            expect_symlink: bool,
            expected_max_nlink: u64,
            expected_len: u64,
            verify_file_stream: FFile,
            verify_symlink_target: FLink,
            before_atomic_commit: FCommit,
        ) -> std::io::Result<()>
        where
            FFile: FnOnce(&mut std::fs::File) -> std::io::Result<bool>,
            FLink: FnOnce(&[u8]) -> bool,
            FCommit: FnOnce(),
        {
            use std::os::windows::io::AsRawHandle;

            const FILE_ATTRIBUTE_READONLY: u32 = 0x0001;
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            let child_wide = os_str_to_wide_nul(child_path.as_os_str())?;

            if expect_symlink {
                // SAFETY: 不跟随重解析点且仅授予 FILE_SHARE_READ 打开符号链接自身句柄，核验身份与目标内容后经同一句柄标记删除
                let raw_handle = unsafe {
                    CreateFileW(
                        child_wide.as_ptr(),
                        DELETE_ACCESS,
                        FILE_SHARE_READ,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                        std::ptr::null_mut(),
                    )
                };
                if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
                    return Err(std::io::Error::last_os_error());
                }
                let handle = OwnedWinHandle(raw_handle);
                let mut info = ByHandleFileInformation::default();
                if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Expected symlink/reparse entry drifted to non-reparse entry before delete",
                    ));
                }
                let actual = super::FileIdentity {
                    volume_id: u64::from(info.dw_volume_serial_number),
                    file_id_high: 0,
                    file_id_low: (u64::from(info.n_file_index_high) << 32)
                        | u64::from(info.n_file_index_low),
                };
                if actual != expected_identity {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Symlink entry identity drifted before handle-anchored delete",
                    ));
                }
                let target = std::fs::read_link(&child_path)?;
                let target_bytes = target.as_os_str().as_encoded_bytes();
                if target_bytes.len() as u64 != expected_len || !verify_symlink_target(target_bytes)
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Symlink target bytes drifted before handle-anchored delete",
                    ));
                }
                before_atomic_commit();
                let disp = FileDispositionInfo { delete_file: 1 };
                let ok = unsafe {
                    SetFileInformationByHandle(
                        handle.raw(),
                        FILE_DISPOSITION_INFO_CLASS,
                        std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                        std::mem::size_of::<FileDispositionInfo>() as u32,
                    )
                };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                return Ok(());
            }

            // 普通文件（含多硬链接 .git/objects/ 文件与只读文件）：
            // 单次以 GENERIC_READ | DELETE | FILE_WRITE_ATTRIBUTES 与 FILE_SHARE_READ（禁止并发写删）打开句柄，
            // 在同一句柄内依次核验类型、节点身份、硬链接上限、长度与完整内容流，仅在单硬链接时清除只读属性并原子标记删除
            let raw_handle = unsafe {
                CreateFileW(
                    child_wide.as_ptr(),
                    GENERIC_READ | DELETE_ACCESS | FILE_WRITE_ATTRIBUTES,
                    FILE_SHARE_READ,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let handle = OwnedWinHandle(raw_handle);
            if unsafe { GetFileType(handle.raw()) } != FILE_TYPE_DISK {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to unlink non-disk Windows handle",
                ));
            }
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to unlink directory entry via unlink_verified_child_entry_nofollow",
                ));
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to unlink unexpected reparse point via regular file delete",
                ));
            }
            let actual = super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(info.n_file_index_high) << 32)
                    | u64::from(info.n_file_index_low),
            };
            let actual_len =
                (u64::from(info.n_file_size_high) << 32) | u64::from(info.n_file_size_low);
            let actual_nlink = u64::from(info.n_number_of_links);
            if actual != expected_identity
                || actual_nlink == 0
                || actual_nlink > expected_max_nlink
                || actual_len != expected_len
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child file identity, link count, or length drifted before handle-anchored delete",
                ));
            }

            // SAFETY: 移交唯一所有权至 std::fs::File，在校验内容与执行 FileDispositionInfo 期间持续独占持有该句柄
            let mut file = unsafe { std::fs::File::from_raw_handle(handle.into_raw()) };
            if !verify_file_stream(&mut file)? {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child file content digest drifted before handle-anchored delete",
                ));
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0 {
                // NARROW-P1-04：Windows 上文件属性由所有硬链接共享，严禁清除多硬链接文件的只读属性以免污染源仓共享对象
                if actual_nlink > 1 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Refusing to clear readonly attribute on multi-hardlinked Windows file",
                    ));
                }
                let cleared = info.dw_file_attributes & !FILE_ATTRIBUTE_READONLY;
                let basic = FileBasicInfo {
                    creation_time: 0,
                    last_access_time: 0,
                    last_write_time: 0,
                    change_time: 0,
                    file_attributes: if cleared == 0 {
                        FILE_ATTRIBUTE_NORMAL
                    } else {
                        cleared
                    },
                };
                let ok_attr = unsafe {
                    SetFileInformationByHandle(
                        file.as_raw_handle(),
                        FILE_BASIC_INFO_CLASS,
                        std::ptr::from_ref(&basic).cast::<std::ffi::c_void>(),
                        std::mem::size_of::<FileBasicInfo>() as u32,
                    )
                };
                if ok_attr == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            before_atomic_commit();
            let disp = FileDispositionInfo { delete_file: 1 };
            let ok = unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FILE_DISPOSITION_INFO_CLASS,
                    std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                    std::mem::size_of::<FileDispositionInfo>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            drop(file);
            Ok(())
        }

        pub(crate) fn rmdir_child_dir_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
        ) -> std::io::Result<()> {
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
            self.verify_pinned_handle_unchanged()?;
            let child_path = self.path.join(name);
            let child_wide = os_str_to_wide_nul(child_path.as_os_str())?;
            let raw_handle = unsafe {
                CreateFileW(
                    child_wide.as_ptr(),
                    DELETE_ACCESS,
                    FILE_SHARE_READ,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let handle = OwnedWinHandle(raw_handle);
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                || (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Refusing to rmdir non-directory or reparse point",
                ));
            }
            let actual = super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(info.n_file_index_high) << 32)
                    | u64::from(info.n_file_index_low),
            };
            if actual != expected_identity {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child directory identity drifted before handle-anchored rmdir",
                ));
            }
            let disp = FileDispositionInfo { delete_file: 1 };
            let ok = unsafe {
                SetFileInformationByHandle(
                    handle.raw(),
                    FILE_DISPOSITION_INFO_CLASS,
                    std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                    std::mem::size_of::<FileDispositionInfo>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn bind_command_cwd(
            &self,
            cmd: &mut std::process::Command,
        ) -> std::io::Result<()> {
            self.verify_pinned_handle_unchanged()?;
            cmd.current_dir(&self.path);
            Ok(())
        }

        pub(crate) fn bind_strict_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_ancestors_and_dir: &[(std::path::PathBuf, super::FileIdentity)],
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<std::sync::Arc<[u8]>>,
        ) -> std::io::Result<()> {
            self.verify_pinned_handle_unchanged()?;
            for (anc_path, expected_id) in expected_ancestors_and_dir {
                if is_symlink_or_reparse_point(anc_path)? {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Ancestor path became reparse point before Windows command bind",
                    ));
                }
                if symlink_file_identity(anc_path)? != *expected_id {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Ancestor directory identity drifted before Windows command bind",
                    ));
                }
            }
            self.verify_config_entry_for_identity_bind(
                expected_config_identity,
                expected_config_bytes.as_deref(),
            )?;
            cmd.current_dir(&self.path);
            Ok(())
        }

        pub(crate) fn bind_pinned_fd_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<std::sync::Arc<[u8]>>,
        ) -> std::io::Result<()> {
            self.verify_pinned_handle_unchanged()?;
            self.verify_config_entry_for_identity_bind(
                expected_config_identity,
                expected_config_bytes.as_deref(),
            )?;
            cmd.current_dir(&self.path);
            Ok(())
        }

        fn verify_config_entry_for_identity_bind(
            &self,
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<&[u8]>,
        ) -> std::io::Result<()> {
            use std::io::Read;

            if self.inspect_child_entry_nofollow("config.lock")?.is_some() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "Unexpected config.lock present before Windows command bind",
                ));
            }
            match (
                self.open_child_regular_file_nofollow("config", false)?,
                expected_config_identity,
            ) {
                (None, None) => Ok(()),
                (Some((info, mut file)), Some(exp)) if info.identity == exp && info.nlink == 1 => {
                    if let Some(exp_bytes) = expected_config_bytes {
                        let mut actual = Vec::with_capacity(exp_bytes.len());
                        file.read_to_end(&mut actual)?;
                        if actual.as_slice() != exp_bytes {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "Config file bytes drifted before Windows command bind",
                            ));
                        }
                    }
                    Ok(())
                }
                _ => Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Config file identity or link state drifted before Windows command bind",
                )),
            }
        }
    }

    /// 以非跟随重解析点且不含 `FILE_SHARE_DELETE` 的方式打开目标目录及其整条祖先目录链句柄，并记录内核最终规范路径
    pub(crate) fn open_pinned_directory_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<OsPinnedDirectory> {
        if path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Path must not be empty when pinning directory",
            ));
        }
        let canonical = std::fs::canonicalize(path)?;
        let (handle, identity) = open_single_pinned_dir_handle_nofollow(&canonical)?;
        let final_path_wide = query_final_path_by_handle(handle.raw())?;

        // 沿规范路径向上逐级以不含 FILE_SHARE_DELETE 方式钉住全部祖先目录（跳过无法打开的卷根外权限受限顶层时若非盘符根则拒绝）
        let mut ancestor_handles = Vec::new();
        let mut cur = canonical.parent();
        while let Some(anc) = cur {
            if anc.as_os_str().is_empty() {
                break;
            }
            match open_single_pinned_dir_handle_nofollow(anc) {
                Ok((anc_handle, _)) => ancestor_handles.push(anc_handle),
                Err(err) => {
                    // 仅允许在最顶层盘符根本身（parent 为 None）因卷权限不可打开时跳过，其余任意中间祖先必须成功钉住且非重解析点
                    if anc.parent().is_some() {
                        return Err(err);
                    }
                    break;
                }
            }
            cur = anc.parent();
        }

        // 二次核验路径与已打开句柄身份完全一致，杜绝打开祖先链期间的路径漂移
        if is_symlink_or_reparse_point(path)?
            || symlink_file_identity(path)? != identity
            || query_final_path_by_handle(handle.raw())? != final_path_wide
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path drifted while pinning ancestor chain",
            ));
        }

        Ok(OsPinnedDirectory {
            handle,
            _ancestor_handles: ancestor_handles,
            path: canonical,
            final_path_wide,
            identity,
        })
    }

    /// 通过 Win32 `MoveFileExW(flags = 0)` 执行原子无覆盖目录交付（不带 `MOVEFILE_REPLACE_EXISTING`）
    pub(crate) fn rename_dir_no_replace(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子无覆盖目录重命名的源路径与目标路径不能为空",
            ));
        }
        let src_wide = os_str_to_wide_nul(from.as_os_str())?;
        let dst_wide = os_str_to_wide_nul(to.as_os_str())?;
        // SAFETY: src_wide 与 dst_wide 均为以 NUL 结尾的有效 UTF-16 路径，flags=0 严禁覆盖已有目标
        let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), 0) };
        if ok != 0 {
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            // Windows NTFS 对已存在目标目录执行 MoveFileExW(flags=0) 时可能返回 ERROR_ACCESS_DENIED (5)，
            // 仅在原子调用失败后核验目标已存在时归类为 AlreadyExists，绝不弱化原子性
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                && std::fs::symlink_metadata(to).is_ok()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "目标路径 '{}' 已存在，原子无覆盖目录交付被拒绝",
                        to.display()
                    ),
                ));
            }
            Err(err)
        }
    }

    /// 只读探测指定已存在目录所在 Windows 卷/目录是否区分大小写（默认不区分大小写，支持每目录大小写敏感属性）
    pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
        probe_dir_case_sensitivity_readonly(dir, false)
    }
}

#[cfg(target_os = "windows")]
pub use os_adapter::CurrentOsAdapter as WindowsOsAdapter;

#[cfg(target_os = "macos")]
pub mod os_adapter {
    use super::env::{parse_macos_procargs2_env_stripped, parse_macos_procargs2_has_tree_tokens};
    use super::process_io::run_command_output_bounded;
    #[cfg(not(platform_branch_harness))]
    use super::process_io::{read_tokio_stream_into, read_tokio_stream_with_consumer};
    use super::process_probe::{compute_posix_descendants, is_unix_mode_world_writable};
    use super::process_termination::{
        finalize_termination_with_pipes, PosixPipeConfirmationTracker,
    };
    use super::process_tree_identity::{
        can_admit_macos_sip_stripped_candidate, classify_process_identity_state,
        decide_tracked_target_action, evaluate_root_pgid_exit_state, parse_ps_tree_output,
        resolve_effective_reap_wall_bound, should_signal_root_pgid,
        verify_candidate_descendant_identity, CandidateIdentityCheck, ProcessStartTime,
        RootPgidExitCheck, TrackedTargetDecision,
    };
    use super::text_path::probe_dir_case_sensitivity_readonly;
    use super::{
        apply_posix_os_policy, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

    const SIGTERM: std::ffi::c_int = 15;
    const SIGKILL: std::ffi::c_int = 9;
    const X_OK: std::ffi::c_int = 1;
    const ESRCH: i32 = 3;
    const EPERM: i32 = 1;
    const ENOMEM: i32 = 12;
    const CTL_KERN: std::ffi::c_int = 1;
    const KERN_PROCARGS2: std::ffi::c_int = 49;
    const PROC_PIDTBSDINFO: std::ffi::c_int = 3;
    const RENAME_EXCL: std::ffi::c_uint = 0x0000_0004;
    const PC_CASE_SENSITIVE: std::ffi::c_int = 11;
    const O_NONBLOCK_DARWIN: std::ffi::c_int = 0x0004;
    const O_NOFOLLOW_DARWIN: std::ffi::c_int = 0x0100;
    const O_DIRECTORY_DARWIN: std::ffi::c_int = 0x0010_0000;
    const O_CLOEXEC_DARWIN: std::ffi::c_int = 0x0100_0000;
    const F_GETFL_DARWIN: std::ffi::c_int = 3;
    const F_SETFL_DARWIN: std::ffi::c_int = 4;
    const AT_FDCWD_DARWIN: std::ffi::c_int = -2;
    const AT_REMOVEDIR_DARWIN: std::ffi::c_int = 0x0080;
    const RENAME_SWAP_DARWIN: std::ffi::c_uint = 0x0000_0002;
    const O_RDWR_DARWIN: std::ffi::c_int = 0x0002;
    const O_CREAT_DARWIN: std::ffi::c_int = 0x0200;
    const O_EXCL_DARWIN: std::ffi::c_int = 0x0800;
    const ENOENT_DARWIN: i32 = 2;
    const EINTR_DARWIN: i32 = 4;
    const EEXIST_DARWIN: i32 = 17;
    const EXDEV_DARWIN: i32 = 18;
    const ENOTDIR_DARWIN: i32 = 20;
    const EISDIR_DARWIN: i32 = 21;
    const EINVAL_DARWIN: i32 = 22;
    const ENOTSUP_DARWIN: i32 = 45;
    const ELOOP_DARWIN: i32 = 62;
    const ESTALE_DARWIN: i32 = 70;

    /// macOS `<sys/proc_info.h>` 中 `struct proc_bsdinfo` 的精确 ABI 布局（固定 136 字节，aarch64/x86_64 零偏差）
    #[repr(C)]
    #[allow(dead_code)]
    struct ProcBsdInfo {
        pbi_flags: u32,
        pbi_status: u32,
        pbi_xstatus: u32,
        pbi_pid: u32,
        pbi_ppid: u32,
        pbi_uid: u32,
        pbi_gid: u32,
        pbi_ruid: u32,
        pbi_rgid: u32,
        pbi_svuid: u32,
        pbi_svgid: u32,
        rfu_1: u32,
        pbi_comm: [u8; 16],
        pbi_name: [u8; 32],
        pbi_nfiles: u32,
        pbi_pgid: u32,
        pbi_pjobc: u32,
        e_tdev: u32,
        e_tpgid: u32,
        pbi_nice: i32,
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }

    const _: () = {
        assert!(std::mem::size_of::<ProcBsdInfo>() == 136);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_pid) == 12);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_comm) == 48);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_name) == 64);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_nfiles) == 96);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_nice) == 116);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvsec) == 120);
        assert!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvusec) == 128);
    };

    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
        fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
        fn geteuid() -> u32;
        fn sysctl(
            name: *mut std::ffi::c_int,
            namelen: u32,
            oldp: *mut std::ffi::c_void,
            oldlenp: *mut usize,
            newp: *const std::ffi::c_void,
            newlen: usize,
        ) -> std::ffi::c_int;
        fn proc_pidinfo(
            pid: std::ffi::c_int,
            flavor: std::ffi::c_int,
            arg: u64,
            buffer: *mut std::ffi::c_void,
            buffersize: std::ffi::c_int,
        ) -> std::ffi::c_int;
        fn renamex_np(
            from: *const std::ffi::c_char,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
        fn renameatx_np(
            fromfd: std::ffi::c_int,
            from: *const std::ffi::c_char,
            tofd: std::ffi::c_int,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
        fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
        fn pathconf(path: *const std::ffi::c_char, name: std::ffi::c_int) -> std::ffi::c_long;
        fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn openat(
            dirfd: std::ffi::c_int,
            path: *const std::ffi::c_char,
            oflag: std::ffi::c_int,
            ...
        ) -> std::ffi::c_int;
        fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
        fn readlinkat(
            dirfd: std::ffi::c_int,
            path: *const std::ffi::c_char,
            buf: *mut std::ffi::c_char,
            bufsize: usize,
        ) -> isize;
        fn mkfifo(path: *const std::ffi::c_char, mode: u16) -> std::ffi::c_int;
        fn unlinkat(
            dirfd: std::ffi::c_int,
            path: *const std::ffi::c_char,
            flag: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }

    /// 清除已确认常规文件描述符上的 `O_NONBLOCK` 标志，确保后续常规读写语义正常
    fn clear_fd_nonblock_darwin(fd: std::ffi::c_int) -> std::io::Result<()> {
        // SAFETY: fd 为有效已打开文件描述符，F_GETFL / F_SETFL 符合 Darwin ABI
        let flags = unsafe { fcntl(fd, F_GETFL_DARWIN) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (flags & O_NONBLOCK_DARWIN) != 0 {
            let cleared = flags & !O_NONBLOCK_DARWIN;
            if unsafe { fcntl(fd, F_SETFL_DARWIN, cleared) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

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

    fn read_process_start_time(pid: u32) -> Option<ProcessStartTime> {
        let info = read_proc_bsd_info(pid)?;
        Some(ProcessStartTime::MacOs {
            sec: info.pbi_start_tvsec,
            usec: info.pbi_start_tvusec,
        })
    }

    fn current_wall_start_time() -> Option<ProcessStartTime> {
        let dur = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(ProcessStartTime::MacOs {
            sec: dur.as_secs(),
            usec: u64::from(dur.subsec_micros()),
        })
    }

    pub(super) fn sample_reap_bound() -> Option<ProcessStartTime> {
        current_wall_start_time()
    }

    fn current_pgrp() -> Option<u32> {
        let pg = unsafe { getpgrp() };
        (pg > 0).then_some(pg as u32)
    }

    fn getpgid_checked(pid: u32) -> Option<u32> {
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
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let rc = unsafe { kill(target, sig) };
        if rc == 0 {
            return Ok(super::ProcessSignalOutcome::Signaled);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ESRCH) => Ok(super::ProcessSignalOutcome::AlreadyExited),
            Some(EPERM) => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("kill({target}, {sig}) permission denied: {err}"),
            )),
            _ => Err(err),
        }
    }

    fn send_signal_pgid(
        pgid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to signal PGID <= 1",
            ));
        }
        send_signal_raw(-raw, sig)
    }

    fn send_signal_pid(
        pid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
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

    fn probe_pgid_alive(pgid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(-raw)
    }

    fn probe_pid_alive(pid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(raw)
    }

    fn query_process_identity_state(
        pid: u32,
        recorded_start: Option<ProcessStartTime>,
    ) -> super::ProcessIdentityState {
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

    fn macos_pid_has_tree_tokens(pid: u32, token: &super::ProcessTreeToken) -> bool {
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
    ) -> std::io::Result<Vec<super::PsTreeRow>> {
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

    fn snapshot_descendants_with_identity(
        root_pid: u32,
        root_identity: super::ProcessIdentityState,
        root_start_bound: Option<ProcessStartTime>,
        root_exact_start: Option<ProcessStartTime>,
        root_reap_wall_bound: Option<ProcessStartTime>,
        token: &super::ProcessTreeToken,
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
                && root_identity == super::ProcessIdentityState::DefinitelyExited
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

            if (token_matched || sip_matched)
                && read_process_start_time(row.pid) == Some(cand_start)
            {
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
    fn record_reap_bound_once(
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

    #[allow(dead_code)]
    pub(crate) struct OsSupervisedStdChild {
        child: std::process::Child,
        stdout: Option<std::fs::File>,
        stderr: Option<std::fs::File>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
    }

    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_std(
        mut cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        state.attach_pid(child.id());
        let reap_bound = state.reap_bound_handle();
        let stdout = child
            .stdout
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        let stderr = child
            .stderr
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        Ok((
            OsSupervisedStdChild {
                child,
                stdout,
                stderr,
                reap_bound,
            },
            state,
        ))
    }

    #[allow(dead_code)]
    impl OsSupervisedStdChild {
        pub(crate) fn id(&self) -> u32 {
            self.child.id()
        }

        pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
            self.stdout.take()
        }

        pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
            self.stderr.take()
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            // 先于内核 waitpid 采样回收上界，确保记录时刻严格 <= 实际内核回收时刻
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn kill(&mut self) -> std::io::Result<()> {
            self.child.kill()
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) struct OsSupervisedAsyncChild {
        child: tokio::process::Child,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_async(
        cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
        let mut tokio_cmd = tokio::process::Command::from(cmd);
        tokio_cmd
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = tokio_cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        if let Some(pid) = child.id() {
            state.attach_pid(pid);
        }
        let reap_bound = state.reap_bound_handle();
        Ok((OsSupervisedAsyncChild { child, reap_bound }, state))
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    impl OsSupervisedAsyncChild {
        pub(crate) fn id(&self) -> Option<u32> {
            self.child.id()
        }

        pub(crate) fn spawn_stdout_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(read_tokio_stream_into(
                stream,
                sink,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(read_tokio_stream_into(
                stream,
                sink,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stdout_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            // 每次 poll 实际调用 waitpid(WNOHANG) 前采样上界：Pending 时丢弃（不锁死早退时间戳），
            // 仅在真正回收子进程的同一次 poll 中写入，保证严格 <= 内核回收时刻且覆盖等待期间派生的合法孤儿
            let reap_bound = &self.reap_bound;
            let mut wait_fut = std::pin::pin!(self.child.wait());
            std::future::poll_fn(|cx| {
                let pre_reap_bound = current_wall_start_time();
                match std::future::Future::poll(wait_fut.as_mut(), cx) {
                    std::task::Poll::Ready(Ok(status)) => {
                        record_reap_bound_once(reap_bound, pre_reap_bound);
                        std::task::Poll::Ready(Ok(status))
                    }
                    other => other,
                }
            })
            .await
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
            self.child.start_kill()
        }
    }

    pub(crate) struct OsProcessTreeState {
        root_pid: Option<u32>,
        root_start_time: Option<ProcessStartTime>,
        fallback_root_start_time: Option<ProcessStartTime>,
        last_matched_wall: Option<ProcessStartTime>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
        token: super::ProcessTreeToken,
        tracked_pids: std::collections::BTreeMap<u32, ProcessStartTime>,
    }

    impl OsProcessTreeState {
        pub(crate) fn new(token: super::ProcessTreeToken) -> Self {
            Self {
                root_pid: None,
                root_start_time: None,
                fallback_root_start_time: current_wall_start_time(),
                last_matched_wall: None,
                reap_bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
                token,
                tracked_pids: std::collections::BTreeMap::new(),
            }
        }

        #[allow(dead_code)]
        fn reap_bound_handle(&self) -> std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>> {
            std::sync::Arc::clone(&self.reap_bound)
        }

        fn current_reap_bound(&self) -> Option<ProcessStartTime> {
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
        pub(super) fn record_root_exited_early_with_bound(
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
        pub(super) fn recorded_reap_bound(&self) -> Option<ProcessStartTime> {
            self.current_reap_bound()
        }

        #[allow(dead_code)]
        pub(crate) fn has_root_start_time(&self) -> bool {
            self.root_start_time.is_some()
        }

        fn effective_root_start_bound(&self) -> Option<ProcessStartTime> {
            self.root_start_time.or(self.fallback_root_start_time)
        }

        /// 查询根进程四态身份并在严格受控条件下单调锁定回收时刻上界：
        /// - 一旦 `root_exited_early == true` 或已有更早回收上界，绝不以当前墙钟放宽上界；
        /// - 严禁在观测到 `DefinitelyExited | Changed` 后再采样当前墙钟，仅使用回收前已实证 `Matched` 时的采样上界。
        fn query_root_identity_and_maybe_record_reap_bound(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            pre_reap_wall_candidate: Option<ProcessStartTime>,
        ) -> super::ProcessIdentityState {
            let before_probe_wall = if !root_exited_early {
                current_wall_start_time()
            } else {
                None
            };
            let state = query_process_identity_state(root_pid, self.root_start_time);
            if !root_exited_early && state == super::ProcessIdentityState::Matched {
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
                    super::ProcessIdentityState::DefinitelyExited
                        | super::ProcessIdentityState::Changed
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
        fn reap_and_query_root_identity<F: FnMut()>(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            try_reap: &mut F,
        ) -> super::ProcessIdentityState {
            let mut pre_reap_wall = None;
            if !root_exited_early {
                let before_probe_wall = current_wall_start_time();
                if query_process_identity_state(root_pid, self.root_start_time)
                    == super::ProcessIdentityState::Matched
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

        fn signal_tree(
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
                        let recheck_identity =
                            query_process_identity_state(desc, Some(recorded_start));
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

        fn check_all_targets_exited(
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
            let pgid_alive = match evaluate_root_pgid_exit_state(
                root_pid,
                self_pid,
                own_pgid,
                root_identity,
                || probe_pgid_alive(root_pid).map_err(|err| err.to_string()),
            ) {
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

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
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
                if let Some(outcome) =
                    pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                {
                    try_reap();
                    return outcome;
                }
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let pipe_start = std::time::Instant::now();
                loop {
                    let root_identity = self.reap_and_query_root_identity(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut try_reap,
                    );
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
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
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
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
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    std::thread::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)));
                }
            }

            let term_err = self
                .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
                .err();

            let grace_start = std::time::Instant::now();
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
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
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
                std::thread::sleep(poll_interval.min(grace.saturating_sub(elapsed)));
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

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
                ));
            }

            let confirm_start = std::time::Instant::now();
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
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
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
                                return super::TerminationOutcome::TerminationFailed(format!(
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
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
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
                std::thread::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)));
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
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
                        return super::TerminationOutcome::ExitUnconfirmed(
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
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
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
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    tokio::time::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)))
                        .await;
                }
            }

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

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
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
                                return super::TerminationOutcome::TerminationFailed(format!(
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
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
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
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
        }

        pub(crate) fn drop_kill_sync(&mut self) {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return;
            };
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            // Drop 阶段严禁以当前墙钟补写或放宽回收上界，仅沿用已锁定的 reap_bound
            let mut allow_capture = false;
            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                true,
                &mut allow_capture,
                None,
            );
            if should_signal_root_pgid(pid, pid, self_pid, own_pgid, root_identity) {
                let _ = send_signal_pgid(pid, SIGKILL);
            }
            let scan_timeout = std::time::Duration::from_millis(120);
            if let Ok(more) = snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                self.root_start_time,
                self.current_reap_bound(),
                &self.token,
                scan_timeout,
            ) {
                for (d, ts) in more {
                    self.tracked_pids.entry(d).or_insert(ts);
                }
            }
            let _ = self.signal_tree(pid, SIGKILL, true, &mut allow_capture);
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn confirm_tree_exited_async(
            &mut self,
            root_exited_early: bool,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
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
                    return super::TerminationOutcome::ExitUnconfirmed(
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
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None if !pipe_monitor.all_pipes_eof() => pipe_monitor
                            .eof_timeout_diagnostic("POSIX", pid, confirm_timeout.as_millis()),
                        None if pipe_tracker.unknown_holder_observed() => {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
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
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
        }
    }

    /// macOS 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::MacOs
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }
    }

    pub(crate) fn set_std_creation_flags(_cmd: &mut std::process::Command, _flags: u32) {}

    pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig).map(|_| ())
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn terminate_process_tree_step_async(
        pid: u32,
        force_kill: bool,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig)
    }

    pub(crate) fn is_process_alive(pid: u32) -> bool {
        probe_pid_alive(pid).unwrap_or(false)
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
        probe_pgid_alive(pid)
    }

    pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)
    }

    #[allow(dead_code)]
    pub(crate) fn is_non_root_user() -> bool {
        unsafe { geteuid() != 0 }
    }

    pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
        set_file_mode(path, 0o755)
    }

    pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { access(c_path.as_ptr(), X_OK) == 0 }
    }

    pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        bytes
            .split(|&b| b == b':')
            .filter(|part| !part.is_empty())
            .map(|part| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(part)))
            .collect()
    }

    pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        use std::os::unix::ffi::OsStrExt;
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }

    /// 通过 POSIX `rename(2)` 原地原子替换文件（绝不先删除旧目标文件），并尽力同步父目录元数据
    pub(crate) fn atomic_replace_file(
        src: &std::path::Path,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子替换的源路径与目标路径不能为空",
            ));
        }
        std::fs::rename(src, dst)?;
        if let Some(parent) = dst.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    const MACOS_TRUSTED_CURL_CANDIDATES: &[&str] = &[
        "/usr/bin/curl",
        "/opt/homebrew/bin/curl",
        "/usr/local/bin/curl",
    ];
    const MACOS_TRUSTED_CURL_DIRS: &[&str] = &["/usr/bin", "/bin", "/opt/homebrew", "/usr/local"];

    /// 校验单个 macOS 候选 `curl` 路径：
    /// 必须存在、父目录非 world-writable、规范路径仍位于受信任系统目录、为常规文件、具真实可执行权限且自身与所在目录均非 world-writable。
    #[allow(dead_code)]
    pub(crate) fn validate_trusted_curl_candidate(
        candidate: &std::path::Path,
        trusted_dirs: &[&std::path::Path],
    ) -> Result<std::path::PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;

        if !candidate.is_absolute() {
            return Err(format!(
                "拒绝非绝对路径 curl 候选: '{}'",
                candidate.display()
            ));
        }
        let _symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
            format!(
                "候选 curl 路径 '{}' 不存在或不可访问: {err}",
                candidate.display()
            )
        })?;
        let candidate_parent = candidate
            .parent()
            .ok_or_else(|| format!("候选 curl 路径 '{}' 缺少父目录", candidate.display()))?;
        let candidate_parent_meta = std::fs::metadata(candidate_parent).map_err(|err| {
            format!(
                "无法读取候选 curl 父目录 '{}' 元数据: {err}",
                candidate_parent.display()
            )
        })?;
        if !candidate_parent_meta.is_dir() {
            return Err(format!(
                "候选 curl 父路径 '{}' 不是目录",
                candidate_parent.display()
            ));
        }
        if is_unix_mode_world_writable(candidate_parent_meta.permissions().mode()) {
            return Err(format!(
                "拒绝位于 world-writable 目录 '{}' 下的 curl 候选 '{}'",
                candidate_parent.display(),
                candidate.display()
            ));
        }

        let canonical = std::fs::canonicalize(candidate)
            .map_err(|err| format!("规范化候选 curl 路径 '{}' 失败: {err}", candidate.display()))?;

        let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
        for &dir in trusted_dirs {
            if let Ok(canon_dir) = std::fs::canonicalize(dir) {
                canonical_trusted_dirs.push(canon_dir);
            } else if dir.is_absolute() {
                canonical_trusted_dirs.push(dir.to_path_buf());
            }
        }

        let matched_trusted_root = canonical_trusted_dirs
            .iter()
            .filter(|dir| canonical.starts_with(dir))
            .max_by_key(|dir| dir.components().count())
            .cloned()
            .ok_or_else(|| {
                format!(
                    "拒绝指向受信任系统目录之外的 curl 规范路径: '{}' (来源 '{}')",
                    canonical.display(),
                    candidate.display()
                )
            })?;

        let target_meta = std::fs::metadata(&canonical).map_err(|err| {
            format!(
                "无法读取规范 curl 路径 '{}' 元数据: {err}",
                canonical.display()
            )
        })?;
        if !target_meta.is_file() {
            return Err(format!(
                "拒绝非常规文件 curl 路径: '{}'",
                canonical.display()
            ));
        }
        if is_unix_mode_world_writable(target_meta.permissions().mode()) {
            return Err(format!(
                "拒绝 world-writable 的 curl 可执行文件: '{}'",
                canonical.display()
            ));
        }
        if !is_executable_file(&canonical) {
            return Err(format!(
                "候选 curl 文件 '{}' 不具备可执行权限",
                canonical.display()
            ));
        }

        let mut cursor = canonical.parent();
        while let Some(dir) = cursor {
            let dir_meta = std::fs::metadata(dir).map_err(|err| {
                format!(
                    "无法读取规范 curl 祖先目录 '{}' 元数据: {err}",
                    dir.display()
                )
            })?;
            if !dir_meta.is_dir() {
                return Err(format!("规范 curl 祖先路径 '{}' 不是目录", dir.display()));
            }
            if is_unix_mode_world_writable(dir_meta.permissions().mode()) {
                return Err(format!(
                    "拒绝位于 world-writable 规范目录 '{}' 内的 curl: '{}'",
                    dir.display(),
                    canonical.display()
                ));
            }
            if dir == matched_trusted_root.as_path() {
                break;
            }
            cursor = dir.parent();
        }

        Ok(canonical)
    }

    /// 仅从 macOS 受信任系统绝对路径列表解析并校验 `curl` 可执行文件
    pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
        let trusted_dirs: Vec<&std::path::Path> = MACOS_TRUSTED_CURL_DIRS
            .iter()
            .map(std::path::Path::new)
            .collect();
        let mut errors = Vec::new();
        for &candidate in MACOS_TRUSTED_CURL_CANDIDATES {
            match validate_trusted_curl_candidate(std::path::Path::new(candidate), &trusted_dirs) {
                Ok(path) => return Ok(path),
                Err(err) => errors.push(err),
            }
        }
        Err(format!(
            "未在 macOS 受信任系统路径中找到可用的 curl 可执行文件: {}",
            errors.join("; ")
        ))
    }

    /// 返回 macOS 最小受信任固定系统 PATH（不包含任意宿主可写目录）
    pub(crate) fn trusted_curl_path_env() -> String {
        "/usr/bin:/bin".to_string()
    }

    /// 非阻塞读取常规文件内容（允许跟随指向普通文件的符号链接，但以 `O_NONBLOCK` 打开并经 `fstat` 拒绝 FIFO/socket/设备与目录，RES-R1-P1-11）
    pub(crate) fn read_regular_file_nonblocking(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a regular file",
            ));
        }
        clear_fd_nonblock_darwin(file.as_raw_fd())?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    #[allow(dead_code)]
    pub(crate) fn create_special_nonregular_entry_for_test(
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "FIFO path contains NUL byte",
            )
        })?;
        // SAFETY: c_path 为有效 NUL 结尾路径，0o600 为合法 Darwin mode_t (u16)
        if unsafe { mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn remove_special_nonregular_entry_for_test(
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }

    #[allow(dead_code)]
    pub(crate) fn verify_nonblocking_special_device_rejection_for_test(
        temp_dir: &std::path::Path,
    ) -> Result<(), String> {
        let fifo_path = temp_dir.join(format!("turret-special-fifo-{}", std::process::id()));
        let _ = std::fs::remove_file(&fifo_path);
        create_special_nonregular_entry_for_test(&fifo_path).map_err(|err| {
            format!(
                "Failed creating macOS test FIFO '{}': {err}",
                fifo_path.display()
            )
        })?;
        let read_res = read_regular_file_nonblocking(&fifo_path);
        let inspect_res = inspect_regular_file_nofollow(&fifo_path);
        let reject_res = super::reject_special_non_regular_entry(&fifo_path);
        let _ = std::fs::remove_file(&fifo_path);
        if read_res.is_ok() {
            return Err("read_regular_file_nonblocking unexpectedly accepted FIFO".to_string());
        }
        if inspect_res.is_ok() {
            return Err("inspect_regular_file_nofollow unexpectedly accepted FIFO".to_string());
        }
        if reject_res.is_ok() {
            return Err("reject_special_non_regular_entry unexpectedly accepted FIFO".to_string());
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn create_file_symlink_for_test(
        target: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[allow(dead_code)]
    pub(crate) fn create_dir_reparse_or_symlink_for_test(
        target_dir: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target_dir, link)
    }

    #[allow(dead_code)]
    const ERR_SEC_SUCCESS: i32 = 0;
    #[allow(dead_code)]
    const ERR_SEC_UNIMPLEMENTED: i32 = -4;
    #[allow(dead_code)]
    const ERR_SEC_PARAM: i32 = -50;
    #[allow(dead_code)]
    const ERR_SEC_WR_PERM: i32 = -61;
    #[allow(dead_code)]
    const ERR_SEC_USER_CANCELED: i32 = -128;
    #[allow(dead_code)]
    const ERR_SEC_NOT_AVAILABLE: i32 = -25291;
    #[allow(dead_code)]
    const ERR_SEC_READ_ONLY: i32 = -25292;
    #[allow(dead_code)]
    const ERR_SEC_AUTH_FAILED: i32 = -25293;
    #[allow(dead_code)]
    const ERR_SEC_NO_SUCH_KEYCHAIN: i32 = -25294;
    #[allow(dead_code)]
    const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
    #[allow(dead_code)]
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    #[allow(dead_code)]
    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
    #[allow(dead_code)]
    const ERR_SEC_MISSING_ENTITLEMENT: i32 = -34018;

    #[allow(dead_code)]
    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain_or_array: *const std::ffi::c_void,
            service_name_length: u32,
            service_name: *const std::ffi::c_char,
            account_name_length: u32,
            account_name: *const std::ffi::c_char,
            password_length: *mut u32,
            password_data: *mut *mut std::ffi::c_void,
            item_ref: *mut *mut std::ffi::c_void,
        ) -> i32;

        fn SecKeychainAddGenericPassword(
            keychain: *mut std::ffi::c_void,
            service_name_length: u32,
            service_name: *const std::ffi::c_char,
            account_name_length: u32,
            account_name: *const std::ffi::c_char,
            password_length: u32,
            password_data: *const std::ffi::c_void,
            item_ref: *mut *mut std::ffi::c_void,
        ) -> i32;

        fn SecKeychainItemModifyAttributesAndData(
            item_ref: *mut std::ffi::c_void,
            attr_list: *const std::ffi::c_void,
            length: u32,
            data: *const std::ffi::c_void,
        ) -> i32;

        fn SecKeychainItemDelete(item_ref: *mut std::ffi::c_void) -> i32;

        fn SecKeychainItemFreeContent(
            attr_list: *mut std::ffi::c_void,
            data: *mut std::ffi::c_void,
        ) -> i32;
    }

    #[allow(dead_code)]
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const std::ffi::c_void);
    }

    #[allow(dead_code)]
    struct SecItemRefGuard(*mut std::ffi::c_void);

    impl Drop for SecItemRefGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: item_ref 由 Security.framework 持有引用返回且仅在此释放一次
                unsafe {
                    CFRelease(self.0.cast_const());
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[allow(dead_code)]
    struct SecContentGuard(*mut std::ffi::c_void);

    impl Drop for SecContentGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: data 指针由 SecKeychainFindGenericPassword 分配且仅在此释放一次
                unsafe {
                    let _ = SecKeychainItemFreeContent(std::ptr::null_mut(), self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[allow(dead_code)]
    fn map_macos_sec_status(status: i32) -> super::NativeKeychainError {
        match status {
            ERR_SEC_ITEM_NOT_FOUND => super::NativeKeychainError::NotFound,
            ERR_SEC_USER_CANCELED
            | ERR_SEC_AUTH_FAILED
            | ERR_SEC_INTERACTION_NOT_ALLOWED
            | ERR_SEC_READ_ONLY
            | ERR_SEC_WR_PERM
            | ERR_SEC_MISSING_ENTITLEMENT => super::NativeKeychainError::AccessDenied(status),
            ERR_SEC_NOT_AVAILABLE | ERR_SEC_NO_SUCH_KEYCHAIN | ERR_SEC_UNIMPLEMENTED => {
                super::NativeKeychainError::Unavailable(status)
            }
            other => super::NativeKeychainError::Io(other),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_set_secret(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), super::NativeKeychainError> {
        let service_len = u32::try_from(service.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let account_len = u32::try_from(account.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let secret_len = u32::try_from(secret.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let secret_ptr = if secret.is_empty() {
            std::ptr::null()
        } else {
            secret.as_ptr().cast::<std::ffi::c_void>()
        };

        // SAFETY: 传入长度与有效切片指针精确匹配，Security.framework 仅同步只读访问输入缓冲
        let add_status = unsafe {
            SecKeychainAddGenericPassword(
                std::ptr::null_mut(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                secret_len,
                secret_ptr,
                std::ptr::null_mut(),
            )
        };
        if add_status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        if add_status != ERR_SEC_DUPLICATE_ITEM {
            return Err(map_macos_sec_status(add_status));
        }

        let mut raw_item: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: 仅请求 item_ref 以执行原地更新，password_length 与 password_data 传空指针
        let find_status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut raw_item,
            )
        };
        let item_guard = SecItemRefGuard(raw_item);
        if find_status != ERR_SEC_SUCCESS {
            return Err(map_macos_sec_status(find_status));
        }
        if item_guard.0.is_null() {
            return Err(super::NativeKeychainError::Io(ERR_SEC_ITEM_NOT_FOUND));
        }
        // SAFETY: item_guard.0 非空有效，secret_ptr 与 secret_len 对应调用期间有效只读切片
        let modify_status = unsafe {
            SecKeychainItemModifyAttributesAndData(
                item_guard.0,
                std::ptr::null(),
                secret_len,
                secret_ptr,
            )
        };
        if modify_status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(map_macos_sec_status(modify_status))
        }
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_get_secret(
        service: &str,
        account: &str,
    ) -> Result<Vec<u8>, super::NativeKeychainError> {
        let service_len = u32::try_from(service.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let account_len = u32::try_from(account.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let mut password_len: u32 = 0;
        let mut password_data: *mut std::ffi::c_void = std::ptr::null_mut();

        // SAFETY: 传入有效长度与输出指针，password_data 由 SecContentGuard 确保释放
        let status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                &mut password_len,
                &mut password_data,
                std::ptr::null_mut(),
            )
        };
        let content_guard = SecContentGuard(password_data);
        if status != ERR_SEC_SUCCESS {
            return Err(map_macos_sec_status(status));
        }
        let len = usize::try_from(password_len)
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if content_guard.0.is_null() {
            return Err(super::NativeKeychainError::Io(ERR_SEC_PARAM));
        }
        // SAFETY: status == ERR_SEC_SUCCESS 且 len > 0、指针非空，受 content_guard 生命周期保护
        let bytes =
            unsafe { std::slice::from_raw_parts(content_guard.0.cast::<u8>(), len).to_vec() };
        Ok(bytes)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_delete_secret(
        service: &str,
        account: &str,
    ) -> Result<(), super::NativeKeychainError> {
        let service_len = u32::try_from(service.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let account_len = u32::try_from(account.len())
            .map_err(|_| super::NativeKeychainError::Io(ERR_SEC_PARAM))?;
        let mut raw_item: *mut std::ffi::c_void = std::ptr::null_mut();

        // SAFETY: 仅获取 item_ref 用于删除，返回后由 SecItemRefGuard 调用 CFRelease 释放
        let find_status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service_len,
                service.as_ptr().cast::<std::ffi::c_char>(),
                account_len,
                account.as_ptr().cast::<std::ffi::c_char>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut raw_item,
            )
        };
        let item_guard = SecItemRefGuard(raw_item);
        if find_status != ERR_SEC_SUCCESS {
            return Err(map_macos_sec_status(find_status));
        }
        if item_guard.0.is_null() {
            return Err(super::NativeKeychainError::NotFound);
        }
        // SAFETY: item_guard.0 非空有效，删除后仍由 SecItemRefGuard 执行 CFRelease
        let del_status = unsafe { SecKeychainItemDelete(item_guard.0) };
        if del_status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(map_macos_sec_status(del_status))
        }
    }

    /// 读取路径自身底层 `(dev, ino)` 文件系统节点身份（使用 `symlink_metadata`，绝不跟随符号链接）
    pub(crate) fn symlink_file_identity(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(super::FileIdentity {
            volume_id: meta.dev(),
            file_id_high: 0,
            file_id_low: meta.ino(),
        })
    }

    /// 检测路径自身是否为符号链接（绝不跟随链接目标）
    pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(meta.file_type().is_symlink())
    }

    /// 以 macOS 内核 `O_NOFOLLOW` 标志打开常规文件并核对文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
    pub(crate) fn inspect_regular_file_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::RegularFileNoFollowInfo> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let meta_before = std::fs::symlink_metadata(path)?;
        if meta_before.file_type().is_symlink() || !meta_before.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink file",
            ));
        }
        let id_before = super::FileIdentity {
            volume_id: meta_before.dev(),
            file_id_high: 0,
            file_id_low: meta_before.ino(),
        };
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_DARWIN | O_NONBLOCK_DARWIN)
            .open(path)
        {
            Ok(file) => {
                let fd_meta = file.metadata()?;
                if !fd_meta.file_type().is_file() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Opened descriptor is not a regular file",
                    ));
                }
                let fd_id = super::FileIdentity {
                    volume_id: fd_meta.dev(),
                    file_id_high: 0,
                    file_id_low: fd_meta.ino(),
                };
                if fd_id != id_before {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "File identity changed between lstat and open(O_NOFOLLOW)",
                    ));
                }
                let meta_after = std::fs::symlink_metadata(path)?;
                if meta_after.file_type().is_symlink()
                    || !meta_after.file_type().is_file()
                    || meta_after.dev() != id_before.volume_id
                    || meta_after.ino() != id_before.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Path replaced or became symlink during identity verification",
                    ));
                }
                Ok(super::RegularFileNoFollowInfo {
                    identity: fd_id,
                    nlink: fd_meta.nlink(),
                    readonly: fd_meta.permissions().readonly(),
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                // 只读或无读权限文件允许在二次 lstat 严格一致且仍为非链接普通文件时返回身份，交由上层只读校验分类
                let meta_after = std::fs::symlink_metadata(path)?;
                if meta_after.file_type().is_symlink()
                    || !meta_after.file_type().is_file()
                    || meta_after.dev() != id_before.volume_id
                    || meta_after.ino() != id_before.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Unreadable path changed or became symlink during verification",
                    ));
                }
                Ok(super::RegularFileNoFollowInfo {
                    identity: id_before,
                    nlink: meta_after.nlink(),
                    readonly: meta_after.permissions().readonly(),
                })
            }
            Err(err) => Err(err),
        }
    }

    /// 非跟随校验常规文件并核对已打开文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
    pub(crate) fn open_regular_file_identity_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        inspect_regular_file_nofollow(path).map(|info| info.identity)
    }

    /// macOS 钉住目录句柄：持有经 `O_NOFOLLOW | O_DIRECTORY` 打开的目录 fd，支持 `openat` 非跟随子项校验与 `fchdir` 子进程绑定
    pub(crate) struct OsPinnedDirectory {
        dir_file: std::fs::File,
        path: std::path::PathBuf,
        identity: super::FileIdentity,
    }

    impl OsPinnedDirectory {
        pub(crate) fn identity(&self) -> super::FileIdentity {
            self.identity
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.path
        }

        pub(crate) fn inspect_child_entry_nofollow(
            &self,
            name: &str,
        ) -> std::io::Result<Option<super::PinnedChildEntryInfo>> {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验的目录描述符，c_name 为有效 NUL 结尾文件名，
            // 传入 O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK 原子拒绝符号链接且绝不阻塞于无写端 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                )
            };
            if fd >= 0 {
                // SAFETY: fd 为刚刚由 openat 成功返回的独占有效文件描述符
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata()?;
                if meta.file_type().is_file() {
                    return Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                        super::RegularFileNoFollowInfo {
                            identity: super::FileIdentity {
                                volume_id: meta.dev(),
                                file_id_high: 0,
                                file_id_low: meta.ino(),
                            },
                            nlink: meta.nlink(),
                            readonly: meta.permissions().readonly(),
                        },
                    )));
                }
                return Ok(Some(super::PinnedChildEntryInfo::OtherFileType));
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ENOENT_DARWIN) => Ok(None),
                Some(ELOOP_DARWIN) => Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)),
                Some(EISDIR_DARWIN) => Ok(Some(super::PinnedChildEntryInfo::OtherFileType)),
                _ if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    // 无读权限文件时复核目录路径未偏移，再执行 symlink_metadata 分类
                    let live_dir_id = symlink_file_identity(&self.path)?;
                    if live_dir_id != self.identity {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Pinned directory identity drifted on path during unreadable child check",
                        ));
                    }
                    let meta = std::fs::symlink_metadata(self.path.join(name))?;
                    if meta.file_type().is_symlink() {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse))
                    } else if meta.file_type().is_file() {
                        Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                            super::RegularFileNoFollowInfo {
                                identity: super::FileIdentity {
                                    volume_id: meta.dev(),
                                    file_id_high: 0,
                                    file_id_low: meta.ino(),
                                },
                                nlink: meta.nlink(),
                                readonly: meta.permissions().readonly(),
                            },
                        )))
                    } else {
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType))
                    }
                }
                _ => Err(err),
            }
        }

        pub(crate) fn open_child_regular_file_nofollow(
            &self,
            name: &str,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
        }

        pub(crate) fn open_child_regular_file_nofollow_os(
            &self,
            name: &std::ffi::OsStr,
            _allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验目录 fd，c_name 为 NUL 结尾文件名，
            // O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK 原子拒绝符号链接且绝不阻塞于无写端 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOENT_DARWIN) {
                    return Ok(None);
                }
                if matches!(err.raw_os_error(), Some(ELOOP_DARWIN) | Some(EISDIR_DARWIN)) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "Refusing non-regular or symlink child '{}': {err}",
                            name.to_string_lossy()
                        ),
                    ));
                }
                return Err(err);
            }
            // SAFETY: fd 为 openat 返回的独占有效描述符
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Child '{}' is not a regular file", name.to_string_lossy()),
                ));
            }
            clear_fd_nonblock_darwin(file.as_raw_fd())?;
            let info = super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: meta.dev(),
                    file_id_high: 0,
                    file_id_low: meta.ino(),
                },
                nlink: meta.nlink(),
                readonly: meta.permissions().readonly(),
            };
            Ok(Some((info, file)))
        }

        fn readlinkat_child_bytes(
            dir_fd: std::ffi::c_int,
            c_name: &std::ffi::CString,
        ) -> std::io::Result<Vec<u8>> {
            let mut cap = 256usize;
            loop {
                let mut buf = vec![0u8; cap];
                let n = unsafe {
                    readlinkat(
                        dir_fd,
                        c_name.as_ptr(),
                        buf.as_mut_ptr().cast::<std::ffi::c_char>(),
                        buf.len(),
                    )
                };
                if n < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let len = n as usize;
                if len < buf.len() {
                    buf.truncate(len);
                    return Ok(buf);
                }
                cap = cap.saturating_mul(2);
                if cap > 64 * 1024 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Symlink target length exceeded safety limit",
                    ));
                }
            }
        }

        /// 清理独占哨兵文件（仅当该目录项节点身份仍严格等于哨兵自身时才 `unlinkat`）
        fn cleanup_unlink_guard_file_darwin(
            dir_fd: std::ffi::c_int,
            c_guard: &std::ffi::CString,
            guard_dev: u64,
            guard_ino: u64,
        ) {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::FromRawFd;

            let fd = unsafe {
                openat(
                    dir_fd,
                    c_guard.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                )
            };
            if fd < 0 {
                return;
            }
            let guard_file = unsafe { std::fs::File::from_raw_fd(fd) };
            let matches_guard = guard_file.metadata().is_ok_and(|m| {
                m.file_type().is_file() && m.dev() == guard_dev && m.ino() == guard_ino
            });
            drop(guard_file);
            if matches_guard {
                let _ = unsafe { unlinkat(dir_fd, c_guard.as_ptr(), 0) };
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn unlink_verified_child_entry_nofollow_with_barrier<FFile, FLink, FCommit>(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
            expect_symlink: bool,
            expected_max_nlink: u64,
            expected_len: u64,
            verify_file_stream: FFile,
            verify_symlink_target: FLink,
            before_atomic_commit: FCommit,
        ) -> std::io::Result<()>
        where
            FFile: FnOnce(&mut std::fs::File) -> std::io::Result<bool>,
            FLink: FnOnce(&[u8]) -> bool,
            FCommit: FnOnce(),
        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();

            // 1. 删除前完成非跟随身份、类型、链接数、长度与完整内容校验
            let mut verified_regular_file: Option<std::fs::File> = None;
            if expect_symlink {
                let live_dir_id = symlink_file_identity(&self.path)?;
                if live_dir_id != self.identity {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Pinned directory drifted before symlink atomic swap delete",
                    ));
                }
                let child_path = self.path.join(name);
                let meta = std::fs::symlink_metadata(&child_path)?;
                if !meta.file_type().is_symlink()
                    || meta.nlink() != 1
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Symlink identity drifted before atomic swap delete",
                    ));
                }
                let target_bytes = Self::readlinkat_child_bytes(dir_fd, &c_name)?;
                if target_bytes.len() as u64 != expected_len
                    || !verify_symlink_target(&target_bytes)
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Symlink target bytes drifted before atomic swap delete",
                    ));
                }
            } else {
                let fd = unsafe {
                    openat(
                        dir_fd,
                        c_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    )
                };
                if fd < 0 {
                    let err = std::io::Error::last_os_error();
                    if matches!(err.raw_os_error(), Some(ELOOP_DARWIN) | Some(EISDIR_DARWIN)) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Refusing to unlink symlink or directory as regular file",
                        ));
                    }
                    return Err(err);
                }
                let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata()?;
                let prev_nlink = meta.nlink();
                if !meta.file_type().is_file()
                    || prev_nlink == 0
                    || prev_nlink > expected_max_nlink
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                    || meta.len() != expected_len
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child file identity, link count, or length drifted before atomic swap delete",
                    ));
                }
                clear_fd_nonblock_darwin(file.as_raw_fd())?;
                if !verify_file_stream(&mut file)? {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child file content digest drifted before atomic swap delete",
                    ));
                }
                verified_regular_file = Some(file);
            }

            // 2. 在同一已钉住父目录内独占创建 0 字节哨兵文件，作为非跟随原子交换隔离槽位（NARROW-P0-06）
            static UNLINK_GUARD_SEQ: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1);
            let guard_seq = UNLINK_GUARD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let guard_nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let guard_str = format!(
                ".turret-unlink-guard-{}-{}-{}",
                std::process::id(),
                guard_seq,
                guard_nanos
            );
            let c_guard = std::ffi::CString::new(guard_str.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Guard filename contains NUL byte",
                )
            })?;
            let guard_fd = unsafe {
                openat(
                    dir_fd,
                    c_guard.as_ptr(),
                    O_CREAT_DARWIN
                        | O_EXCL_DARWIN
                        | O_RDWR_DARWIN
                        | O_NOFOLLOW_DARWIN
                        | O_CLOEXEC_DARWIN,
                    0o600 as std::ffi::c_uint,
                )
            };
            if guard_fd < 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "Failed creating atomic unlink guard file: {}",
                        std::io::Error::last_os_error()
                    ),
                ));
            }
            let (guard_dev, guard_ino) = {
                let guard_file = unsafe { std::fs::File::from_raw_fd(guard_fd) };
                let gm = guard_file.metadata()?;
                (gm.dev(), gm.ino())
            };

            // 3. 触发平台层最终复核后、内核原子提交前的同步测试屏障（生产为空闭包）
            before_atomic_commit();

            // 4. 调用 macOS 原生 `renameatx_np(..., RENAME_SWAP)` 非跟随原子双向交换目标项与哨兵（零直接删名、零链接数损失）
            let swap_rc = unsafe {
                renameatx_np(
                    dir_fd,
                    c_name.as_ptr(),
                    dir_fd,
                    c_guard.as_ptr(),
                    RENAME_SWAP_DARWIN,
                )
            };
            if swap_rc != 0 {
                let err = std::io::Error::last_os_error();
                Self::cleanup_unlink_guard_file_darwin(dir_fd, &c_guard, guard_dev, guard_ino);
                if matches!(
                    err.raw_os_error(),
                    Some(ENOENT_DARWIN)
                        | Some(ENOTSUP_DARWIN)
                        | Some(EINVAL_DARWIN)
                        | Some(EXDEV_DARWIN)
                ) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "Atomic object-bound swap delete unavailable or entry vanished: {err}"
                        ),
                    ));
                }
                return Err(err);
            }

            // 5. 核验换入独占槽位 `c_guard` 的对象底层身份是否仍严格等于已验证目标；若在空窗被替换则原子无损换回原路径
            let swapped_matches_expected = if expect_symlink {
                let dir_ok = symlink_file_identity(&self.path).ok() == Some(self.identity);
                let guard_path = self.path.join(&guard_str);
                dir_ok
                    && std::fs::symlink_metadata(&guard_path).is_ok_and(|m| {
                        m.file_type().is_symlink()
                            && m.nlink() == 1
                            && m.dev() == expected_identity.volume_id
                            && m.ino() == expected_identity.file_id_low
                    })
                    && Self::readlinkat_child_bytes(dir_fd, &c_guard)
                        .is_ok_and(|tb| tb.len() as u64 == expected_len)
            } else {
                let swapped_fd = unsafe {
                    openat(
                        dir_fd,
                        c_guard.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    )
                };
                if swapped_fd < 0 {
                    false
                } else {
                    let swapped_file = unsafe { std::fs::File::from_raw_fd(swapped_fd) };
                    swapped_file.metadata().is_ok_and(|m| {
                        m.file_type().is_file()
                            && m.dev() == expected_identity.volume_id
                            && m.ino() == expected_identity.file_id_low
                            && m.len() == expected_len
                            && m.nlink() > 0
                            && m.nlink() <= expected_max_nlink
                    })
                }
            };

            if !swapped_matches_expected {
                // 捕获最后空窗替换攻击：原子反向换回外部文件至 `c_name`，绝不误删外来文件
                let revert_rc = unsafe {
                    renameatx_np(
                        dir_fd,
                        c_guard.as_ptr(),
                        dir_fd,
                        c_name.as_ptr(),
                        RENAME_SWAP_DARWIN,
                    )
                };
                if revert_rc == 0 {
                    Self::cleanup_unlink_guard_file_darwin(dir_fd, &c_guard, guard_dev, guard_ino);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child entry was swapped right before atomic delete; restored foreign entry intact",
                    ));
                }
                let revert_err = std::io::Error::last_os_error();
                return Err(std::io::Error::other(format!(
                    "Detected swapped child entry and failed restoring it from guard slot: {revert_err}"
                )));
            }

            // 6. 身份严格匹配：安全移除占位于 `c_name` 的 0 字节哨兵与位于 `c_guard` 的已验证目标对象
            Self::cleanup_unlink_guard_file_darwin(dir_fd, &c_name, guard_dev, guard_ino);
            if unsafe { unlinkat(dir_fd, c_guard.as_ptr(), 0) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            drop(verified_regular_file);
            Ok(())
        }

        pub(crate) fn rmdir_child_dir_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child directory name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();
            let fd = unsafe {
                openat(
                    dir_fd,
                    c_name.as_ptr(),
                    O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN | O_CLOEXEC_DARWIN,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(ELOOP_DARWIN) | Some(ENOTDIR_DARWIN)
                ) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Refusing to rmdir symlink or non-directory child",
                    ));
                }
                return Err(err);
            }
            {
                let child_dir = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = child_dir.metadata()?;
                if !meta.file_type().is_dir()
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child directory identity drifted before unlinkat(AT_REMOVEDIR)",
                    ));
                }
            }
            // SAFETY: 锚定在已核验 dir_fd 上原子删除空目录
            if unsafe { unlinkat(dir_fd, c_name.as_ptr(), AT_REMOVEDIR_DARWIN) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn bind_command_cwd(
            &self,
            cmd: &mut std::process::Command,
        ) -> std::io::Result<()> {
            use std::os::unix::io::AsRawFd;
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            // SAFETY: pre_exec 闭包仅调用 POSIX async-signal-safe 的 fchdir(2) 与 errno 读取；
            // cloned_dir 带有 O_CLOEXEC，exec 后由内核自动关闭，零描述符泄漏
            unsafe {
                cmd.pre_exec(move || {
                    if fchdir(cloned_dir.as_raw_fd()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Ok(())
        }

        /// 在 `pre_exec` 内以零堆分配栈缓冲逐字节核对已打开 `cfg_fd` 的原始字节与预期配置完全一致
        fn verify_open_fd_exact_bytes_darwin(
            cfg_fd: std::ffi::c_int,
            expected: &[u8],
        ) -> std::io::Result<()> {
            let mut offset = 0usize;
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe {
                    read(
                        cfg_fd,
                        buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                        buf.len(),
                    )
                };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(EINTR_DARWIN) {
                        continue;
                    }
                    return Err(err);
                }
                let count = n as usize;
                if count == 0 {
                    break;
                }
                let end = offset.saturating_add(count);
                if end > expected.len() || buf[..count] != expected[offset..end] {
                    return Err(std::io::Error::from_raw_os_error(ESTALE_DARWIN));
                }
                offset = end;
            }
            if offset != expected.len() {
                return Err(std::io::Error::from_raw_os_error(ESTALE_DARWIN));
            }
            Ok(())
        }

        pub(crate) fn bind_strict_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_ancestors_and_dir: &[(std::path::PathBuf, super::FileIdentity)],
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<std::sync::Arc<[u8]>>,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            let mut ancestor_checks = Vec::with_capacity(expected_ancestors_and_dir.len());
            for (anc_path, anc_id) in expected_ancestors_and_dir {
                let c_path =
                    std::ffi::CString::new(anc_path.as_os_str().as_bytes()).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Ancestor path contains NUL byte",
                        )
                    })?;
                ancestor_checks.push((c_path, *anc_id));
            }
            let c_lock_name = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg_name = std::ffi::CString::new("config").expect("static cstr");

            // SAFETY: pre_exec 闭包内仅调用 async-signal-safe 的 fchdir / openat / fstat / read / close 系统调用，
            // 全部 CString 与预期字节切片均在 fork 前完成分配，闭包内零堆分配、零锁。
            unsafe {
                cmd.pre_exec(move || {
                    let dir_fd = cloned_dir.as_raw_fd();
                    if fchdir(dir_fd) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // 1. 紧邻 execve 前按非跟随 O_NOFOLLOW|O_DIRECTORY 复核全部祖先目录与目标目录节点身份
                    for (c_path, expected_id) in &ancestor_checks {
                        let fd = openat(
                            AT_FDCWD_DARWIN,
                            c_path.as_ptr(),
                            O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN | O_CLOEXEC_DARWIN,
                        );
                        if fd < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        let dir_obj = std::fs::File::from_raw_fd(fd);
                        let meta = dir_obj.metadata()?;
                        if !meta.file_type().is_dir()
                            || meta.dev() != expected_id.volume_id
                            || meta.ino() != expected_id.file_id_low
                        {
                            return Err(std::io::Error::from_raw_os_error(EXDEV_DARWIN));
                        }
                    }
                    // 2. 紧邻 execve 前核对 config.lock 必须不存在（加 O_NONBLOCK 杜绝无写端 FIFO 卡死 pre_exec）
                    let lock_fd = openat(
                        dir_fd,
                        c_lock_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    );
                    if lock_fd >= 0 {
                        let _lock_file = std::fs::File::from_raw_fd(lock_fd);
                        return Err(std::io::Error::from_raw_os_error(EEXIST_DARWIN));
                    }
                    let lock_err = std::io::Error::last_os_error();
                    if lock_err.raw_os_error() != Some(ENOENT_DARWIN) {
                        return Err(lock_err);
                    }
                    // 3. 紧邻 execve 前核对 config 节点身份、常规文件类型、单硬链接与完整原始字节（防同 inode 原地改写）
                    let cfg_fd = openat(
                        dir_fd,
                        c_cfg_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    );
                    match expected_config_identity {
                        Some(exp_id) => {
                            if cfg_fd < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            let cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                            let meta = cfg_file.metadata()?;
                            if !meta.file_type().is_file()
                                || meta.nlink() != 1
                                || meta.dev() != exp_id.volume_id
                                || meta.ino() != exp_id.file_id_low
                            {
                                return Err(std::io::Error::from_raw_os_error(EXDEV_DARWIN));
                            }
                            if let Some(ref exp_bytes) = expected_config_bytes {
                                if meta.len() != exp_bytes.len() as u64 {
                                    return Err(std::io::Error::from_raw_os_error(ESTALE_DARWIN));
                                }
                                Self::verify_open_fd_exact_bytes_darwin(
                                    cfg_file.as_raw_fd(),
                                    exp_bytes,
                                )?;
                            }
                        }
                        None => {
                            if cfg_fd >= 0 {
                                let _cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                                return Err(std::io::Error::from_raw_os_error(EEXIST_DARWIN));
                            }
                            let cfg_err = std::io::Error::last_os_error();
                            if cfg_err.raw_os_error() != Some(ENOENT_DARWIN) {
                                return Err(cfg_err);
                            }
                        }
                    }
                    Ok(())
                });
            }
            Ok(())
        }

        pub(crate) fn bind_pinned_fd_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<std::sync::Arc<[u8]>>,
        ) -> std::io::Result<()> {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            let c_lock_name = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg_name = std::ffi::CString::new("config").expect("static cstr");

            // SAFETY: pre_exec 仅锚定在已持有的目录 fd 上执行 fchdir / openat / fstat / read，不解析已被替换的外部路径
            unsafe {
                cmd.pre_exec(move || {
                    let dir_fd = cloned_dir.as_raw_fd();
                    if fchdir(dir_fd) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let lock_fd = openat(
                        dir_fd,
                        c_lock_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    );
                    if lock_fd >= 0 {
                        let _lock_file = std::fs::File::from_raw_fd(lock_fd);
                        return Err(std::io::Error::from_raw_os_error(EEXIST_DARWIN));
                    }
                    let lock_err = std::io::Error::last_os_error();
                    if lock_err.raw_os_error() != Some(ENOENT_DARWIN) {
                        return Err(lock_err);
                    }
                    let cfg_fd = openat(
                        dir_fd,
                        c_cfg_name.as_ptr(),
                        O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
                    );
                    match expected_config_identity {
                        Some(exp_id) => {
                            if cfg_fd < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            let cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                            let meta = cfg_file.metadata()?;
                            if !meta.file_type().is_file()
                                || meta.nlink() != 1
                                || meta.dev() != exp_id.volume_id
                                || meta.ino() != exp_id.file_id_low
                            {
                                return Err(std::io::Error::from_raw_os_error(EXDEV_DARWIN));
                            }
                            if let Some(ref exp_bytes) = expected_config_bytes {
                                if meta.len() != exp_bytes.len() as u64 {
                                    return Err(std::io::Error::from_raw_os_error(ESTALE_DARWIN));
                                }
                                Self::verify_open_fd_exact_bytes_darwin(
                                    cfg_file.as_raw_fd(),
                                    exp_bytes,
                                )?;
                            }
                        }
                        None => {
                            if cfg_fd >= 0 {
                                let _cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                                return Err(std::io::Error::from_raw_os_error(EEXIST_DARWIN));
                            }
                            let cfg_err = std::io::Error::last_os_error();
                            if cfg_err.raw_os_error() != Some(ENOENT_DARWIN) {
                                return Err(cfg_err);
                            }
                        }
                    }
                    Ok(())
                });
            }
            Ok(())
        }
    }

    /// 以 `O_NOFOLLOW | O_DIRECTORY` 原子打开常规目录描述符并核验与路径节点身份一致
    pub(crate) fn open_pinned_directory_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<OsPinnedDirectory> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let meta_before = std::fs::symlink_metadata(path)?;
        if meta_before.file_type().is_symlink() || !meta_before.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink directory",
            ));
        }
        let dir_file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN)
            .open(path)?;
        let fd_meta = dir_file.metadata()?;
        if !fd_meta.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a directory",
            ));
        }
        let fd_id = super::FileIdentity {
            volume_id: fd_meta.dev(),
            file_id_high: 0,
            file_id_low: fd_meta.ino(),
        };
        if fd_id.volume_id != meta_before.dev() || fd_id.file_id_low != meta_before.ino() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory identity changed between lstat and open(O_NOFOLLOW|O_DIRECTORY)",
            ));
        }
        let meta_after = std::fs::symlink_metadata(path)?;
        if meta_after.file_type().is_symlink()
            || !meta_after.file_type().is_dir()
            || meta_after.dev() != fd_id.volume_id
            || meta_after.ino() != fd_id.file_id_low
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path drifted or became symlink during pinning",
            ));
        }
        Ok(OsPinnedDirectory {
            dir_file,
            path: path.to_path_buf(),
            identity: fd_id,
        })
    }

    /// 通过 macOS 原生 `renamex_np(..., RENAME_EXCL)` 执行原子无覆盖目录交付（目标存在哪怕为空目录亦原子失败，绝不回退 `fs::rename`）
    pub(crate) fn rename_dir_no_replace(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子无覆盖目录重命名的源路径与目标路径不能为空",
            ));
        }
        let c_from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "源路径包含非法 NUL 字节")
        })?;
        let c_to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标路径包含非法 NUL 字节",
            )
        })?;
        // SAFETY: c_from 与 c_to 均为 NUL 结尾的有效 C 字符串，RENAME_EXCL 保证内核级原子无覆盖语义
        let rc = unsafe { renamex_np(c_from.as_ptr(), c_to.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            if let Some(parent) = to.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// 通过 macOS `pathconf(_PC_CASE_SENSITIVE)` 探测目标目录所在卷的实际大小写敏感性（异常时降级只读节点比对）
    pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: c_path 为有效 NUL 结尾路径，PC_CASE_SENSITIVE (=11) 为 Darwin 标准常量
            let rc = unsafe { pathconf(c_path.as_ptr(), PC_CASE_SENSITIVE) };
            if rc == 1 {
                return true;
            }
            if rc == 0 {
                return false;
            }
        }
        probe_dir_case_sensitivity_readonly(dir, false)
    }
}

#[cfg(target_os = "macos")]
pub use os_adapter::CurrentOsAdapter as MacOsAdapter;

#[cfg(target_os = "linux")]
pub mod os_adapter {
    use super::env::parse_proc_environ_has_tree_tokens;
    use super::process_io::run_command_output_bounded;
    #[cfg(not(platform_branch_harness))]
    use super::process_io::{read_tokio_stream_into, read_tokio_stream_with_consumer};
    use super::process_probe::{compute_posix_descendants, is_unix_mode_world_writable};
    use super::process_termination::{
        finalize_termination_with_pipes, PosixPipeConfirmationTracker,
    };
    use super::process_tree_identity::{
        classify_process_identity_state, decide_tracked_target_action,
        evaluate_root_pgid_exit_state, parse_linux_proc_stat_starttime,
        parse_linux_uptime_to_jiffies, parse_ps_tree_output, resolve_effective_reap_wall_bound,
        should_signal_root_pgid, verify_candidate_descendant_identity, CandidateIdentityCheck,
        ProcessStartTime, RootPgidExitCheck, TrackedTargetDecision,
    };
    use super::text_path::probe_dir_case_sensitivity_readonly;
    use super::{
        apply_posix_os_policy, PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter,
        ProcessPolicy,
    };

    const SIGTERM: std::ffi::c_int = 15;
    const SIGKILL: std::ffi::c_int = 9;
    const X_OK: std::ffi::c_int = 1;
    const ESRCH: i32 = 3;
    const EPERM: i32 = 1;
    const SC_CLK_TCK: std::ffi::c_int = 2;
    const AT_FDCWD: std::ffi::c_int = -100;
    const AT_REMOVEDIR_LINUX: std::ffi::c_int = 0x200;
    const RENAME_NOREPLACE: std::ffi::c_uint = 1;
    const RENAME_EXCHANGE_LINUX: std::ffi::c_uint = 2;
    const O_RDWR_LINUX: std::ffi::c_int = 0o2;
    const O_CREAT_LINUX: std::ffi::c_int = 0o100;
    const O_EXCL_LINUX: std::ffi::c_int = 0o200;
    const ENOENT_LINUX: i32 = 2;
    const EINTR_LINUX: i32 = 4;
    const EEXIST_LINUX: i32 = 17;
    const EXDEV_LINUX: i32 = 18;
    const ENOTDIR_LINUX: i32 = 20;
    const EISDIR_LINUX: i32 = 21;
    const EINVAL: i32 = 22;
    const ENOSYS: i32 = 38;
    const ELOOP_LINUX: i32 = 40;
    const EOPNOTSUPP: i32 = 95;
    const ESTALE_LINUX: i32 = 116;
    const O_NONBLOCK_LINUX: std::ffi::c_int = 0o4000;
    const O_CLOEXEC_LINUX: std::ffi::c_int = 0o200_0000;
    const F_GETFL_LINUX: std::ffi::c_int = 3;
    const F_SETFL_LINUX: std::ffi::c_int = 4;

    /// 运行时依据 `std::env::consts::ARCH` 返回 Linux 内核冻结 ABI 常量 `(O_DIRECTORY, O_NOFOLLOW)`（零新增平台 `#[cfg]`）
    fn linux_open_dir_nofollow_flags() -> (std::ffi::c_int, std::ffi::c_int) {
        match std::env::consts::ARCH {
            "aarch64" | "arm" | "powerpc" | "powerpc64" => (0o004_0000, 0o010_0000),
            _ => (0o020_0000, 0o040_0000),
        }
    }

    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
        fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
        fn geteuid() -> u32;
        fn sysconf(name: std::ffi::c_int) -> std::ffi::c_long;
        fn renameat2(
            olddirfd: std::ffi::c_int,
            oldpath: *const std::ffi::c_char,
            newdirfd: std::ffi::c_int,
            newpath: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
        fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
        fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn openat(
            dirfd: std::ffi::c_int,
            pathname: *const std::ffi::c_char,
            flags: std::ffi::c_int,
            ...
        ) -> std::ffi::c_int;
        fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
        fn readlinkat(
            dirfd: std::ffi::c_int,
            pathname: *const std::ffi::c_char,
            buf: *mut std::ffi::c_char,
            bufsiz: usize,
        ) -> isize;
        fn mkfifo(pathname: *const std::ffi::c_char, mode: u32) -> std::ffi::c_int;
        fn unlinkat(
            dirfd: std::ffi::c_int,
            pathname: *const std::ffi::c_char,
            flags: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }

    fn clear_fd_nonblock_linux(fd: std::ffi::c_int) -> std::io::Result<()> {
        let flags = unsafe { fcntl(fd, F_GETFL_LINUX) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (flags & O_NONBLOCK_LINUX) != 0 {
            let cleared = flags & !O_NONBLOCK_LINUX;
            if unsafe { fcntl(fd, F_SETFL_LINUX, cleared) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn current_pgrp() -> Option<u32> {
        let pg = unsafe { getpgrp() };
        (pg > 0).then_some(pg as u32)
    }

    fn getpgid_checked(pid: u32) -> Option<u32> {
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
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let rc = unsafe { kill(target, sig) };
        if rc == 0 {
            return Ok(super::ProcessSignalOutcome::Signaled);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ESRCH) => Ok(super::ProcessSignalOutcome::AlreadyExited),
            Some(EPERM) => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("kill({target}, {sig}) permission denied: {err}"),
            )),
            _ => Err(err),
        }
    }

    fn send_signal_pgid(
        pgid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Refusing to signal PGID <= 1",
            ));
        }
        send_signal_raw(-raw, sig)
    }

    fn send_signal_pid(
        pid: u32,
        sig: std::ffi::c_int,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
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

    fn probe_pgid_alive(pgid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pgid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PGID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(-raw)
    }

    fn probe_pid_alive(pid: u32) -> std::io::Result<bool> {
        let raw = std::ffi::c_int::try_from(pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "PID exceeds c_int")
        })?;
        if raw <= 1 {
            return Ok(false);
        }
        probe_raw(raw)
    }

    fn read_process_start_time(pid: u32) -> Option<ProcessStartTime> {
        if pid == 0 {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let starttime = parse_linux_proc_stat_starttime(&stat)?;
        Some(ProcessStartTime::LinuxJiffies(starttime))
    }

    fn current_wall_start_time() -> Option<ProcessStartTime> {
        let ticks_per_sec = unsafe { sysconf(SC_CLK_TCK) };
        let clk_tck = u64::try_from(ticks_per_sec).ok()?;
        if clk_tck == 0 {
            return None;
        }
        let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
        let jiffies = parse_linux_uptime_to_jiffies(&uptime, clk_tck)?;
        Some(ProcessStartTime::LinuxJiffies(jiffies))
    }

    pub(super) fn sample_reap_bound() -> Option<ProcessStartTime> {
        current_wall_start_time()
    }

    fn query_process_identity_state(
        pid: u32,
        recorded_start: Option<ProcessStartTime>,
    ) -> super::ProcessIdentityState {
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

    fn scan_proc_environ_pids(
        rows: &[super::PsTreeRow],
        root_start: ProcessStartTime,
        token: &super::ProcessTreeToken,
        self_pid: u32,
        own_pgid: Option<u32>,
    ) -> (Vec<u32>, std::collections::HashMap<u32, ProcessStartTime>) {
        let has_token = !token.tree_id.is_empty() && !token.nonce.is_empty();
        let mut matched = Vec::new();
        let mut discovered_starts = std::collections::HashMap::new();
        for &row in rows {
            if row.pid <= 1 || row.pid == self_pid || own_pgid == Some(row.pgid) {
                continue;
            }
            let Some(cand_start) = read_process_start_time(row.pid) else {
                continue;
            };
            // 冻结首次发现候选时读取的 cand_start，禁止在后续过滤阶段丢弃并重读覆盖身份基线；
            // 即使早于根进程也先记录基线，避免后续 ppid/pgid 候选因缺失基线被误判为 Unverifiable
            discovered_starts.insert(row.pid, cand_start);
            if !cand_start.is_not_older_than_root(root_start) {
                continue;
            }
            if !has_token {
                continue;
            }
            let Ok(env_bytes) = std::fs::read(format!("/proc/{}/environ", row.pid)) else {
                continue;
            };
            if parse_proc_environ_has_tree_tokens(&env_bytes, &token.tree_id, &token.nonce)
                && read_process_start_time(row.pid) == Some(cand_start)
            {
                matched.push(row.pid);
            }
        }
        (matched, discovered_starts)
    }

    fn snapshot_ps_tree_rows(
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<super::PsTreeRow>> {
        let tree_cmd = {
            let mut c = std::process::Command::new("ps");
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

    fn snapshot_descendants_with_identity(
        root_pid: u32,
        root_identity: super::ProcessIdentityState,
        root_start_bound: Option<ProcessStartTime>,
        token: &super::ProcessTreeToken,
        timeout: std::time::Duration,
    ) -> std::io::Result<Vec<(u32, ProcessStartTime)>> {
        let Some(root_start) = root_start_bound else {
            return Ok(Vec::new());
        };
        let rows = snapshot_ps_tree_rows(timeout)?;
        let self_pid = std::process::id();
        let own_pgid = current_pgrp();
        let (env_pids, discovered_starts) =
            scan_proc_environ_pids(&rows, root_start, token, self_pid, own_pgid);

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
    fn record_reap_bound_once(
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

    #[allow(dead_code)]
    pub(crate) struct OsSupervisedStdChild {
        child: std::process::Child,
        stdout: Option<std::fs::File>,
        stderr: Option<std::fs::File>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
    }

    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_std(
        mut cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedStdChild, OsProcessTreeState)> {
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        state.attach_pid(child.id());
        let reap_bound = state.reap_bound_handle();
        let stdout = child
            .stdout
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        let stderr = child
            .stderr
            .take()
            .map(|s| std::fs::File::from(std::os::unix::io::OwnedFd::from(s)));
        Ok((
            OsSupervisedStdChild {
                child,
                stdout,
                stderr,
                reap_bound,
            },
            state,
        ))
    }

    #[allow(dead_code)]
    impl OsSupervisedStdChild {
        pub(crate) fn id(&self) -> u32 {
            self.child.id()
        }

        pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
            self.stdout.take()
        }

        pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
            self.stderr.take()
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            // 先于内核 waitpid 采样回收上界，确保记录时刻严格 <= 实际内核回收时刻
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn kill(&mut self) -> std::io::Result<()> {
            self.child.kill()
        }
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) struct OsSupervisedAsyncChild {
        child: tokio::process::Child,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    pub(crate) fn spawn_supervised_async(
        cmd: std::process::Command,
        token: super::ProcessTreeToken,
    ) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
        let mut tokio_cmd = tokio::process::Command::from(cmd);
        tokio_cmd
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = tokio_cmd.spawn()?;
        let mut state = OsProcessTreeState::new(token);
        if let Some(pid) = child.id() {
            state.attach_pid(pid);
        }
        let reap_bound = state.reap_bound_handle();
        Ok((OsSupervisedAsyncChild { child, reap_bound }, state))
    }

    #[cfg(not(platform_branch_harness))]
    #[allow(dead_code)]
    impl OsSupervisedAsyncChild {
        pub(crate) fn id(&self) -> Option<u32> {
            self.child.id()
        }

        pub(crate) fn spawn_stdout_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(read_tokio_stream_into(
                stream,
                sink,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_reader(
            &mut self,
            sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(read_tokio_stream_into(
                stream,
                sink,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stdout_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stdout.take()?;
            Some(tokio::spawn(read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stdout_flag(),
                monitor.stdout_failed_flag(),
            )))
        }

        pub(crate) fn spawn_stderr_consumer<F>(
            &mut self,
            on_chunk: F,
            monitor: super::PipeEofMonitor,
        ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
        where
            F: FnMut(&[u8]) + Send + 'static,
        {
            let stream = self.child.stderr.take()?;
            Some(tokio::spawn(read_tokio_stream_with_consumer(
                stream,
                on_chunk,
                monitor.stderr_flag(),
                monitor.stderr_failed_flag(),
            )))
        }

        pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            // 每次 poll 实际调用 waitpid(WNOHANG) 前采样上界：Pending 时丢弃（不锁死早退时间戳），
            // 仅在真正回收子进程的同一次 poll 中写入，保证严格 <= 内核回收时刻且覆盖等待期间派生的合法孤儿
            let reap_bound = &self.reap_bound;
            let mut wait_fut = std::pin::pin!(self.child.wait());
            std::future::poll_fn(|cx| {
                let pre_reap_bound = current_wall_start_time();
                match std::future::Future::poll(wait_fut.as_mut(), cx) {
                    std::task::Poll::Ready(Ok(status)) => {
                        record_reap_bound_once(reap_bound, pre_reap_bound);
                        std::task::Poll::Ready(Ok(status))
                    }
                    other => other,
                }
            })
            .await
        }

        pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            let pre_reap_bound = current_wall_start_time();
            let result = self.child.try_wait()?;
            if result.is_some() {
                record_reap_bound_once(&self.reap_bound, pre_reap_bound);
            }
            Ok(result)
        }

        pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
            self.child.start_kill()
        }
    }

    pub(crate) struct OsProcessTreeState {
        root_pid: Option<u32>,
        root_start_time: Option<ProcessStartTime>,
        fallback_root_start_time: Option<ProcessStartTime>,
        last_matched_wall: Option<ProcessStartTime>,
        reap_bound: std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>>,
        token: super::ProcessTreeToken,
        tracked_pids: std::collections::BTreeMap<u32, ProcessStartTime>,
    }

    impl OsProcessTreeState {
        pub(crate) fn new(token: super::ProcessTreeToken) -> Self {
            Self {
                root_pid: None,
                root_start_time: None,
                fallback_root_start_time: read_process_start_time(std::process::id()),
                last_matched_wall: None,
                reap_bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
                token,
                tracked_pids: std::collections::BTreeMap::new(),
            }
        }

        #[allow(dead_code)]
        fn reap_bound_handle(&self) -> std::sync::Arc<std::sync::Mutex<Option<ProcessStartTime>>> {
            std::sync::Arc::clone(&self.reap_bound)
        }

        fn current_reap_bound(&self) -> Option<ProcessStartTime> {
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
        pub(super) fn record_root_exited_early_with_bound(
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
        pub(super) fn recorded_reap_bound(&self) -> Option<ProcessStartTime> {
            self.current_reap_bound()
        }

        #[allow(dead_code)]
        pub(crate) fn has_root_start_time(&self) -> bool {
            self.root_start_time.is_some()
        }

        fn effective_root_start_bound(&self) -> Option<ProcessStartTime> {
            self.root_start_time.or(self.fallback_root_start_time)
        }

        /// 查询根进程四态身份并在严格受控条件下单调锁定回收时刻上界：
        /// - 一旦 `root_exited_early == true` 或已有更早回收上界，绝不以当前墙钟放宽上界；
        /// - 严禁在观测到 `DefinitelyExited | Changed` 后再采样当前墙钟，仅使用回收前已实证 `Matched` 时的采样上界。
        fn query_root_identity_and_maybe_record_reap_bound(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            pre_reap_wall_candidate: Option<ProcessStartTime>,
        ) -> super::ProcessIdentityState {
            let before_probe_wall = if !root_exited_early {
                current_wall_start_time()
            } else {
                None
            };
            let state = query_process_identity_state(root_pid, self.root_start_time);
            if !root_exited_early && state == super::ProcessIdentityState::Matched {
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
                    super::ProcessIdentityState::DefinitelyExited
                        | super::ProcessIdentityState::Changed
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
        fn reap_and_query_root_identity<F: FnMut()>(
            &mut self,
            root_pid: u32,
            root_exited_early: bool,
            root_observed_matched: &mut bool,
            try_reap: &mut F,
        ) -> super::ProcessIdentityState {
            let mut pre_reap_wall = None;
            if !root_exited_early {
                let before_probe_wall = current_wall_start_time();
                if query_process_identity_state(root_pid, self.root_start_time)
                    == super::ProcessIdentityState::Matched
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
                &self.token,
                std::time::Duration::from_millis(200),
            )
            .map(|items| items.into_iter().map(|(desc, _)| desc).collect())
        }

        fn signal_tree(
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
                        let recheck_identity =
                            query_process_identity_state(desc, Some(recorded_start));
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

        fn check_all_targets_exited(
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
            let pgid_alive = match evaluate_root_pgid_exit_state(
                root_pid,
                self_pid,
                own_pgid,
                root_identity,
                || probe_pgid_alive(root_pid).map_err(|err| err.to_string()),
            ) {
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

        pub(crate) fn terminate_tree_sync(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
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
                if let Some(outcome) =
                    pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                {
                    try_reap();
                    return outcome;
                }
                let pipe_deadline = confirm_timeout.min(std::time::Duration::from_millis(200));
                let pipe_start = std::time::Instant::now();
                loop {
                    let root_identity = self.reap_and_query_root_identity(
                        pid,
                        root_exited_early,
                        &mut root_observed_matched,
                        &mut try_reap,
                    );
                    if pipe_monitor.has_read_failure() {
                        try_reap();
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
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
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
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
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    std::thread::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)));
                }
            }

            let term_err = self
                .signal_tree(pid, SIGTERM, root_exited_early, &mut root_observed_matched)
                .err();

            let grace_start = std::time::Instant::now();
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
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            scan_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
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
                std::thread::sleep(poll_interval.min(grace.saturating_sub(elapsed)));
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

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
                    "Failed to SIGKILL POSIX process tree pid {pid}: {detail}"
                ));
            }

            let confirm_start = std::time::Instant::now();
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
                        &self.token,
                        scan_timeout,
                    ) {
                        Ok(more) if more.is_empty() => {
                            last_probe_err = None;
                            if let Some(outcome) =
                                pipe_tracker.evaluate_when_tracked_empty("POSIX", pid, pipe_monitor)
                            {
                                try_reap();
                                return outcome;
                            }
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
                                return super::TerminationOutcome::TerminationFailed(format!(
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
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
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
                std::thread::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)));
            }
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn terminate_tree_async(
            &mut self,
            root_exited_early: bool,
            grace: std::time::Duration,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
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
                        return super::TerminationOutcome::ExitUnconfirmed(
                            pipe_monitor.read_failure_diagnostic("POSIX", pid),
                        );
                    }
                    match snapshot_descendants_with_identity(
                        pid,
                        root_identity,
                        self.effective_root_start_bound(),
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
                                if let Some(outcome) = pipe_tracker.evaluate_when_tracked_empty(
                                    "POSIX",
                                    pid,
                                    pipe_monitor,
                                ) {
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
                        } else if pipe_monitor.all_pipes_eof()
                            && pipe_tracker.unknown_holder_observed()
                        {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
                        } else {
                            pipe_monitor.eof_timeout_diagnostic(
                                "POSIX",
                                pid,
                                pipe_deadline.as_millis(),
                            )
                        };
                        return super::TerminationOutcome::ExitUnconfirmed(detail);
                    }
                    tokio::time::sleep(poll_interval.min(pipe_deadline.saturating_sub(elapsed)))
                        .await;
                }
            }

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

            if let Err(kill_err) =
                self.signal_tree(pid, SIGKILL, root_exited_early, &mut root_observed_matched)
            {
                try_reap();
                let detail = match term_err {
                    Some(te) => format!("{kill_err} (after SIGTERM error: {te})"),
                    None => kill_err.to_string(),
                };
                return super::TerminationOutcome::TerminationFailed(format!(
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
                                return super::TerminationOutcome::TerminationFailed(format!(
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
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.read_failure_diagnostic("POSIX", pid),
                            );
                        }
                        if !pipe_monitor.all_pipes_eof() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                pipe_monitor.eof_timeout_diagnostic(
                                    "POSIX",
                                    pid,
                                    confirm_timeout.as_millis(),
                                ),
                            );
                        }
                        if pipe_tracker.unknown_holder_observed() {
                            return super::TerminationOutcome::ExitUnconfirmed(
                                super::unknown_pipe_holder_diagnostic("POSIX", pid),
                            );
                        }
                    }
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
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
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
        }

        pub(crate) fn drop_kill_sync(&mut self) {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                return;
            };
            let self_pid = std::process::id();
            let own_pgid = current_pgrp();
            // Drop 阶段严禁以当前墙钟补写或放宽回收上界，仅沿用已锁定的 reap_bound
            let mut allow_capture = false;
            let root_identity = self.query_root_identity_and_maybe_record_reap_bound(
                pid,
                true,
                &mut allow_capture,
                None,
            );
            if should_signal_root_pgid(pid, pid, self_pid, own_pgid, root_identity) {
                let _ = send_signal_pgid(pid, SIGKILL);
            }
            let scan_timeout = std::time::Duration::from_millis(120);
            if let Ok(more) = snapshot_descendants_with_identity(
                pid,
                root_identity,
                self.effective_root_start_bound(),
                &self.token,
                scan_timeout,
            ) {
                for (d, ts) in more {
                    self.tracked_pids.entry(d).or_insert(ts);
                }
            }
            let _ = self.signal_tree(pid, SIGKILL, true, &mut allow_capture);
        }

        #[cfg(not(platform_branch_harness))]
        pub(crate) async fn confirm_tree_exited_async(
            &mut self,
            root_exited_early: bool,
            confirm_timeout: std::time::Duration,
            pipe_monitor: &super::PipeEofMonitor,
            mut try_reap: impl FnMut(),
        ) -> super::TerminationOutcome {
            let Some(pid) = self.root_pid.filter(|&p| p > 1) else {
                try_reap();
                return finalize_termination_with_pipes(
                    super::TerminationOutcome::ConfirmedExited,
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
                    return super::TerminationOutcome::ExitUnconfirmed(
                        pipe_monitor.read_failure_diagnostic("POSIX", pid),
                    );
                }
                match snapshot_descendants_with_identity(
                    pid,
                    root_identity,
                    self.effective_root_start_bound(),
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
                    return super::TerminationOutcome::ExitUnconfirmed(match last_probe_err {
                        Some(detail) => format!(
                            "POSIX process tree pid {pid} exit unconfirmed after {}ms: {detail}",
                            confirm_timeout.as_millis()
                        ),
                        None if !pipe_monitor.all_pipes_eof() => pipe_monitor
                            .eof_timeout_diagnostic("POSIX", pid, confirm_timeout.as_millis()),
                        None if pipe_tracker.unknown_holder_observed() => {
                            super::unknown_pipe_holder_diagnostic("POSIX", pid)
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
                tokio::time::sleep(poll_interval.min(confirm_timeout.saturating_sub(elapsed)))
                    .await;
            }
        }
    }

    /// Linux 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Linux
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }
    }

    pub(crate) fn set_std_creation_flags(_cmd: &mut std::process::Command, _flags: u32) {}

    pub(crate) fn prepare_process_group(cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    pub(crate) fn terminate_process_tree_step(pid: u32, force_kill: bool) -> std::io::Result<()> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig).map(|_| ())
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn terminate_process_tree_step_async(
        pid: u32,
        force_kill: bool,
    ) -> std::io::Result<super::ProcessSignalOutcome> {
        let sig = if force_kill { SIGKILL } else { SIGTERM };
        send_signal_pgid(pid, sig)
    }

    pub(crate) fn is_process_alive(pid: u32) -> bool {
        probe_pid_alive(pid).unwrap_or(false)
    }

    #[cfg(not(platform_branch_harness))]
    pub(crate) async fn is_process_group_alive_async(pid: u32) -> std::io::Result<bool> {
        probe_pgid_alive(pid)
    }

    pub(crate) fn set_file_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)
    }

    #[allow(dead_code)]
    pub(crate) fn is_non_root_user() -> bool {
        unsafe { geteuid() != 0 }
    }

    pub(crate) fn set_executable_permissions(path: &std::path::Path) -> std::io::Result<()> {
        set_file_mode(path, 0o755)
    }

    pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { access(c_path.as_ptr(), X_OK) == 0 }
    }

    pub(crate) fn split_os_path_bytes(bytes: &[u8]) -> Vec<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        bytes
            .split(|&b| b == b':')
            .filter(|part| !part.is_empty())
            .map(|part| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(part)))
            .collect()
    }

    pub(crate) fn path_buf_from_raw_bytes(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        use std::os::unix::ffi::OsStrExt;
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }

    /// 通过 POSIX `rename(2)` 原地原子替换文件（绝不先删除旧目标文件），并尽力同步父目录元数据
    pub(crate) fn atomic_replace_file(
        src: &std::path::Path,
        dst: &std::path::Path,
    ) -> std::io::Result<()> {
        if src.as_os_str().is_empty() || dst.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子替换的源路径与目标路径不能为空",
            ));
        }
        std::fs::rename(src, dst)?;
        if let Some(parent) = dst.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    const LINUX_TRUSTED_CURL_CANDIDATES: &[&str] =
        &["/usr/bin/curl", "/bin/curl", "/usr/local/bin/curl"];
    const LINUX_TRUSTED_CURL_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/local"];

    /// 校验单个 Linux 候选 `curl` 路径：
    /// 必须存在、父目录非 world-writable、规范路径仍位于受信任系统目录、为常规文件、具真实可执行权限且自身与所在目录均非 world-writable。
    #[allow(dead_code)]
    pub(crate) fn validate_trusted_curl_candidate(
        candidate: &std::path::Path,
        trusted_dirs: &[&std::path::Path],
    ) -> Result<std::path::PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;

        if !candidate.is_absolute() {
            return Err(format!(
                "拒绝非绝对路径 curl 候选: '{}'",
                candidate.display()
            ));
        }
        let _symlink_meta = std::fs::symlink_metadata(candidate).map_err(|err| {
            format!(
                "候选 curl 路径 '{}' 不存在或不可访问: {err}",
                candidate.display()
            )
        })?;
        let candidate_parent = candidate
            .parent()
            .ok_or_else(|| format!("候选 curl 路径 '{}' 缺少父目录", candidate.display()))?;
        let candidate_parent_meta = std::fs::metadata(candidate_parent).map_err(|err| {
            format!(
                "无法读取候选 curl 父目录 '{}' 元数据: {err}",
                candidate_parent.display()
            )
        })?;
        if !candidate_parent_meta.is_dir() {
            return Err(format!(
                "候选 curl 父路径 '{}' 不是目录",
                candidate_parent.display()
            ));
        }
        if is_unix_mode_world_writable(candidate_parent_meta.permissions().mode()) {
            return Err(format!(
                "拒绝位于 world-writable 目录 '{}' 下的 curl 候选 '{}'",
                candidate_parent.display(),
                candidate.display()
            ));
        }

        let canonical = std::fs::canonicalize(candidate)
            .map_err(|err| format!("规范化候选 curl 路径 '{}' 失败: {err}", candidate.display()))?;

        let mut canonical_trusted_dirs = Vec::with_capacity(trusted_dirs.len());
        for &dir in trusted_dirs {
            if let Ok(canon_dir) = std::fs::canonicalize(dir) {
                canonical_trusted_dirs.push(canon_dir);
            } else if dir.is_absolute() {
                canonical_trusted_dirs.push(dir.to_path_buf());
            }
        }

        let matched_trusted_root = canonical_trusted_dirs
            .iter()
            .filter(|dir| canonical.starts_with(dir))
            .max_by_key(|dir| dir.components().count())
            .cloned()
            .ok_or_else(|| {
                format!(
                    "拒绝指向受信任系统目录之外的 curl 规范路径: '{}' (来源 '{}')",
                    canonical.display(),
                    candidate.display()
                )
            })?;

        let target_meta = std::fs::metadata(&canonical).map_err(|err| {
            format!(
                "无法读取规范 curl 路径 '{}' 元数据: {err}",
                canonical.display()
            )
        })?;
        if !target_meta.is_file() {
            return Err(format!(
                "拒绝非常规文件 curl 路径: '{}'",
                canonical.display()
            ));
        }
        if is_unix_mode_world_writable(target_meta.permissions().mode()) {
            return Err(format!(
                "拒绝 world-writable 的 curl 可执行文件: '{}'",
                canonical.display()
            ));
        }
        if !is_executable_file(&canonical) {
            return Err(format!(
                "候选 curl 文件 '{}' 不具备可执行权限",
                canonical.display()
            ));
        }

        let mut cursor = canonical.parent();
        while let Some(dir) = cursor {
            let dir_meta = std::fs::metadata(dir).map_err(|err| {
                format!(
                    "无法读取规范 curl 祖先目录 '{}' 元数据: {err}",
                    dir.display()
                )
            })?;
            if !dir_meta.is_dir() {
                return Err(format!("规范 curl 祖先路径 '{}' 不是目录", dir.display()));
            }
            if is_unix_mode_world_writable(dir_meta.permissions().mode()) {
                return Err(format!(
                    "拒绝位于 world-writable 规范目录 '{}' 内的 curl: '{}'",
                    dir.display(),
                    canonical.display()
                ));
            }
            if dir == matched_trusted_root.as_path() {
                break;
            }
            cursor = dir.parent();
        }

        Ok(canonical)
    }

    /// 仅从 Linux 受信任系统绝对路径列表解析并校验 `curl` 可执行文件
    pub(crate) fn resolve_trusted_curl_binary() -> Result<std::path::PathBuf, String> {
        let trusted_dirs: Vec<&std::path::Path> = LINUX_TRUSTED_CURL_DIRS
            .iter()
            .map(std::path::Path::new)
            .collect();
        let mut errors = Vec::new();
        for &candidate in LINUX_TRUSTED_CURL_CANDIDATES {
            match validate_trusted_curl_candidate(std::path::Path::new(candidate), &trusted_dirs) {
                Ok(path) => return Ok(path),
                Err(err) => errors.push(err),
            }
        }
        Err(format!(
            "未在 Linux 受信任系统路径中找到可用的 curl 可执行文件: {}",
            errors.join("; ")
        ))
    }

    /// 返回 Linux 最小受信任固定系统 PATH（不包含任意宿主可写目录）
    pub(crate) fn trusted_curl_path_env() -> String {
        "/usr/bin:/bin".to_string()
    }

    /// 非阻塞读取常规文件内容（允许跟随指向普通文件的符号链接，但以 `O_NONBLOCK` 打开并经 `fstat` 拒绝 FIFO/socket/设备与目录，RES-R1-P1-11）
    pub(crate) fn read_regular_file_nonblocking(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_CLOEXEC_LINUX | O_NONBLOCK_LINUX)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a regular file",
            ));
        }
        clear_fd_nonblock_linux(file.as_raw_fd())?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    #[allow(dead_code)]
    pub(crate) fn create_special_nonregular_entry_for_test(
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "FIFO path contains NUL byte",
            )
        })?;
        // SAFETY: c_path 为有效 NUL 结尾路径，0o600 为合法 Linux mode_t (u32)
        if unsafe { mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn remove_special_nonregular_entry_for_test(
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }

    #[allow(dead_code)]
    pub(crate) fn verify_nonblocking_special_device_rejection_for_test(
        temp_dir: &std::path::Path,
    ) -> Result<(), String> {
        let fifo_path = temp_dir.join(format!("turret-special-fifo-{}", std::process::id()));
        let _ = std::fs::remove_file(&fifo_path);
        create_special_nonregular_entry_for_test(&fifo_path).map_err(|err| {
            format!(
                "Failed creating Linux test FIFO '{}': {err}",
                fifo_path.display()
            )
        })?;
        let read_res = read_regular_file_nonblocking(&fifo_path);
        let inspect_res = inspect_regular_file_nofollow(&fifo_path);
        let reject_res = super::reject_special_non_regular_entry(&fifo_path);
        let _ = std::fs::remove_file(&fifo_path);
        if read_res.is_ok() {
            return Err("read_regular_file_nonblocking unexpectedly accepted FIFO".to_string());
        }
        if inspect_res.is_ok() {
            return Err("inspect_regular_file_nofollow unexpectedly accepted FIFO".to_string());
        }
        if reject_res.is_ok() {
            return Err("reject_special_non_regular_entry unexpectedly accepted FIFO".to_string());
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn create_file_symlink_for_test(
        target: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[allow(dead_code)]
    pub(crate) fn create_dir_reparse_or_symlink_for_test(
        target_dir: &std::path::Path,
        link: &std::path::Path,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target_dir, link)
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_set_secret(
        _service: &str,
        _account: &str,
        _secret: &[u8],
    ) -> Result<(), super::NativeKeychainError> {
        Err(super::NativeKeychainError::Unavailable(-1))
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_get_secret(
        _service: &str,
        _account: &str,
    ) -> Result<Vec<u8>, super::NativeKeychainError> {
        Err(super::NativeKeychainError::Unavailable(-1))
    }

    #[allow(dead_code)]
    pub(crate) fn keychain_delete_secret(
        _service: &str,
        _account: &str,
    ) -> Result<(), super::NativeKeychainError> {
        Err(super::NativeKeychainError::Unavailable(-1))
    }

    /// 读取路径自身底层 `(dev, ino)` 文件系统节点身份（使用 `symlink_metadata`，绝不跟随符号链接）
    pub(crate) fn symlink_file_identity(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(super::FileIdentity {
            volume_id: meta.dev(),
            file_id_high: 0,
            file_id_low: meta.ino(),
        })
    }

    /// 检测路径自身是否为符号链接（绝不跟随链接目标）
    pub(crate) fn is_symlink_or_reparse_point(path: &std::path::Path) -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(meta.file_type().is_symlink())
    }

    /// 非跟随校验常规文件（经父目录句柄 `/proc/self/fd` 锚定并核对前后 `lstat` 与 `fstat` 节点身份、硬链接数一致）
    pub(crate) fn inspect_regular_file_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::RegularFileNoFollowInfo> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::FromRawFd;

        let (_, o_nofollow) = linux_open_dir_nofollow_flags();
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Path contains NUL byte")
        })?;
        // SAFETY: c_path 为 NUL 结尾有效路径，openat(AT_FDCWD, ..., O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK) 原子拒绝符号链接且不阻塞于 FIFO
        let fd = unsafe {
            openat(
                AT_FDCWD,
                c_path.as_ptr(),
                o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
            )
        };
        if fd >= 0 {
            // SAFETY: fd 为 openat 返回的独占有效描述符
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let fd_meta = file.metadata()?;
            if !fd_meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Opened descriptor is not a regular file",
                ));
            }
            return Ok(super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: fd_meta.dev(),
                    file_id_high: 0,
                    file_id_low: fd_meta.ino(),
                },
                nlink: fd_meta.nlink(),
                readonly: fd_meta.permissions().readonly(),
            });
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ELOOP_LINUX) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Expected a regular non-symlink file",
            ));
        }
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            let meta_after = std::fs::symlink_metadata(path)?;
            if meta_after.file_type().is_symlink() || !meta_after.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Expected a regular non-symlink file",
                ));
            }
            return Ok(super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: meta_after.dev(),
                    file_id_high: 0,
                    file_id_low: meta_after.ino(),
                },
                nlink: meta_after.nlink(),
                readonly: meta_after.permissions().readonly(),
            });
        }
        Err(err)
    }

    /// 非跟随校验常规文件并核对已打开文件描述符与路径节点身份一致（拒绝符号链接、目录与打开瞬间掉包）
    pub(crate) fn open_regular_file_identity_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<super::FileIdentity> {
        inspect_regular_file_nofollow(path).map(|info| info.identity)
    }

    /// Linux 钉住目录句柄：持有经 `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` 打开的目录 fd，经 `openat` 原子非跟随校验子项并通过 `fchdir` 绑定子进程
    pub(crate) struct OsPinnedDirectory {
        dir_file: std::fs::File,
        path: std::path::PathBuf,
        identity: super::FileIdentity,
    }

    impl OsPinnedDirectory {
        pub(crate) fn identity(&self) -> super::FileIdentity {
            self.identity
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.path
        }

        pub(crate) fn inspect_child_entry_nofollow(
            &self,
            name: &str,
        ) -> std::io::Result<Option<super::PinnedChildEntryInfo>> {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验目录 fd，c_name 为有效 NUL 结尾文件名，O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK 原子拒绝符号链接且不阻塞 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                )
            };
            if fd >= 0 {
                // SAFETY: fd 为 openat 返回的独占有效描述符
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata()?;
                if meta.file_type().is_file() {
                    return Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                        super::RegularFileNoFollowInfo {
                            identity: super::FileIdentity {
                                volume_id: meta.dev(),
                                file_id_high: 0,
                                file_id_low: meta.ino(),
                            },
                            nlink: meta.nlink(),
                            readonly: meta.permissions().readonly(),
                        },
                    )));
                }
                return Ok(Some(super::PinnedChildEntryInfo::OtherFileType));
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ENOENT_LINUX) => Ok(None),
                Some(ELOOP_LINUX) => Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse)),
                Some(EISDIR_LINUX) => Ok(Some(super::PinnedChildEntryInfo::OtherFileType)),
                _ if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    let proc_child = std::path::PathBuf::from(format!(
                        "/proc/self/fd/{}",
                        self.dir_file.as_raw_fd()
                    ))
                    .join(name);
                    let meta = std::fs::symlink_metadata(&proc_child)?;
                    if meta.file_type().is_symlink() {
                        Ok(Some(super::PinnedChildEntryInfo::SymlinkOrReparse))
                    } else if meta.file_type().is_file() {
                        Ok(Some(super::PinnedChildEntryInfo::RegularFile(
                            super::RegularFileNoFollowInfo {
                                identity: super::FileIdentity {
                                    volume_id: meta.dev(),
                                    file_id_high: 0,
                                    file_id_low: meta.ino(),
                                },
                                nlink: meta.nlink(),
                                readonly: meta.permissions().readonly(),
                            },
                        )))
                    } else {
                        Ok(Some(super::PinnedChildEntryInfo::OtherFileType))
                    }
                }
                _ => Err(err),
            }
        }

        pub(crate) fn open_child_regular_file_nofollow(
            &self,
            name: &str,
            allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
        }

        pub(crate) fn open_child_regular_file_nofollow_os(
            &self,
            name: &std::ffi::OsStr,
            _allow_delete_share: bool,
        ) -> std::io::Result<Option<(super::RegularFileNoFollowInfo, std::fs::File)>> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            // SAFETY: self.dir_file 为已核验目录 fd，c_name 为有效 NUL 结尾文件名，O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK 拒绝符号链接且不阻塞 FIFO
            let fd = unsafe {
                openat(
                    self.dir_file.as_raw_fd(),
                    c_name.as_ptr(),
                    o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOENT_LINUX) {
                    return Ok(None);
                }
                if matches!(err.raw_os_error(), Some(ELOOP_LINUX) | Some(EISDIR_LINUX)) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "Refusing non-regular or symlink child '{}': {err}",
                            name.to_string_lossy()
                        ),
                    ));
                }
                return Err(err);
            }
            // SAFETY: fd 为 openat 返回的独占有效描述符
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Child '{}' is not a regular file", name.to_string_lossy()),
                ));
            }
            clear_fd_nonblock_linux(file.as_raw_fd())?;
            let info = super::RegularFileNoFollowInfo {
                identity: super::FileIdentity {
                    volume_id: meta.dev(),
                    file_id_high: 0,
                    file_id_low: meta.ino(),
                },
                nlink: meta.nlink(),
                readonly: meta.permissions().readonly(),
            };
            Ok(Some((info, file)))
        }

        fn readlinkat_child_bytes(
            dir_fd: std::ffi::c_int,
            c_name: &std::ffi::CString,
        ) -> std::io::Result<Vec<u8>> {
            let mut cap = 256usize;
            loop {
                let mut buf = vec![0u8; cap];
                let n = unsafe {
                    readlinkat(
                        dir_fd,
                        c_name.as_ptr(),
                        buf.as_mut_ptr().cast::<std::ffi::c_char>(),
                        buf.len(),
                    )
                };
                if n < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let len = n as usize;
                if len < buf.len() {
                    buf.truncate(len);
                    return Ok(buf);
                }
                cap = cap.saturating_mul(2);
                if cap > 64 * 1024 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Symlink target length exceeded safety limit",
                    ));
                }
            }
        }

        /// 清理独占哨兵文件（仅当该目录项节点身份仍严格等于哨兵自身时才 `unlinkat`）
        fn cleanup_unlink_guard_file_linux(
            dir_fd: std::ffi::c_int,
            c_guard: &std::ffi::CString,
            o_nofollow: std::ffi::c_int,
            guard_dev: u64,
            guard_ino: u64,
        ) {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::FromRawFd;

            let fd = unsafe {
                openat(
                    dir_fd,
                    c_guard.as_ptr(),
                    o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                )
            };
            if fd < 0 {
                return;
            }
            let guard_file = unsafe { std::fs::File::from_raw_fd(fd) };
            let matches_guard = guard_file.metadata().is_ok_and(|m| {
                m.file_type().is_file() && m.dev() == guard_dev && m.ino() == guard_ino
            });
            drop(guard_file);
            if matches_guard {
                let _ = unsafe { unlinkat(dir_fd, c_guard.as_ptr(), 0) };
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn unlink_verified_child_entry_nofollow_with_barrier<FFile, FLink, FCommit>(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
            expect_symlink: bool,
            expected_max_nlink: u64,
            expected_len: u64,
            verify_file_stream: FFile,
            verify_symlink_target: FLink,
            before_atomic_commit: FCommit,
        ) -> std::io::Result<()>
        where
            FFile: FnOnce(&mut std::fs::File) -> std::io::Result<bool>,
            FLink: FnOnce(&[u8]) -> bool,
            FCommit: FnOnce(),
        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child entry name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();

            let mut verified_regular_file: Option<std::fs::File> = None;
            if expect_symlink {
                let proc_child =
                    std::path::PathBuf::from(format!("/proc/self/fd/{dir_fd}")).join(name);
                let meta = std::fs::symlink_metadata(&proc_child)?;
                if !meta.file_type().is_symlink()
                    || meta.nlink() != 1
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Symlink identity drifted before atomic swap delete",
                    ));
                }
                let target_bytes = Self::readlinkat_child_bytes(dir_fd, &c_name)?;
                if target_bytes.len() as u64 != expected_len
                    || !verify_symlink_target(&target_bytes)
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Symlink target bytes drifted before atomic swap delete",
                    ));
                }
            } else {
                let fd = unsafe {
                    openat(
                        dir_fd,
                        c_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    )
                };
                if fd < 0 {
                    let err = std::io::Error::last_os_error();
                    if matches!(err.raw_os_error(), Some(ELOOP_LINUX) | Some(EISDIR_LINUX)) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Refusing to unlink symlink or directory as regular file",
                        ));
                    }
                    return Err(err);
                }
                let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata()?;
                let prev_nlink = meta.nlink();
                if !meta.file_type().is_file()
                    || prev_nlink == 0
                    || prev_nlink > expected_max_nlink
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                    || meta.len() != expected_len
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child file identity, link count, or length drifted before atomic swap delete",
                    ));
                }
                clear_fd_nonblock_linux(file.as_raw_fd())?;
                if !verify_file_stream(&mut file)? {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child file content digest drifted before atomic swap delete",
                    ));
                }
                verified_regular_file = Some(file);
            }

            static UNLINK_GUARD_SEQ: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1);
            let guard_seq = UNLINK_GUARD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let guard_nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let guard_str = format!(
                ".turret-unlink-guard-{}-{}-{}",
                std::process::id(),
                guard_seq,
                guard_nanos
            );
            let c_guard = std::ffi::CString::new(guard_str.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Guard filename contains NUL byte",
                )
            })?;
            let guard_fd = unsafe {
                openat(
                    dir_fd,
                    c_guard.as_ptr(),
                    O_CREAT_LINUX | O_EXCL_LINUX | O_RDWR_LINUX | o_nofollow | O_CLOEXEC_LINUX,
                    0o600 as std::ffi::c_uint,
                )
            };
            if guard_fd < 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "Failed creating atomic unlink guard file: {}",
                        std::io::Error::last_os_error()
                    ),
                ));
            }
            let (guard_dev, guard_ino) = {
                let guard_file = unsafe { std::fs::File::from_raw_fd(guard_fd) };
                let gm = guard_file.metadata()?;
                (gm.dev(), gm.ino())
            };

            before_atomic_commit();

            // 调用 Linux 原生 `renameat2(..., RENAME_EXCHANGE)` 非跟随原子双向交换目标项与哨兵（NARROW-P0-06）
            let swap_rc = unsafe {
                renameat2(
                    dir_fd,
                    c_name.as_ptr(),
                    dir_fd,
                    c_guard.as_ptr(),
                    RENAME_EXCHANGE_LINUX,
                )
            };
            if swap_rc != 0 {
                let err = std::io::Error::last_os_error();
                Self::cleanup_unlink_guard_file_linux(
                    dir_fd, &c_guard, o_nofollow, guard_dev, guard_ino,
                );
                if matches!(
                    err.raw_os_error(),
                    Some(ENOENT_LINUX)
                        | Some(EOPNOTSUPP)
                        | Some(EINVAL)
                        | Some(ENOSYS)
                        | Some(EXDEV_LINUX)
                ) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("Atomic object-bound exchange delete unavailable or entry vanished: {err}"),
                    ));
                }
                return Err(err);
            }

            let swapped_matches_expected = if expect_symlink {
                let proc_guard =
                    std::path::PathBuf::from(format!("/proc/self/fd/{dir_fd}/{guard_str}"));
                std::fs::symlink_metadata(&proc_guard).is_ok_and(|m| {
                    m.file_type().is_symlink()
                        && m.nlink() == 1
                        && m.dev() == expected_identity.volume_id
                        && m.ino() == expected_identity.file_id_low
                }) && Self::readlinkat_child_bytes(dir_fd, &c_guard)
                    .is_ok_and(|tb| tb.len() as u64 == expected_len)
            } else {
                let swapped_fd = unsafe {
                    openat(
                        dir_fd,
                        c_guard.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    )
                };
                if swapped_fd < 0 {
                    false
                } else {
                    let swapped_file = unsafe { std::fs::File::from_raw_fd(swapped_fd) };
                    swapped_file.metadata().is_ok_and(|m| {
                        m.file_type().is_file()
                            && m.dev() == expected_identity.volume_id
                            && m.ino() == expected_identity.file_id_low
                            && m.len() == expected_len
                            && m.nlink() > 0
                            && m.nlink() <= expected_max_nlink
                    })
                }
            };

            if !swapped_matches_expected {
                let revert_rc = unsafe {
                    renameat2(
                        dir_fd,
                        c_guard.as_ptr(),
                        dir_fd,
                        c_name.as_ptr(),
                        RENAME_EXCHANGE_LINUX,
                    )
                };
                if revert_rc == 0 {
                    Self::cleanup_unlink_guard_file_linux(
                        dir_fd, &c_guard, o_nofollow, guard_dev, guard_ino,
                    );
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child entry was swapped right before atomic delete; restored foreign entry intact",
                    ));
                }
                let revert_err = std::io::Error::last_os_error();
                return Err(std::io::Error::other(format!(
                    "Detected swapped child entry and failed restoring it from guard slot: {revert_err}"
                )));
            }

            Self::cleanup_unlink_guard_file_linux(
                dir_fd, &c_name, o_nofollow, guard_dev, guard_ino,
            );
            if unsafe { unlinkat(dir_fd, c_guard.as_ptr(), 0) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            drop(verified_regular_file);
            Ok(())
        }

        pub(crate) fn rmdir_child_dir_nofollow(
            &self,
            name: &std::ffi::OsStr,
            expected_identity: super::FileIdentity,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let (o_directory, o_nofollow) = linux_open_dir_nofollow_flags();
            let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Child directory name contains NUL byte",
                )
            })?;
            let dir_fd = self.dir_file.as_raw_fd();
            let fd = unsafe {
                openat(
                    dir_fd,
                    c_name.as_ptr(),
                    o_nofollow | o_directory | O_CLOEXEC_LINUX,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(ELOOP_LINUX) | Some(ENOTDIR_LINUX)) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Refusing to rmdir symlink or non-directory child",
                    ));
                }
                return Err(err);
            }
            {
                let child_dir = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = child_dir.metadata()?;
                if !meta.file_type().is_dir()
                    || meta.dev() != expected_identity.volume_id
                    || meta.ino() != expected_identity.file_id_low
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "Child directory identity drifted before unlinkat(AT_REMOVEDIR)",
                    ));
                }
            }
            if unsafe { unlinkat(dir_fd, c_name.as_ptr(), AT_REMOVEDIR_LINUX) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn bind_command_cwd(
            &self,
            cmd: &mut std::process::Command,
        ) -> std::io::Result<()> {
            use std::os::unix::io::AsRawFd;
            use std::os::unix::process::CommandExt;

            let cloned_dir = self.dir_file.try_clone()?;
            // SAFETY: pre_exec 闭包仅调用 POSIX async-signal-safe 的 fchdir(2) 与 errno 读取；
            // cloned_dir 默认带有 O_CLOEXEC，exec 后自动关闭
            unsafe {
                cmd.pre_exec(move || {
                    if fchdir(cloned_dir.as_raw_fd()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Ok(())
        }

        /// 在 `pre_exec` 内以零堆分配栈缓冲逐字节核对已打开 `cfg_fd` 的原始字节与预期配置完全一致
        fn verify_open_fd_exact_bytes_linux(
            cfg_fd: std::ffi::c_int,
            expected: &[u8],
        ) -> std::io::Result<()> {
            let mut offset = 0usize;
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe {
                    read(
                        cfg_fd,
                        buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                        buf.len(),
                    )
                };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(EINTR_LINUX) {
                        continue;
                    }
                    return Err(err);
                }
                let count = n as usize;
                if count == 0 {
                    break;
                }
                let end = offset.saturating_add(count);
                if end > expected.len() || buf[..count] != expected[offset..end] {
                    return Err(std::io::Error::from_raw_os_error(ESTALE_LINUX));
                }
                offset = end;
            }
            if offset != expected.len() {
                return Err(std::io::Error::from_raw_os_error(ESTALE_LINUX));
            }
            Ok(())
        }

        pub(crate) fn bind_strict_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_ancestors_and_dir: &[(std::path::PathBuf, super::FileIdentity)],
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<std::sync::Arc<[u8]>>,
        ) -> std::io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let (o_directory, o_nofollow) = linux_open_dir_nofollow_flags();
            let cloned_dir = self.dir_file.try_clone()?;
            let mut ancestor_checks = Vec::with_capacity(expected_ancestors_and_dir.len());
            for (anc_path, anc_id) in expected_ancestors_and_dir {
                let c_path =
                    std::ffi::CString::new(anc_path.as_os_str().as_bytes()).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Ancestor path contains NUL byte",
                        )
                    })?;
                ancestor_checks.push((c_path, *anc_id));
            }
            let c_lock_name = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg_name = std::ffi::CString::new("config").expect("static cstr");

            // SAFETY: pre_exec 闭包仅调用 async-signal-safe 的 fchdir / openat / fstat / read / close 系统调用，零堆分配。
            unsafe {
                cmd.pre_exec(move || {
                    let dir_fd = cloned_dir.as_raw_fd();
                    if fchdir(dir_fd) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    for (c_path, expected_id) in &ancestor_checks {
                        let fd = openat(
                            AT_FDCWD,
                            c_path.as_ptr(),
                            o_nofollow | o_directory | O_CLOEXEC_LINUX,
                        );
                        if fd < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        let dir_obj = std::fs::File::from_raw_fd(fd);
                        let meta = dir_obj.metadata()?;
                        if !meta.file_type().is_dir()
                            || meta.dev() != expected_id.volume_id
                            || meta.ino() != expected_id.file_id_low
                        {
                            return Err(std::io::Error::from_raw_os_error(EXDEV_LINUX));
                        }
                    }
                    let lock_fd = openat(
                        dir_fd,
                        c_lock_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    );
                    if lock_fd >= 0 {
                        let _lock_file = std::fs::File::from_raw_fd(lock_fd);
                        return Err(std::io::Error::from_raw_os_error(EEXIST_LINUX));
                    }
                    let lock_err = std::io::Error::last_os_error();
                    if lock_err.raw_os_error() != Some(ENOENT_LINUX) {
                        return Err(lock_err);
                    }
                    let cfg_fd = openat(
                        dir_fd,
                        c_cfg_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    );
                    match expected_config_identity {
                        Some(exp_id) => {
                            if cfg_fd < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            let cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                            let meta = cfg_file.metadata()?;
                            if !meta.file_type().is_file()
                                || meta.nlink() != 1
                                || meta.dev() != exp_id.volume_id
                                || meta.ino() != exp_id.file_id_low
                            {
                                return Err(std::io::Error::from_raw_os_error(EXDEV_LINUX));
                            }
                            if let Some(ref exp_bytes) = expected_config_bytes {
                                if meta.len() != exp_bytes.len() as u64 {
                                    return Err(std::io::Error::from_raw_os_error(ESTALE_LINUX));
                                }
                                Self::verify_open_fd_exact_bytes_linux(
                                    cfg_file.as_raw_fd(),
                                    exp_bytes,
                                )?;
                            }
                        }
                        None => {
                            if cfg_fd >= 0 {
                                let _cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                                return Err(std::io::Error::from_raw_os_error(EEXIST_LINUX));
                            }
                            let cfg_err = std::io::Error::last_os_error();
                            if cfg_err.raw_os_error() != Some(ENOENT_LINUX) {
                                return Err(cfg_err);
                            }
                        }
                    }
                    Ok(())
                });
            }
            Ok(())
        }

        pub(crate) fn bind_pinned_fd_identity_command_cwd(
            &self,
            cmd: &mut std::process::Command,
            expected_config_identity: Option<super::FileIdentity>,
            expected_config_bytes: Option<std::sync::Arc<[u8]>>,
        ) -> std::io::Result<()> {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let (_, o_nofollow) = linux_open_dir_nofollow_flags();
            let cloned_dir = self.dir_file.try_clone()?;
            let c_lock_name = std::ffi::CString::new("config.lock").expect("static cstr");
            let c_cfg_name = std::ffi::CString::new("config").expect("static cstr");

            unsafe {
                cmd.pre_exec(move || {
                    let dir_fd = cloned_dir.as_raw_fd();
                    if fchdir(dir_fd) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let lock_fd = openat(
                        dir_fd,
                        c_lock_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    );
                    if lock_fd >= 0 {
                        let _lock_file = std::fs::File::from_raw_fd(lock_fd);
                        return Err(std::io::Error::from_raw_os_error(EEXIST_LINUX));
                    }
                    let lock_err = std::io::Error::last_os_error();
                    if lock_err.raw_os_error() != Some(ENOENT_LINUX) {
                        return Err(lock_err);
                    }
                    let cfg_fd = openat(
                        dir_fd,
                        c_cfg_name.as_ptr(),
                        o_nofollow | O_CLOEXEC_LINUX | O_NONBLOCK_LINUX,
                    );
                    match expected_config_identity {
                        Some(exp_id) => {
                            if cfg_fd < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            let cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                            let meta = cfg_file.metadata()?;
                            if !meta.file_type().is_file()
                                || meta.nlink() != 1
                                || meta.dev() != exp_id.volume_id
                                || meta.ino() != exp_id.file_id_low
                            {
                                return Err(std::io::Error::from_raw_os_error(EXDEV_LINUX));
                            }
                            if let Some(ref exp_bytes) = expected_config_bytes {
                                if meta.len() != exp_bytes.len() as u64 {
                                    return Err(std::io::Error::from_raw_os_error(ESTALE_LINUX));
                                }
                                Self::verify_open_fd_exact_bytes_linux(
                                    cfg_file.as_raw_fd(),
                                    exp_bytes,
                                )?;
                            }
                        }
                        None => {
                            if cfg_fd >= 0 {
                                let _cfg_file = std::fs::File::from_raw_fd(cfg_fd);
                                return Err(std::io::Error::from_raw_os_error(EEXIST_LINUX));
                            }
                            let cfg_err = std::io::Error::last_os_error();
                            if cfg_err.raw_os_error() != Some(ENOENT_LINUX) {
                                return Err(cfg_err);
                            }
                        }
                    }
                    Ok(())
                });
            }
            Ok(())
        }
    }

    /// 以 `openat(AT_FDCWD, ..., O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC)` 原子打开并钉住常规目录描述符
    pub(crate) fn open_pinned_directory_nofollow(
        path: &std::path::Path,
    ) -> std::io::Result<OsPinnedDirectory> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::FromRawFd;

        let (o_directory, o_nofollow) = linux_open_dir_nofollow_flags();
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Path contains NUL byte")
        })?;
        // SAFETY: c_path 为 NUL 结尾有效路径，O_NOFOLLOW|O_DIRECTORY|O_CLOEXEC 原子拒绝符号链接与非目录
        let fd = unsafe {
            openat(
                AT_FDCWD,
                c_path.as_ptr(),
                o_nofollow | o_directory | O_CLOEXEC_LINUX,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ELOOP_LINUX) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Expected a regular non-symlink directory",
                ));
            }
            return Err(err);
        }
        // SAFETY: fd 为 openat 返回的独占有效目录描述符
        let dir_file = unsafe { std::fs::File::from_raw_fd(fd) };
        let fd_meta = dir_file.metadata()?;
        if !fd_meta.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Opened descriptor is not a directory",
            ));
        }
        let fd_id = super::FileIdentity {
            volume_id: fd_meta.dev(),
            file_id_high: 0,
            file_id_low: fd_meta.ino(),
        };
        let meta_after = std::fs::symlink_metadata(path)?;
        if meta_after.file_type().is_symlink()
            || !meta_after.file_type().is_dir()
            || meta_after.dev() != fd_id.volume_id
            || meta_after.ino() != fd_id.file_id_low
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Directory path drifted or became symlink during pinning",
            ));
        }
        Ok(OsPinnedDirectory {
            dir_file,
            path: path.to_path_buf(),
            identity: fd_id,
        })
    }

    /// 通过 Linux 原生 `renameat2(AT_FDCWD, ..., RENAME_NOREPLACE)` 执行原子无覆盖目录交付；
    /// 若内核或底层文件系统不支持原生无覆盖语义，明确返回 `Unsupported` 安全失败（绝不回退 `fs::rename`）
    pub(crate) fn rename_dir_no_replace(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "原子无覆盖目录重命名的源路径与目标路径不能为空",
            ));
        }
        let c_from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "源路径包含非法 NUL 字节")
        })?;
        let c_to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标路径包含非法 NUL 字节",
            )
        })?;
        // SAFETY: c_from 与 c_to 均为 NUL 结尾的有效 C 字符串，RENAME_NOREPLACE 保证原子无覆盖语义
        let rc = unsafe {
            renameat2(
                AT_FDCWD,
                c_from.as_ptr(),
                AT_FDCWD,
                c_to.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            if let Some(parent) = to.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(ENOSYS) | Some(EINVAL) | Some(EOPNOTSUPP)
            ) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "renameat2(RENAME_NOREPLACE) unsupported by kernel or filesystem: {err}"
                    ),
                ));
            }
            Err(err)
        }
    }

    /// 只读探测指定已存在目录所在 Linux 卷/目录是否区分大小写（默认区分大小写，兼容挂载的不区分大小写卷或 casefold 目录）
    pub(crate) fn is_dir_case_sensitive(dir: &std::path::Path) -> bool {
        probe_dir_case_sensitivity_readonly(dir, true)
    }
}

#[cfg(target_os = "linux")]
pub use os_adapter::CurrentOsAdapter as LinuxOsAdapter;

/// 获取当前运行宿主平台标识
pub fn current_platform() -> PlatformTarget {
    os_adapter::CurrentOsAdapter::target()
}

/// 返回指定平台默认的 Git 可执行文件名
pub fn default_git_program(target: PlatformTarget) -> &'static str {
    match target {
        PlatformTarget::Windows => "git.exe",
        PlatformTarget::MacOs | PlatformTarget::Linux => "git",
    }
}

/// 构造带跨平台进程与认证策略的 Git 命令描述
pub fn build_git_command_spec(
    target: PlatformTarget,
    program: Option<&str>,
    args: &[&str],
    cwd: Option<&str>,
    auth_mode: AuthMode,
    path_mode: PathResolutionMode,
) -> CommandSpec {
    let resolved_program = match program {
        Some(custom) => custom.to_string(),
        None => default_git_program(target).to_string(),
    };

    let creation_flags = match target {
        PlatformTarget::Windows => Some(CREATE_NO_WINDOW),
        PlatformTarget::MacOs | PlatformTarget::Linux => None,
    };

    let (suppress_terminal_prompt, env_overrides) = match auth_mode {
        AuthMode::BackgroundNonInteractive => (
            true,
            [
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GCM_INTERACTIVE", "never"),
                ("GIT_ASKPASS", ""),
                ("SSH_ASKPASS", ""),
                ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        ),
        AuthMode::ForegroundInteractive => (false, Vec::new()),
    };

    CommandSpec {
        program: resolved_program,
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        cwd: cwd.map(ToString::to_string),
        policy: ProcessPolicy {
            target,
            auth_mode,
            cancellation: CancellationPolicy::ProcessTree,
            path_mode,
            suppress_terminal_prompt,
            creation_flags,
            env_overrides,
        },
    }
}

/// 使用指定 OS 适配器将 ProcessPolicy 应用到底层命令适配器
pub fn apply_platform_process_flags_with_adapter<A: PlatformOsAdapter, C: ProcessCommandAdapter>(
    cmd: &mut C,
    policy: &ProcessPolicy,
) {
    cmd.record_apply_call();
    for (key, value) in &policy.env_overrides {
        cmd.set_env(key, value);
    }
    A::configure_command(cmd, policy);
}

/// 使用当前宿主 OS 适配器将 ProcessPolicy 应用到底层命令适配器
pub fn apply_platform_process_flags<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
    apply_platform_process_flags_with_adapter::<os_adapter::CurrentOsAdapter, C>(cmd, policy);
}

/// 通过指定 OS 适配器与底层命令适配器组装完整可执行命令
pub fn configure_command_with_adapter<A: PlatformOsAdapter, C: ProcessCommandAdapter>(
    spec: &CommandSpec,
) -> C {
    let mut cmd = C::new_command(&spec.program);
    for arg in &spec.args {
        cmd.push_arg(arg);
    }
    if let Some(cwd) = &spec.cwd {
        cmd.set_cwd(cwd);
    }
    apply_platform_process_flags_with_adapter::<A, C>(&mut cmd, &spec.policy);
    cmd
}

#[cfg(test)]
#[path = "platform/platform_args.rs"]
mod platform_args;
