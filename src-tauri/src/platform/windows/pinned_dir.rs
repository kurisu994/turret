//! Windows 钉住目录句柄、非跟随子项校验、受约束删除与子进程 CWD 绑定

use super::ffi::{
    os_str_to_wide_nul, ByHandleFileInformation, CreateFileW, FileBasicInfo, FileDispositionInfo,
    GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW, OwnedWinHandle,
    SetFileInformationByHandle, WinHandle, DELETE_ACCESS, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO_CLASS, FILE_DISPOSITION_INFO_CLASS,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_DISK, FILE_WRITE_ATTRIBUTES, GENERIC_READ, INVALID_HANDLE_VALUE, OPEN_EXISTING,
    VOLUME_NAME_DOS,
};
use super::file_identity::{
    inspect_regular_file_nofollow, is_symlink_or_reparse_point, open_regular_file_handle_nofollow,
    symlink_file_identity,
};
use std::os::windows::io::FromRawHandle;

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
) -> std::io::Result<(OwnedWinHandle, super::super::FileIdentity)> {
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
    let file_id_low = (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
    Ok((
        handle,
        super::super::FileIdentity {
            volume_id: u64::from(info.dw_volume_serial_number),
            file_id_high: 0,
            file_id_low,
        },
    ))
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
    identity: super::super::FileIdentity,
}

impl OsPinnedDirectory {
    pub(crate) fn identity(&self) -> super::super::FileIdentity {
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
    ) -> std::io::Result<Option<super::super::PinnedChildEntryInfo>> {
        self.verify_pinned_handle_unchanged()?;
        let child_path = self.path.join(name);
        let meta = match std::fs::symlink_metadata(&child_path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if is_symlink_or_reparse_point(&child_path)? {
            return Ok(Some(super::super::PinnedChildEntryInfo::SymlinkOrReparse));
        }
        if !meta.file_type().is_file() {
            return Ok(Some(super::super::PinnedChildEntryInfo::OtherFileType));
        }
        let info = inspect_regular_file_nofollow(&child_path)?;
        Ok(Some(super::super::PinnedChildEntryInfo::RegularFile(info)))
    }

    pub(crate) fn open_child_regular_file_nofollow(
        &self,
        name: &str,
        allow_delete_share: bool,
    ) -> std::io::Result<Option<(super::super::RegularFileNoFollowInfo, std::fs::File)>> {
        self.open_child_regular_file_nofollow_os(std::ffi::OsStr::new(name), allow_delete_share)
    }

    pub(crate) fn open_child_regular_file_nofollow_os(
        &self,
        name: &std::ffi::OsStr,
        allow_delete_share: bool,
    ) -> std::io::Result<Option<(super::super::RegularFileNoFollowInfo, std::fs::File)>> {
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
        expected_identity: super::super::FileIdentity,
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
            let actual = super::super::FileIdentity {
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
            if target_bytes.len() as u64 != expected_len || !verify_symlink_target(target_bytes) {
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
        let actual = super::super::FileIdentity {
            volume_id: u64::from(info.dw_volume_serial_number),
            file_id_high: 0,
            file_id_low: (u64::from(info.n_file_index_high) << 32)
                | u64::from(info.n_file_index_low),
        };
        let actual_len = (u64::from(info.n_file_size_high) << 32) | u64::from(info.n_file_size_low);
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
        expected_identity: super::super::FileIdentity,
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
        let actual = super::super::FileIdentity {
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

    pub(crate) fn bind_command_cwd(&self, cmd: &mut std::process::Command) -> std::io::Result<()> {
        self.verify_pinned_handle_unchanged()?;
        cmd.current_dir(&self.path);
        Ok(())
    }

    pub(crate) fn bind_strict_identity_command_cwd(
        &self,
        cmd: &mut std::process::Command,
        expected_ancestors_and_dir: &[(std::path::PathBuf, super::super::FileIdentity)],
        expected_config_identity: Option<super::super::FileIdentity>,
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
        expected_config_identity: Option<super::super::FileIdentity>,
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
        expected_config_identity: Option<super::super::FileIdentity>,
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
