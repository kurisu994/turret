//! Windows 非阻塞常规文件读取、符号链接/重解析点检测、非跟随文件句柄探测与测试辅助

use super::super::text_path::strip_windows_verbatim_prefix_for_cmd;
use super::super::win_replace_state::{classify_win_file_type, WinFileTypeCheck};
use super::ffi::{
    os_str_to_wide_nul, ByHandleFileInformation, CreateFileW, GetFileInformationByHandle,
    GetFileType, GetLastError, OwnedWinHandle, SetLastError, WinHandle, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_UNKNOWN, GENERIC_READ, INVALID_HANDLE_VALUE, NO_ERROR, OPEN_EXISTING,
};
use std::os::windows::io::FromRawHandle;

/// 非跟随打开 Windows 常规文件时的结构化错误分类（严格区分不存在、非磁盘/重解析点与真实系统 I/O 错误，P1-R5-06）
pub(super) enum WinRegularFileOpenError {
    NotFound,
    NotRegularOrReparse(String),
    Io(std::io::Error),
}

impl WinRegularFileOpenError {
    pub(super) fn into_io_error(self) -> std::io::Error {
        match self {
            Self::NotFound => {
                std::io::Error::new(std::io::ErrorKind::NotFound, "Target file not found")
            }
            Self::NotRegularOrReparse(msg) => {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, msg)
            }
            Self::Io(err) => err,
        }
    }
}

/// 严格按 Microsoft `GetFileType` 规范核验句柄为磁盘文件，结合 `GetLastError` 将系统查询错误保留为 `Io` 而非误判为非磁盘类型（P1-R5-06）
pub(super) fn ensure_disk_file_handle(handle: WinHandle) -> Result<(), WinRegularFileOpenError> {
    // SAFETY: 清零线程最后错误码后再调用 GetFileType，避免前序成功调用残留错误码造成误判
    unsafe { SetLastError(NO_ERROR) };
    let file_type = unsafe { GetFileType(handle) };
    let last_error = if file_type == FILE_TYPE_UNKNOWN {
        unsafe { GetLastError() }
    } else {
        NO_ERROR
    };
    match classify_win_file_type(file_type, last_error) {
        WinFileTypeCheck::Disk => Ok(()),
        WinFileTypeCheck::QueryIoError(code) => {
            let os_err = std::io::Error::from_raw_os_error(code as i32);
            Err(WinRegularFileOpenError::Io(std::io::Error::other(format!(
                "Win32 GetFileType query failed (os error {code}): {os_err}"
            ))))
        }
        WinFileTypeCheck::NonDisk(ft) => Err(WinRegularFileOpenError::NotRegularOrReparse(
            format!("Refusing non-disk Windows handle (file_type={ft}) when expecting regular file"),
        )),
    }
}

#[allow(dead_code)]
pub(crate) fn read_regular_file_nonblocking(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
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
    ensure_disk_file_handle(file.as_raw_handle()).map_err(WinRegularFileOpenError::into_io_error)?;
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
            r"read_regular_file_nonblocking unexpectedly accepted symlink to \\.\NUL".to_string(),
        );
    }
    if inspect_res.is_ok() {
        return Err(
            r"inspect_regular_file_nofollow unexpectedly accepted symlink to \\.\NUL".to_string(),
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

/// 在 Windows 创建指向文件或目录的符号链接（按原目标是否为目录选择对应 Win32 符号链接类型）
pub(crate) fn create_symlink_entry(
    target: &std::path::Path,
    link: &std::path::Path,
    target_is_dir: bool,
) -> std::io::Result<()> {
    if target_is_dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[allow(dead_code)]
pub(crate) fn create_dir_reparse_or_symlink_for_test(
    target_dir: &std::path::Path,
    link: &std::path::Path,
) -> std::io::Result<()> {
    let template_spec = super::super::build_git_command_spec(
        super::super::PlatformTarget::Windows,
        None,
        &[],
        None,
        super::super::AuthMode::BackgroundNonInteractive,
        super::super::PathResolutionMode::BuiltinFastPaths,
    );
    let os_spec = super::super::OsCommandSpec {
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
    let out = super::super::build_std_command_os(&os_spec).output()?;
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

/// 读取路径自身底层文件/目录身份（不跟随重解析点与符号链接）
pub(crate) fn symlink_file_identity(
    path: &std::path::Path,
) -> std::io::Result<super::super::FileIdentity> {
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
    let file_id_low = (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
    Ok(super::super::FileIdentity {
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

/// 以不跟随任何重解析点的方式内核级打开常规文件句柄并保留精确错误分类（严格区分不存在、非磁盘/重解析点与真实系统 I/O 错误，P1-R5-06）
pub(super) fn open_regular_file_handle_nofollow_classified(
    path: &std::path::Path,
    allow_delete_share: bool,
) -> Result<(super::super::RegularFileNoFollowInfo, std::fs::File), WinRegularFileOpenError> {
    if path.as_os_str().is_empty() {
        return Err(WinRegularFileOpenError::NotRegularOrReparse(
            "Path must not be empty when verifying regular file identity".to_string(),
        ));
    }
    // 打开句柄前先执行非跟随元数据检查，防止打开重解析点、目录或命名管道端点
    {
        use std::os::windows::fs::MetadataExt;
        let pre_meta = std::fs::symlink_metadata(path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                WinRegularFileOpenError::NotFound
            } else {
                WinRegularFileOpenError::Io(err)
            }
        })?;
        if pre_meta.file_type().is_symlink()
            || (pre_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(WinRegularFileOpenError::NotRegularOrReparse(
                "Refusing Windows reparse point when expecting regular file".to_string(),
            ));
        }
        if !pre_meta.file_type().is_file() {
            return Err(WinRegularFileOpenError::NotRegularOrReparse(
                "Refusing non-regular file when expecting regular file".to_string(),
            ));
        }
    }
    let path_wide = os_str_to_wide_nul(path.as_os_str()).map_err(WinRegularFileOpenError::Io)?;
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
        let err = std::io::Error::last_os_error();
        return Err(if err.kind() == std::io::ErrorKind::NotFound {
            WinRegularFileOpenError::NotFound
        } else {
            WinRegularFileOpenError::Io(err)
        });
    }
    let handle = OwnedWinHandle(raw_handle);
    // P1-R5-06：结合 GetLastError 严格区分非磁盘句柄与系统查询 I/O 错误
    ensure_disk_file_handle(handle.raw())?;
    let mut info = ByHandleFileInformation::default();
    // SAFETY: handle 为有效内核文件句柄，info 具备精确 Win32 ABI 布局
    let ok = unsafe { GetFileInformationByHandle(handle.raw(), &mut info) };
    if ok == 0 {
        return Err(WinRegularFileOpenError::Io(std::io::Error::last_os_error()));
    }
    if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(WinRegularFileOpenError::NotRegularOrReparse(
            "Refusing Windows reparse point when expecting regular file".to_string(),
        ));
    }
    if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(WinRegularFileOpenError::NotRegularOrReparse(
            "Refusing directory when expecting regular file".to_string(),
        ));
    }
    let file_id_low = (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
    let file_info = super::super::RegularFileNoFollowInfo {
        identity: super::super::FileIdentity {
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

/// 以不跟随任何重解析点的方式内核级打开常规文件句柄并返回 `(RegularFileNoFollowInfo, File)`：
/// - `allow_delete_share = false`：仅授予 `FILE_SHARE_READ`（不含 `FILE_SHARE_WRITE | FILE_SHARE_DELETE`），用于原子校验并读取字节；
/// - `allow_delete_share = true`：仅授予 `FILE_SHARE_READ | FILE_SHARE_DELETE`（不含 `FILE_SHARE_WRITE`），阻止外部原地修改同时允许 Git 原子替换。
pub(super) fn open_regular_file_handle_nofollow(
    path: &std::path::Path,
    allow_delete_share: bool,
) -> std::io::Result<(super::super::RegularFileNoFollowInfo, std::fs::File)> {
    open_regular_file_handle_nofollow_classified(path, allow_delete_share)
        .map_err(WinRegularFileOpenError::into_io_error)
}

/// 以不跟随任何重解析点的方式内核级打开常规文件句柄并核验文件属性、硬链接数与节点身份（拒绝目录、符号链接与全部重解析点）
pub(crate) fn inspect_regular_file_nofollow(
    path: &std::path::Path,
) -> std::io::Result<super::super::RegularFileNoFollowInfo> {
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
    // P1-R5-06：结合 GetLastError 严格区分系统查询错误与非磁盘设备
    ensure_disk_file_handle(handle.raw()).map_err(WinRegularFileOpenError::into_io_error)?;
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
    let file_id_low = (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
    Ok(super::super::RegularFileNoFollowInfo {
        identity: super::super::FileIdentity {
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
) -> std::io::Result<super::super::FileIdentity> {
    inspect_regular_file_nofollow(path).map(|info| info.identity)
}
