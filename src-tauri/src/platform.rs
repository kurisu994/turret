//! 跨平台进程策略、命令适配器、无损换行与 OS/Git 路径分离模块

/// Windows 静默创建子进程标志，避免弹出控制台黑框
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[path = "platform/env.rs"]
mod env;
#[path = "platform/filesystem.rs"]
mod filesystem;
#[path = "platform/folder_dialog.rs"]
mod folder_dialog;
#[path = "platform/policy_types.rs"]
mod policy_types;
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
#[path = "platform/trash.rs"]
mod trash;
#[path = "platform/win_replace_state.rs"]
mod win_replace_state;

pub use env::{
    build_std_command, build_std_command_os, env_keys_match_for_target, is_command_env_cleared,
    is_git_env_key, strip_inherited_git_env, strip_unconfigured_inherited_git_env,
    INHERITED_GIT_ENV_VARS,
};
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use filesystem::verify_private_permissions_for_test;
pub use filesystem::{
    apply_and_verify_file_acl, apply_and_verify_file_xattrs, atomic_replace_file,
    atomic_replace_pinned_regular_file, create_dir_reparse_or_symlink_for_test,
    create_file_symlink_for_test, create_private_dir_exclusive, create_private_file_new,
    create_special_nonregular_entry_for_test, create_symlink_entry,
    inspect_regular_file_nofollow, is_dir_case_sensitive,
    is_executable_file, is_git_executable_mode, is_process_alive, is_symlink_or_reparse_point,
    open_pinned_directory_nofollow, open_regular_file_identity_nofollow, path_buf_from_raw_bytes,
    permissions_mode_fingerprint, prepare_process_group, read_file_acl, read_file_xattrs, read_pinned_regular_file_nofollow,
    read_regular_file_nonblocking, read_symlink_xattrs_nofollow, reject_special_non_regular_entry,
    remove_special_nonregular_entry_for_test, rename_dir_no_replace,
    resolve_restored_file_permissions, resolve_trusted_curl_binary, set_executable_permissions,
    set_private_dir_permissions, set_private_file_permissions, split_os_path_bytes,
    symlink_file_identity, terminate_process_tree_step, trusted_curl_path_env,
    verify_nonblocking_special_device_rejection_for_test,
    verify_pinned_regular_file_target_for_write, FileIdentity, PinnedChildEntryInfo,
    PinnedDirectoryHandle, RegularFileNoFollowInfo,
};
#[cfg(test)]
pub(crate) use filesystem::{
    build_windows_private_dacl_sddl, classify_darwin_acl_entry_probe, compute_restored_posix_mode,
    is_windows_find_stream_empty_or_unsupported, verify_windows_private_dacl_sddl,
};
#[cfg(not(platform_branch_harness))]
pub use filesystem::{is_process_group_alive_async, terminate_process_tree_step_async};
#[cfg(test)]
pub use filesystem::set_file_mode;
pub(crate) use filesystem::{
    os_keychain_delete_secret, os_keychain_get_secret, os_keychain_set_secret, NativeKeychainError,
};
pub use folder_dialog::{
    resolve_existing_default_dir, sanitize_dialog_label, FolderDialogOutcome, FolderDialogRequest,
};
pub use policy_types::{
    AuthMode, CancellationPolicy, CommandSpec, EditorLaunchSpec, PathResolutionMode,
    PlatformTarget, ProcessPolicy,
};
pub use process_io::{
    ensure_verified_empty_hooks_dir, verify_empty_hooks_dir_safe, ExclusiveTempDir,
};
#[cfg(test)]
pub(crate) use process_io::VerifiedEmptyHooksCache;
use process_io::PROCESS_TREE_SEQ;
#[cfg(test)]
use process_probe::{
    build_windows_system32_path_checked, build_windows_system32_path_fallback,
    parse_windows_system_root, MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN,
};
pub(crate) use process_termination::unknown_pipe_holder_diagnostic;
pub use process_termination::{
    execute_windows_termination_policy, poll_windows_termination_step,
    start_windows_termination_step, OsCommandSpec, PipeEofMonitor, ProcessSignalOutcome,
    TerminationOutcome, WindowsPollDecision, WindowsSupervisionOps, WindowsSupervisionPolicy,
};
pub use process_tree_handle::ProcessTreeHandle;
#[cfg(not(platform_branch_harness))]
pub(crate) use process_tree_handle::{
    spawn_supervised_async, spawn_supervised_async_with_stderr_pty, SupervisedAsyncChild,
};
pub(crate) use process_tree_handle::{spawn_supervised_std, SupervisedStdChild};
#[cfg(test)]
use process_tree_identity::verify_process_identity_before_signal;
pub(crate) use process_tree_identity::ProcessTreeToken;
pub use process_tree_identity::ReapBoundSnapshot;
use process_tree_identity::{
    next_process_tree_token, ProcessIdentityState, PsTreeRow, PROCESS_TREE_ID_ENV,
    PROCESS_TREE_NONCE_ENV,
};
pub use text_path::{
    format_display_path, normalize_git_path, normalize_os_path, normalize_text,
    normalize_windows_editor_target_path, restore_text, GitRawPath, LineEnding, NormalizedPath,
    NormalizedText,
};
pub use trash::{
    move_path_to_trash, move_path_to_trash_with_target,
    move_pinned_child_to_trash_with_target_and_barrier, TrashMoveDisposition, TrashMoveOutcome,
    TrashTarget,
};
#[allow(unused_imports)]
pub(crate) use trash::{
    evaluate_windows_recycle_receipt, evaluate_windows_recycle_receipt_disposition,
    WindowsRecycleReceipt,
};
#[allow(unused_imports)]
pub(crate) use win_replace_state::{
    classify_win_file_type, classify_windows_replace_failure,
    classify_windows_replace_failure_with_placeholder, execute_windows_post_swap_verification,
    finalize_windows_hunk_replace_after_commit, format_windows_rollback_failure,
    generate_unpredictable_backup_candidates, select_exclusive_backup_slot, WinFileTypeCheck,
    WinPathVerifyOutcome, WinReplaceFailureAction, WIN_FILE_TYPE_DISK, WIN_FILE_TYPE_UNKNOWN,
    WIN_NO_ERROR,
};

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

    /// 为规范化后的目标文件构造无 Shell 外部编辑器启动规格（强制绝对路径与跨平台路径规范化）
    fn build_editor_launch_spec(
        canonical_path: &std::path::Path,
    ) -> Result<EditorLaunchSpec, String> {
        build_editor_launch_spec_for_target(Self::target(), canonical_path)
    }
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
    #![path = "platform/windows"]

    #[cfg(not(platform_branch_harness))]
    mod app_icon;
    #[cfg(not(platform_branch_harness))]
    pub(crate) use app_icon::with_system_icons;
    #[cfg(not(platform_branch_harness))]
    mod folder_dialog;
    #[cfg(not(platform_branch_harness))]
    pub(crate) use folder_dialog::pick_folder_with_tauri_app;

    mod ffi;
    mod file_identity;
    mod filesystem;
    mod keychain;
    mod pinned_dir;
    #[cfg(not(platform_branch_harness))]
    mod process_async;
    mod process_spawn;
    mod process_tree;
    mod termination;
    mod trash;

    use super::{
        apply_windows_os_policy_to, build_editor_launch_spec_for_target, EditorLaunchSpec,
        PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter, ProcessPolicy,
    };

    pub(crate) use file_identity::{
        create_dir_reparse_or_symlink_for_test, create_file_symlink_for_test,
        create_special_nonregular_entry_for_test, create_symlink_entry,
        inspect_regular_file_nofollow, is_symlink_or_reparse_point,
        open_regular_file_identity_nofollow, read_regular_file_nonblocking,
        remove_special_nonregular_entry_for_test, symlink_file_identity,
        verify_nonblocking_special_device_rejection_for_test,
    };
    pub(crate) use filesystem::{
        apply_and_verify_file_acl, apply_and_verify_file_xattrs, atomic_replace_file,
        create_private_dir_exclusive, create_private_file_new, is_dir_case_sensitive,
        is_executable_file, is_git_executable_mode, path_buf_from_raw_bytes,
        permissions_mode_fingerprint, read_file_acl, read_file_xattrs,
        read_symlink_xattrs_nofollow, rename_dir_no_replace, resolve_restored_file_permissions,
        resolve_trusted_curl_binary, set_executable_permissions, set_private_dir_permissions,
        set_private_file_permissions, split_os_path_bytes, trusted_curl_path_env,
    };
    #[cfg(test)]
    pub(crate) use filesystem::{
        is_non_root_user, set_file_mode, validate_trusted_curl_candidate,
        verify_private_permissions_for_test,
    };
    pub(crate) use keychain::{keychain_delete_secret, keychain_get_secret, keychain_set_secret};
    pub(crate) use pinned_dir::{open_pinned_directory_nofollow, OsPinnedDirectory};
    #[cfg(not(platform_branch_harness))]
    pub(crate) use process_async::{
        spawn_supervised_async, spawn_supervised_async_with_stderr_pty, OsSupervisedAsyncChild,
    };
    pub(crate) use process_spawn::{spawn_supervised_std, OsSupervisedStdChild};
    pub(super) use process_tree::sample_reap_bound;
    pub(crate) use process_tree::{
        is_process_alive, prepare_process_group, terminate_process_tree_step, OsProcessTreeState,
    };
    #[cfg(not(platform_branch_harness))]
    pub(crate) use process_tree::{
        is_process_group_alive_async, terminate_process_tree_step_async,
    };
    pub(crate) use trash::{
        local_calendar_timestamp, move_path_to_system_trash,
        move_pinned_child_to_system_trash_with_barrier,
    };

    /// Windows 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Windows
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_windows_os_policy_to(cmd, policy);
        }

        fn build_editor_launch_spec(
            canonical_path: &std::path::Path,
        ) -> Result<EditorLaunchSpec, String> {
            build_editor_launch_spec_for_target(PlatformTarget::Windows, canonical_path)
        }
    }

    pub(crate) fn set_std_creation_flags(cmd: &mut std::process::Command, flags: u32) {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(flags);
    }
}

#[cfg(target_os = "windows")]
pub use os_adapter::CurrentOsAdapter as WindowsOsAdapter;

#[cfg(target_os = "macos")]
pub mod os_adapter {
    #![path = "platform/macos"]

    #[cfg(not(platform_branch_harness))]
    mod app_icon;
    #[cfg(not(platform_branch_harness))]
    pub(crate) use app_icon::with_system_icons;
    #[cfg(not(platform_branch_harness))]
    mod folder_dialog;
    #[cfg(not(platform_branch_harness))]
    pub(crate) use folder_dialog::pick_folder_with_tauri_app;

    mod ffi;
    mod filesystem;
    mod keychain;
    mod pinned_dir;
    mod pinned_dir_unlink;
    mod process_identity;
    mod process_spawn;
    mod process_tree;
    #[cfg(not(platform_branch_harness))]
    mod pty;
    #[cfg(not(platform_branch_harness))]
    #[path = "../pty_consumer.rs"]
    mod pty_consumer;
    #[cfg(not(platform_branch_harness))]
    mod termination_async;
    mod termination_sync;
    mod trash;

    use super::{
        apply_posix_os_policy, build_editor_launch_spec_for_target, EditorLaunchSpec,
        PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter, ProcessPolicy,
    };

    pub(crate) use filesystem::{
        apply_and_verify_file_acl, apply_and_verify_file_xattrs, atomic_replace_file,
        create_dir_reparse_or_symlink_for_test, create_file_symlink_for_test,
        create_private_dir_exclusive, create_private_file_new,
        create_special_nonregular_entry_for_test, create_symlink_entry,
        inspect_regular_file_nofollow, is_dir_case_sensitive, is_executable_file,
        is_git_executable_mode, is_symlink_or_reparse_point, open_regular_file_identity_nofollow,
        path_buf_from_raw_bytes, permissions_mode_fingerprint, read_file_acl, read_file_xattrs,
        read_regular_file_nonblocking, read_symlink_xattrs_nofollow,
        remove_special_nonregular_entry_for_test, rename_dir_no_replace,
        resolve_restored_file_permissions, resolve_trusted_curl_binary, set_executable_permissions,
        set_private_dir_permissions, set_private_file_permissions, split_os_path_bytes,
        symlink_file_identity, trusted_curl_path_env,
        verify_nonblocking_special_device_rejection_for_test,
    };
    #[cfg(test)]
    pub(crate) use filesystem::{
        is_non_root_user, set_file_mode, validate_trusted_curl_candidate,
        verify_private_permissions_for_test,
    };
    pub(crate) use keychain::{keychain_delete_secret, keychain_get_secret, keychain_set_secret};
    pub(crate) use pinned_dir::{open_pinned_directory_nofollow, OsPinnedDirectory};
    pub(super) use process_identity::sample_reap_bound;
    pub(crate) use process_spawn::{
        is_process_alive, prepare_process_group, spawn_supervised_std, terminate_process_tree_step,
        OsSupervisedStdChild,
    };
    #[cfg(not(platform_branch_harness))]
    pub(crate) use process_spawn::{
        is_process_group_alive_async, spawn_supervised_async,
        spawn_supervised_async_with_stderr_pty, terminate_process_tree_step_async,
        OsSupervisedAsyncChild,
    };
    pub(crate) use process_tree::OsProcessTreeState;
    pub(crate) use trash::{
        local_calendar_timestamp, move_path_to_system_trash,
        move_pinned_child_to_system_trash_with_barrier,
    };

    /// macOS 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::MacOs
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }

        fn build_editor_launch_spec(
            canonical_path: &std::path::Path,
        ) -> Result<EditorLaunchSpec, String> {
            build_editor_launch_spec_for_target(PlatformTarget::MacOs, canonical_path)
        }
    }

    pub(crate) fn set_std_creation_flags(_cmd: &mut std::process::Command, _flags: u32) {}
}

#[cfg(target_os = "macos")]
pub use os_adapter::CurrentOsAdapter as MacOsAdapter;

#[cfg(target_os = "linux")]
pub mod os_adapter {
    #![path = "platform/linux"]

    /// Linux 仅用于本地编译检查，沿用 Tauri 默认图标。
    #[cfg(not(platform_branch_harness))]
    pub(crate) fn with_system_icons(
        builder: tauri::Builder<tauri::Wry>,
    ) -> tauri::Builder<tauri::Wry> {
        builder
    }
    #[cfg(not(platform_branch_harness))]
    mod folder_dialog;
    #[cfg(not(platform_branch_harness))]
    pub(crate) use folder_dialog::pick_folder_with_tauri_app;

    mod ffi;
    mod filesystem;
    mod keychain;
    mod pinned_dir;
    mod pinned_dir_unlink;
    mod process_identity;
    mod process_spawn;
    mod process_tree;
    #[cfg(not(platform_branch_harness))]
    mod pty;
    #[cfg(not(platform_branch_harness))]
    #[path = "../pty_consumer.rs"]
    mod pty_consumer;
    #[cfg(not(platform_branch_harness))]
    mod termination_async;
    mod termination_sync;
    mod trash;

    use super::{
        apply_posix_os_policy, build_editor_launch_spec_for_target, EditorLaunchSpec,
        PlatformOsAdapter, PlatformTarget, ProcessCommandAdapter, ProcessPolicy,
    };

    pub(crate) use filesystem::{
        apply_and_verify_file_acl, apply_and_verify_file_xattrs, atomic_replace_file,
        create_dir_reparse_or_symlink_for_test, create_file_symlink_for_test,
        create_private_dir_exclusive, create_private_file_new,
        create_special_nonregular_entry_for_test, create_symlink_entry,
        inspect_regular_file_nofollow, is_dir_case_sensitive, is_executable_file,
        is_git_executable_mode, is_symlink_or_reparse_point, open_regular_file_identity_nofollow,
        path_buf_from_raw_bytes, permissions_mode_fingerprint, read_file_acl, read_file_xattrs,
        read_regular_file_nonblocking, read_symlink_xattrs_nofollow,
        remove_special_nonregular_entry_for_test, rename_dir_no_replace,
        resolve_restored_file_permissions, resolve_trusted_curl_binary, set_executable_permissions,
        set_private_dir_permissions, set_private_file_permissions, split_os_path_bytes,
        symlink_file_identity, trusted_curl_path_env,
        verify_nonblocking_special_device_rejection_for_test,
    };
    #[cfg(test)]
    pub(crate) use filesystem::{
        is_non_root_user, set_file_mode, validate_trusted_curl_candidate,
        verify_private_permissions_for_test,
    };
    pub(crate) use keychain::{keychain_delete_secret, keychain_get_secret, keychain_set_secret};
    pub(crate) use pinned_dir::{open_pinned_directory_nofollow, OsPinnedDirectory};
    pub(super) use process_identity::sample_reap_bound;
    pub(crate) use process_spawn::{
        is_process_alive, prepare_process_group, spawn_supervised_std, terminate_process_tree_step,
        OsSupervisedStdChild,
    };
    #[cfg(not(platform_branch_harness))]
    pub(crate) use process_spawn::{
        is_process_group_alive_async, spawn_supervised_async,
        spawn_supervised_async_with_stderr_pty, terminate_process_tree_step_async,
        OsSupervisedAsyncChild,
    };
    pub(crate) use process_tree::OsProcessTreeState;
    pub(crate) use trash::{
        local_calendar_timestamp, move_path_to_system_trash,
        move_pinned_child_to_system_trash_with_barrier,
    };

    /// Linux 平台系统调用适配器
    pub struct CurrentOsAdapter;

    impl PlatformOsAdapter for CurrentOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Linux
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }

        fn build_editor_launch_spec(
            canonical_path: &std::path::Path,
        ) -> Result<EditorLaunchSpec, String> {
            build_editor_launch_spec_for_target(PlatformTarget::Linux, canonical_path)
        }
    }

    pub(crate) fn set_std_creation_flags(_cmd: &mut std::process::Command, _flags: u32) {}
}

#[cfg(target_os = "linux")]
pub use os_adapter::CurrentOsAdapter as LinuxOsAdapter;

/// Linux 下允许作为外部纯文本编辑器唤起的受控图形文本编辑器白名单：
/// 均支持 `-- <path>` 选项终止符，严禁使用通用 MIME 分发器（`xdg-open` / `gio`）或 Shell 以防 `.desktop` / 脚本执行。
pub const LINUX_SAFE_TEXT_EDITORS: &[&str] = &[
    "gnome-text-editor",
    "gedit",
    "kate",
    "kwrite",
    "mousepad",
    "xed",
    "pluma",
    "geany",
    "leafpad",
    "code",
    "codium",
    "subl",
];

/// 校验 POSIX（macOS / Linux）外部编辑器目标路径为绝对路径且不含 NUL，彻底杜绝 `-` 开头相对路径选项注入
fn validate_posix_absolute_editor_path(
    canonical_path: &std::path::Path,
) -> Result<std::ffi::OsString, String> {
    let bytes = canonical_path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() || bytes[0] != b'/' {
        return Err("外部编辑器目标路径必须为绝对路径，禁止使用相对路径或选项参数".to_string());
    }
    if bytes.contains(&0) {
        return Err("外部编辑器目标路径包含 NUL 字节，已拒绝用外部编辑器打开".to_string());
    }
    Ok(canonical_path.as_os_str().to_os_string())
}

/// 从可选的 `VISUAL`/`EDITOR` 环境变量值中安全提取受控 Linux 纯文本编辑器白名单条目（拒绝带参数、Shell 元字符或非白名单命令）
fn parse_safe_linux_editor_preference(
    raw: &str,
) -> Option<(Option<std::path::PathBuf>, &'static str)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(
                    ch,
                    ';' | '|' | '&' | '$' | '`' | '(' | ')' | '<' | '>' | '\'' | '"' | '\\'
                )
        })
    {
        return None;
    }

    if trimmed.starts_with('/') {
        let candidate_path = std::path::PathBuf::from(trimmed);
        let file_name = candidate_path.file_name()?.to_str()?;
        let matched = LINUX_SAFE_TEXT_EDITORS
            .iter()
            .copied()
            .find(|&allowed| allowed == file_name)?;
        return Some((Some(candidate_path), matched));
    }

    if trimmed.contains('/') {
        return None;
    }

    let matched = LINUX_SAFE_TEXT_EDITORS
        .iter()
        .copied()
        .find(|&allowed| allowed == trimmed)?;
    Some((None, matched))
}

/// 在给定 `PATH` 环境变量中查找指定可执行文件名是否存在且可执行
fn find_executable_in_path_env(path_env: &std::ffi::OsStr, program_name: &str) -> bool {
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program_name);
        if is_executable_file(&candidate) {
            return true;
        }
    }
    false
}

/// 按指定目标平台纯构造外部编辑器无 Shell 启动规格（绝不调用 Shell、通用 MIME `xdg-open` 或执行脚本文件）
pub fn build_editor_launch_spec_for_target(
    target: PlatformTarget,
    canonical_path: &std::path::Path,
) -> Result<EditorLaunchSpec, String> {
    match target {
        PlatformTarget::MacOs => {
            let path_arg = validate_posix_absolute_editor_path(canonical_path)?;
            Ok(EditorLaunchSpec {
                program: "open".to_string(),
                args: vec![
                    std::ffi::OsString::from("-t"),
                    std::ffi::OsString::from("--"),
                    path_arg,
                ],
                wait_for_exit: true,
            })
        }
        PlatformTarget::Windows => {
            let path_arg = normalize_windows_editor_target_path(canonical_path)?;
            Ok(EditorLaunchSpec {
                program: "notepad.exe".to_string(),
                args: vec![path_arg],
                wait_for_exit: false,
            })
        }
        PlatformTarget::Linux => {
            let path_arg = validate_posix_absolute_editor_path(canonical_path)?;
            Ok(EditorLaunchSpec {
                program: LINUX_SAFE_TEXT_EDITORS[0].to_string(),
                args: vec![std::ffi::OsString::from("--"), path_arg],
                wait_for_exit: false,
            })
        }
    }
}

/// 按目标平台与受控 `PATH`/编辑器偏好解析外部编辑器无 Shell 启动规格：
/// - macOS 使用 `open -t -- <canonical_path>`；
/// - Windows 规范化剥离常规 `\\?\` / `\\?\UNC\` 前缀后使用 `notepad.exe <path>`；
/// - Linux 仅在受控图形纯文本编辑器白名单内匹配已安装编辑器并附加 `--` 选项终止符，严禁回退通用 `xdg-open`。
pub fn resolve_editor_launch_spec_for_target(
    target: PlatformTarget,
    canonical_path: &std::path::Path,
    path_env: Option<&std::ffi::OsStr>,
    preferred_editor: Option<&str>,
) -> Result<EditorLaunchSpec, String> {
    if target != PlatformTarget::Linux {
        return build_editor_launch_spec_for_target(target, canonical_path);
    }

    let path_arg = validate_posix_absolute_editor_path(canonical_path)?;

    if let Some(pref_raw) = preferred_editor {
        if let Some((abs_candidate, allowed_name)) = parse_safe_linux_editor_preference(pref_raw) {
            if let Some(abs_path) = abs_candidate {
                if is_executable_file(&abs_path) {
                    return Ok(EditorLaunchSpec {
                        program: abs_path.to_string_lossy().into_owned(),
                        args: vec![std::ffi::OsString::from("--"), path_arg],
                        wait_for_exit: false,
                    });
                }
            } else if path_env.is_some_and(|env| find_executable_in_path_env(env, allowed_name)) {
                return Ok(EditorLaunchSpec {
                    program: allowed_name.to_string(),
                    args: vec![std::ffi::OsString::from("--"), path_arg],
                    wait_for_exit: false,
                });
            }
        }
    }

    if let Some(env) = path_env {
        for &candidate in LINUX_SAFE_TEXT_EDITORS {
            if find_executable_in_path_env(env, candidate) {
                return Ok(EditorLaunchSpec {
                    program: candidate.to_string(),
                    args: vec![std::ffi::OsString::from("--"), path_arg],
                    wait_for_exit: false,
                });
            }
        }
    }

    Ok(EditorLaunchSpec {
        program: LINUX_SAFE_TEXT_EDITORS[0].to_string(),
        args: vec![std::ffi::OsString::from("--"), path_arg],
        wait_for_exit: false,
    })
}

/// 为当前宿主平台构造外部编辑器无 Shell 启动规格
pub fn build_editor_launch_spec(
    canonical_path: &std::path::Path,
) -> Result<EditorLaunchSpec, String> {
    os_adapter::CurrentOsAdapter::build_editor_launch_spec(canonical_path)
}

/// 为当前宿主平台结合受控 `PATH` 解析外部编辑器无 Shell 启动规格
pub fn resolve_editor_launch_spec(
    canonical_path: &std::path::Path,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<EditorLaunchSpec, String> {
    let target = current_platform();
    let preferred = if target == PlatformTarget::Linux {
        std::env::var("VISUAL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
    } else {
        None
    };
    resolve_editor_launch_spec_for_target(target, canonical_path, path_env, preferred.as_deref())
}

/// 基于 `EditorLaunchSpec` 构造应用了当前平台进程策略的无 Shell `std::process::Command`
pub fn build_editor_std_command(spec: &EditorLaunchSpec) -> std::process::Command {
    // 复用统一平台进程策略构造（Windows 自动附带 `CREATE_NO_WINDOW`，前台交互不抑制图形环境）
    let policy = build_git_command_spec(
        current_platform(),
        Some(spec.program.as_str()),
        &[],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::BuiltinFastPaths,
    )
    .policy;
    let os_spec = OsCommandSpec {
        program: std::ffi::OsString::from(&spec.program),
        args: spec.args.clone(),
        cwd: None,
        policy,
    };
    build_std_command_os(&os_spec)
}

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
