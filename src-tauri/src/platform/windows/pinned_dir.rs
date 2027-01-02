//! Windows 钉住目录句柄、非跟随子项校验、受约束删除与子进程 CWD 绑定

use super::super::win_replace_state::{
    classify_windows_replace_failure_with_placeholder, execute_windows_post_swap_verification,
    finalize_windows_hunk_replace_after_commit, generate_unpredictable_backup_candidates,
    select_exclusive_backup_slot, WinPathVerifyOutcome, WinReplaceFailureAction,
};
use super::ffi::{
    os_str_to_wide_nul, query_final_path_by_handle_wide, verify_windows_handle_private_dacl,
    ByHandleFileInformation, CreateFileW, FileBasicInfo, FileDispositionInfo,
    GetFileInformationByHandle, MoveFileExW, OwnedPrivateWindowsSecurityDescriptor, OwnedWinHandle,
    ReplaceFileW, SetFileInformationByHandle, WinHandle, CREATE_NEW, DELETE_ACCESS,
    ERROR_ACCESS_DENIED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO_CLASS, FILE_DISPOSITION_INFO_CLASS,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, OPEN_EXISTING,
    READ_CONTROL, REPLACEFILE_WRITE_THROUGH,
};
use super::file_identity::{
    ensure_disk_file_handle, inspect_regular_file_nofollow, is_symlink_or_reparse_point,
    open_regular_file_handle_nofollow, open_regular_file_handle_nofollow_classified,
    symlink_file_identity, WinRegularFileOpenError,
};
use std::os::windows::io::FromRawHandle;

/// 仅当已核验句柄为单硬链接常规文件且具有 `FILE_ATTRIBUTE_READONLY` 时，直接通过该句柄清除只读属性（绝不修改原文件或多硬链接共享节点，P2-R5-04）
fn clear_readonly_if_single_link_handle(
    handle: WinHandle,
    file_attributes: u32,
    nlink: u64,
) -> std::io::Result<()> {
    if (file_attributes & FILE_ATTRIBUTE_READONLY) == 0 {
        return Ok(());
    }
    if nlink != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to clear readonly attribute on multi-hardlinked Windows file",
        ));
    }
    let cleared = file_attributes & !FILE_ATTRIBUTE_READONLY;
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
            handle,
            FILE_BASIC_INFO_CLASS,
            std::ptr::from_ref(&basic).cast::<std::ffi::c_void>(),
            std::mem::size_of::<FileBasicInfo>() as u32,
        )
    };
    if ok_attr == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// 通过 Win32 `GetFinalPathNameByHandleW` 直接向内核反查已打开句柄当前对应的最终规范路径（UTF-16 单元序列）
fn query_final_path_by_handle(handle: WinHandle) -> std::io::Result<Vec<u16>> {
    query_final_path_by_handle_wide(handle)
}

/// 以不跟随重解析点且不含 `FILE_SHARE_DELETE` 的方式打开单个目录句柄并核验其为真实非重解析点目录
fn open_single_pinned_dir_handle_nofollow(
    path: &std::path::Path,
) -> std::io::Result<(OwnedWinHandle, super::super::FileIdentity)> {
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

    /// 核验内核目录句柄路径与身份未漂移且非重解析点后设置目录权限并读回核验（R2-07）
    pub(crate) fn set_permissions_verified(
        &self,
        perms: &std::fs::Permissions,
        expected_mode: u32,
    ) -> std::io::Result<()> {
        self.verify_pinned_handle_unchanged()?;
        if is_symlink_or_reparse_point(&self.path)? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标目录已被替换为符号链接或重解析点，已拒绝设置权限",
            ));
        }
        std::fs::set_permissions(&self.path, perms.clone())?;
        self.verify_pinned_handle_unchanged()?;
        let meta = std::fs::symlink_metadata(&self.path)?;
        let actual_mode = super::filesystem::permissions_mode_fingerprint(&meta.permissions());
        if actual_mode != expected_mode {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "已钉住目录权限读回校验不一致（预期 {:04o}，实际 {:04o}）",
                    expected_mode, actual_mode
                ),
            ));
        }
        Ok(())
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
        ensure_disk_file_handle(handle.raw()).map_err(WinRegularFileOpenError::into_io_error)?;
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

    /// 在已钉住 Windows 目录内以 `CREATE_NEW` 非跟随零共享与仅当前用户 Protected DACL 独占创建常规临时文件，
    /// 携带 `DELETE_ACCESS` 在创建后至身份交付前的任意失败时经句柄直删空文件并保留准确诊断（P1-07 / P2-N02 / P1-R7-06 / P2-R7-03）
    pub(crate) fn create_child_file_exclusive_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<(super::super::RegularFileNoFollowInfo, std::fs::File)> {
        self.create_child_file_exclusive_nofollow_with_probe(name, |file| file.metadata())
    }

    pub(crate) fn create_child_file_exclusive_nofollow_with_probe<FMeta>(
        &self,
        name: &str,
        probe_metadata: FMeta,
    ) -> std::io::Result<(super::super::RegularFileNoFollowInfo, std::fs::File)>
    where
        FMeta: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
    {
        use std::os::windows::io::AsRawHandle;

        self.verify_pinned_handle_unchanged()?;
        let private_sd = OwnedPrivateWindowsSecurityDescriptor::for_current_user(false)?;
        let sa = private_sd.security_attributes();
        let child_path = self.path.join(name);
        let child_wide = os_str_to_wide_nul(child_path.as_os_str())?;
        // SAFETY: CREATE_NEW + 零共享 + Protected DACL + DELETE_ACCESS + READ_CONTROL + FILE_FLAG_OPEN_REPARSE_POINT
        let raw_handle = unsafe {
            CreateFileW(
                child_wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE | DELETE_ACCESS | FILE_WRITE_ATTRIBUTES | READ_CONTROL,
                0,
                &sa,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = OwnedWinHandle(raw_handle);
        // SAFETY: 移交唯一所有权至 std::fs::File，若后续任一步失败立即通过该独占句柄标记删除空临时文件（P2-R7-03）
        let file = unsafe { std::fs::File::from_raw_handle(handle.into_raw()) };

        let finalize_res: std::io::Result<super::super::RegularFileNoFollowInfo> = (|| {
            // P1-R7-06：在写入第一字节前严格核验 Protected DACL 已生效且未继承共享目录 ACL
            verify_windows_handle_private_dacl(file.as_raw_handle(), private_sd.user_sid())?;
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY))
                != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Created Windows temporary file is unexpectedly reparse point or directory",
                ));
            }
            let _meta = probe_metadata(&file)?;
            Ok(super::super::RegularFileNoFollowInfo {
                identity: super::super::FileIdentity {
                    volume_id: u64::from(info.dw_volume_serial_number),
                    file_id_high: 0,
                    file_id_low: (u64::from(info.n_file_index_high) << 32)
                        | u64::from(info.n_file_index_low),
                },
                nlink: u64::from(info.n_number_of_links),
                readonly: (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0,
            })
        })();

        match finalize_res {
            Ok(reg_info) => Ok((reg_info, file)),
            Err(primary_err) => {
                // P2-R7-03：通过独占句柄直接标记删除空临时文件，避免留下空残留
                let disp = FileDispositionInfo { delete_file: 1 };
                let ok_del = unsafe {
                    SetFileInformationByHandle(
                        file.as_raw_handle(),
                        FILE_DISPOSITION_INFO_CLASS,
                        std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                        std::mem::size_of::<FileDispositionInfo>() as u32,
                    )
                };
                let clean_err = if ok_del == 0 {
                    Some(std::io::Error::last_os_error())
                } else {
                    None
                };
                drop(file);
                match clean_err {
                    None => Err(primary_err),
                    Some(ce) => Err(std::io::Error::new(
                        primary_err.kind(),
                        format!(
                            "{primary_err}（同时清理新建空临时文件 '{}' 失败，残留路径已保留: {ce}）",
                            child_path.display()
                        ),
                    )),
                }
            }
        }
    }

    /// 校验已打开 Windows 常规文件句柄的身份、单硬链接状态与完整字节内容（严格返回底层 I/O 错误，不把 `GetFileInformationByHandle` 失败误转为内容不匹配，P0-N03 / P1-R4-07）
    fn verify_win_file_handle_exact_bytes(
        file: &mut std::fs::File,
        expected_identity: super::super::FileIdentity,
        expected_bytes: &[u8],
    ) -> std::io::Result<bool> {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::windows::io::AsRawHandle;

        let mut info = ByHandleFileInformation::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))
            != 0
        {
            return Ok(false);
        }
        let actual = super::super::FileIdentity {
            volume_id: u64::from(info.dw_volume_serial_number),
            file_id_high: 0,
            file_id_low: (u64::from(info.n_file_index_high) << 32)
                | u64::from(info.n_file_index_low),
        };
        let actual_len = (u64::from(info.n_file_size_high) << 32) | u64::from(info.n_file_size_low);
        if actual != expected_identity
            || u64::from(info.n_number_of_links) != 1
            || actual_len != expected_bytes.len() as u64
        {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(0))?;
        let mut buf = Vec::with_capacity(expected_bytes.len());
        file.read_to_end(&mut buf)?;
        Ok(buf.as_slice() == expected_bytes)
    }

    /// 接管已打开的零共享 Windows 临时文件句柄并直接通过该句柄标记删除，确认归属本操作单硬链接节点时先清除继承的只读属性，绝不残留临时文件且绝不更改原文件（P2-N02 / P2-R5-04）
    pub(crate) fn dispose_open_child_file_handle(
        &self,
        name: &str,
        expected_identity: super::super::FileIdentity,
        file: std::fs::File,
    ) -> std::io::Result<bool> {
        use std::os::windows::io::AsRawHandle;

        let mut info = ByHandleFileInformation::default();
        let identity_ok = if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) }
            != 0
        {
            let non_special = (info.dw_file_attributes
                & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))
                == 0;
            let actual = super::super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(info.n_file_index_high) << 32)
                    | u64::from(info.n_file_index_low),
            };
            non_special && actual == expected_identity
        } else {
            false
        };
        if identity_ok {
            // P2-R5-04：仅对确认身份匹配且单硬链接的本次临时节点清除继承的只读属性
            if (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0 {
                let _ = clear_readonly_if_single_link_handle(
                    file.as_raw_handle(),
                    info.dw_file_attributes,
                    u64::from(info.n_number_of_links),
                );
            }
            let disp = FileDispositionInfo { delete_file: 1 };
            let ok = unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FILE_DISPOSITION_INFO_CLASS,
                    std::ptr::from_ref(&disp).cast::<std::ffi::c_void>(),
                    std::mem::size_of::<FileDispositionInfo>() as u32,
                )
            };
            drop(file);
            if ok != 0 {
                return Ok(true);
            }
            return self.unlink_child_if_identity_matches(name, expected_identity);
        }
        drop(file);
        self.unlink_child_if_identity_matches(name, expected_identity)
    }

    /// 分配不可预测随机名且通过 `CREATE_NEW` 独占验证归属的备份槽位（纯 `std` OS 随机源，独立平台 harness 零外部依赖且绝不复用 PID 撞名覆盖已有文件，P0-R5-03 / P1-R6-04）
    fn allocate_exclusive_backup_slot(
        &self,
        prefix: &str,
    ) -> std::io::Result<(String, std::path::PathBuf, super::super::FileIdentity)> {
        let candidates = generate_unpredictable_backup_candidates(prefix, 8);
        let (backup_name, (info, file)) = select_exclusive_backup_slot(candidates, |cand| {
            self.create_child_file_exclusive_nofollow(cand)
        })?;
        drop(file);
        let backup_path = self.path.join(&backup_name);
        Ok((backup_name, backup_path, info.identity))
    }

    /// 严格区分目标路径“不存在 / 身份匹配 / 身份或类型不匹配 / 查询 I/O 错误”（保留 `GetFileType` 系统错误为 `IoError`，P1-R4-07 / P1-R5-06）
    fn probe_win_path_identity(
        path: &std::path::Path,
        expected_identity: super::super::FileIdentity,
    ) -> WinPathVerifyOutcome {
        match open_regular_file_handle_nofollow_classified(path, false) {
            Ok((info, _file)) => {
                if info.identity == expected_identity {
                    WinPathVerifyOutcome::Matched
                } else {
                    WinPathVerifyOutcome::PresentMismatch
                }
            }
            Err(WinRegularFileOpenError::NotFound) => WinPathVerifyOutcome::NotFound,
            Err(WinRegularFileOpenError::NotRegularOrReparse(_)) => {
                WinPathVerifyOutcome::PresentMismatch
            }
            Err(WinRegularFileOpenError::Io(err)) => WinPathVerifyOutcome::IoError(err.to_string()),
        }
    }

    /// 校验已打开 Windows 常规文件路径的身份、单硬链接与完整字节（保留 `GetFileType` 查询失败为 `Err(io_err)`，避免触发错误反向回滚，P1-R3-03 / P1-R5-06）
    fn verify_win_path_exact_bytes(
        path: &std::path::Path,
        expected_identity: super::super::FileIdentity,
        expected_bytes: &[u8],
    ) -> std::io::Result<bool> {
        match open_regular_file_handle_nofollow_classified(path, false) {
            Ok((info, mut file)) => {
                if info.identity != expected_identity || info.nlink != 1 {
                    return Ok(false);
                }
                Self::verify_win_file_handle_exact_bytes(
                    &mut file,
                    expected_identity,
                    expected_bytes,
                )
            }
            Err(
                WinRegularFileOpenError::NotFound | WinRegularFileOpenError::NotRegularOrReparse(_),
            ) => Ok(false),
            Err(WinRegularFileOpenError::Io(err)) => Err(err),
        }
    }

    /// 锚定已钉住目录核验临时文件与原目标身份后，经 `ReplaceFileW`（带独占随机备份槽位）原子替换已有常规目标文件，
    /// 保留原目标 ACL/创建时间/附属数据且不将整文件读入内存（P0-R5-02 / P0-R5-03）
    pub(crate) fn replace_existing_child_with_verified_temp_nofollow(
        &self,
        tmp_name: &str,
        tmp_identity: super::super::FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
        expected_target_identity: super::super::FileIdentity,
    ) -> std::io::Result<()> {
        self.replace_existing_child_with_verified_temp_nofollow_with_probes(
            tmp_name,
            tmp_identity,
            tmp_file,
            target_name,
            expected_target_identity,
            |f| f.metadata(),
            |f| f.metadata(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replace_existing_child_with_verified_temp_nofollow_with_probes<FTmp, FTarget>(
        &self,
        tmp_name: &str,
        tmp_identity: super::super::FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
        expected_target_identity: super::super::FileIdentity,
        probe_tmp_meta: FTmp,
        probe_target_meta: FTarget,
    ) -> std::io::Result<()>
    where
        FTmp: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
        FTarget: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
    {
        use std::os::windows::io::AsRawHandle;

        struct ReplaceTempGuard<'a> {
            dir: &'a OsPinnedDirectory,
            tmp_name: &'a str,
            tmp_identity: super::super::FileIdentity,
            tmp_file: Option<std::fs::File>,
            armed: bool,
        }
        impl Drop for ReplaceTempGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let _ = if let Some(file) = self.tmp_file.take() {
                    self.dir
                        .dispose_open_child_file_handle(self.tmp_name, self.tmp_identity, file)
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
            }
        }

        struct PlaceholderGuard<'a> {
            dir: &'a OsPinnedDirectory,
            name: String,
            identity: super::super::FileIdentity,
            armed: bool,
        }
        impl Drop for PlaceholderGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let _ = self
                        .dir
                        .unlink_child_if_identity_matches(&self.name, self.identity);
                }
            }
        }

        let mut tmp_guard = ReplaceTempGuard {
            dir: self,
            tmp_name,
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        };

        self.verify_pinned_handle_unchanged()?;
        {
            let f = tmp_guard.tmp_file.as_ref().expect("tmp_file armed");
            let _ = probe_tmp_meta(f)?;
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes
                & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))
                != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "TEMP_FILE_TAMPERED: 待发布临时文件类型异常，已中止替换并保留原文件",
                ));
            }
            let actual = super::super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(info.n_file_index_high) << 32)
                    | u64::from(info.n_file_index_low),
            };
            if actual != tmp_identity || u64::from(info.n_number_of_links) != 1 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "TEMP_FILE_TAMPERED: 待发布临时文件身份在替换前漂移，已中止替换并保留原文件",
                ));
            }
        }

        let tmp_path = self.path.join(tmp_name);
        let target_path = self.path.join(target_name);
        match open_regular_file_handle_nofollow_classified(&target_path, false) {
            Ok((info, target_file)) => {
                let _ = probe_target_meta(&target_file)?;
                if info.identity != expected_target_identity {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "TARGET_CONCURRENTLY_MODIFIED: 目标文件在替换前发生变更或消失，已中止替换并保留原文件",
                    ));
                }
            }
            Err(WinRegularFileOpenError::Io(err)) => {
                return Err(std::io::Error::other(format!(
                    "核验目标文件 '{}' 身份发生 I/O 错误，已中止替换并保留原文件: {err}",
                    target_path.display()
                )));
            }
            Err(
                WinRegularFileOpenError::NotFound
                | WinRegularFileOpenError::NotRegularOrReparse(_),
            ) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "TARGET_CONCURRENTLY_MODIFIED: 目标文件在替换前发生变更或消失，已中止替换并保留原文件",
                ));
            }
        }

        let (backup_name, backup_path, placeholder_id) =
            self.allocate_exclusive_backup_slot("hunk-bak")?;
        let mut placeholder_guard = PlaceholderGuard {
            dir: self,
            name: backup_name.clone(),
            identity: placeholder_id,
            armed: true,
        };

        let tmp_wide = os_str_to_wide_nul(tmp_path.as_os_str())?;
        let target_wide = os_str_to_wide_nul(target_path.as_os_str())?;
        let backup_wide = os_str_to_wide_nul(backup_path.as_os_str())?;

        // 释放独占写句柄供 ReplaceFileW 原子替换（tmp_guard 保持 armed 以便失败时清理）
        let _ = tmp_guard.tmp_file.take();

        let ok = unsafe {
            ReplaceFileW(
                target_wide.as_ptr(),
                tmp_wide.as_ptr(),
                backup_wide.as_ptr(),
                REPLACEFILE_WRITE_THROUGH,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let target_probe = Self::probe_win_path_identity(&target_path, expected_target_identity);
            let backup_probe = Self::probe_win_path_identity(&backup_path, expected_target_identity);
            let backup_is_placeholder = matches!(
                Self::probe_win_path_identity(&backup_path, placeholder_id),
                WinPathVerifyOutcome::Matched
            );
            let tmp_probe = Self::probe_win_path_identity(&tmp_path, tmp_identity);
            match classify_windows_replace_failure_with_placeholder(
                &err,
                &target_path,
                &backup_path,
                &tmp_path,
                &target_probe,
                &backup_probe,
                backup_is_placeholder,
                &tmp_probe,
            ) {
                WinReplaceFailureAction::SafeBeforeSwapCleanup => return Err(err),
                WinReplaceFailureAction::PreserveAllPartialFailure(partial_err) => {
                    placeholder_guard.armed = false;
                    tmp_guard.armed = false;
                    return Err(partial_err);
                }
            }
        }

        placeholder_guard.armed = false;
        tmp_guard.armed = false;

        // P1-R6-05：先在保留旧备份的前提下确认最终替换状态，确认后再清理旧备份；
        // 清理备份后绝不再用目录诊断错误覆盖成功状态，避免误报“原文件或备份仍保留”。
        finalize_windows_hunk_replace_after_commit(
            &target_path,
            &backup_path,
            || {
                self.verify_pinned_handle_unchanged()?;
                match Self::probe_win_path_identity(&target_path, tmp_identity) {
                    WinPathVerifyOutcome::Matched => Ok(()),
                    WinPathVerifyOutcome::IoError(msg) => Err(std::io::Error::other(msg)),
                    WinPathVerifyOutcome::NotFound | WinPathVerifyOutcome::PresentMismatch => {
                        Err(std::io::Error::other(
                            "替换后目标路径未匹配本次写入的新文件节点身份",
                        ))
                    }
                }
            },
            || {
                self.unlink_child_if_identity_matches(&backup_name, expected_target_identity)
                    .map(|_| ())
            },
        )
    }

    /// 锚定已钉住目录核验临时文件身份与单硬链接后，经 `MoveFileExW(..., 0)` 原子禁止覆盖发布为新目标文件（用于已删除文本文件反向创建，P1-R6-03）
    pub(crate) fn publish_new_child_from_verified_temp_no_replace_nofollow(
        &self,
        tmp_name: &str,
        tmp_identity: super::super::FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
    ) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;

        struct PublishNewTempGuard<'a> {
            dir: &'a OsPinnedDirectory,
            tmp_name: &'a str,
            tmp_identity: super::super::FileIdentity,
            tmp_file: Option<std::fs::File>,
            armed: bool,
        }
        impl Drop for PublishNewTempGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let _ = if let Some(file) = self.tmp_file.take() {
                    self.dir
                        .dispose_open_child_file_handle(self.tmp_name, self.tmp_identity, file)
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
            }
        }

        let mut tmp_guard = PublishNewTempGuard {
            dir: self,
            tmp_name,
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        };

        self.verify_pinned_handle_unchanged()?;
        {
            let f = tmp_guard.tmp_file.as_ref().expect("tmp_file armed");
            let mut info = ByHandleFileInformation::default();
            if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if (info.dw_file_attributes
                & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))
                != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "TEMP_FILE_TAMPERED: 待发布临时文件类型异常，已中止禁止覆盖发布",
                ));
            }
            let actual = super::super::FileIdentity {
                volume_id: u64::from(info.dw_volume_serial_number),
                file_id_high: 0,
                file_id_low: (u64::from(info.n_file_index_high) << 32)
                    | u64::from(info.n_file_index_low),
            };
            if actual != tmp_identity || u64::from(info.n_number_of_links) != 1 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "TEMP_FILE_TAMPERED: 待发布临时文件身份在禁止覆盖发布前漂移，已中止发布",
                ));
            }
        }

        let tmp_path = self.path.join(tmp_name);
        let target_path = self.path.join(target_name);
        let tmp_wide = os_str_to_wide_nul(tmp_path.as_os_str())?;
        let target_wide = os_str_to_wide_nul(target_path.as_os_str())?;

        // 释放独占句柄供 MoveFileExW 移动（守卫保持 armed，若移动失败自动清理临时文件）
        let _ = tmp_guard.tmp_file.take();
        let ok = unsafe { MoveFileExW(tmp_wide.as_ptr(), target_wide.as_ptr(), 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::AlreadyExists
                || (err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                    && std::fs::symlink_metadata(&target_path).is_ok())
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "TARGET_CONCURRENTLY_CREATED: 目标路径已存在，禁止覆盖发布并已保留现有文件",
                ));
            }
            return Err(err);
        }
        tmp_guard.armed = false;
        if let Err(post_err) = self.verify_pinned_handle_unchanged() {
            eprintln!(
                "[turret][pinned-dir] Windows 禁止覆盖发布已生效，提交后目录状态核验异常（忽略以如实汇报成功）: {post_err}"
            );
        }
        Ok(())
    }

    /// 在已钉住 Windows 目录内校验身份与完整字节后执行保护旧内容的原子提交（P0-06 / P1-R3-03 / P1-R3-04 / P2-R3-03）：
    /// - 入口即以 RAII 清理守卫托管 `tmp_file`，确保提交前全部 `?` 与失败路径均无临时文件残留；
    /// - `ReplaceFileW` 部分失败（备份已生成）时绝不删除备份或临时文件，如实报告恢复位置；
    /// - 交换后核验区分 I/O 错误与内容变化：目标已变动时不覆盖，反向替换严格校验返回值并报告恢复路径，禁止声称已恢复。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_verified_temp_child_cas_with_barrier<FBeforeCommit>(
        &self,
        tmp_name: &str,
        tmp_identity: super::super::FileIdentity,
        tmp_file: std::fs::File,
        expected_new_bytes: &[u8],
        target_name: &str,
        expected_old_target: Option<(super::super::FileIdentity, &[u8])>,
        before_atomic_commit: FBeforeCommit,
    ) -> std::io::Result<()>
    where
        FBeforeCommit: FnOnce() -> std::io::Result<()>,
    {
        /// 接收方全生命周期临时文件清理守卫（P2-R3-03）
        struct CommitTempFileGuard<'a> {
            dir: &'a OsPinnedDirectory,
            tmp_name: &'a str,
            tmp_identity: super::super::FileIdentity,
            tmp_file: Option<std::fs::File>,
            armed: bool,
        }

        impl<'a> CommitTempFileGuard<'a> {
            fn file_mut(&mut self) -> &mut std::fs::File {
                self.tmp_file.as_mut().expect("tmp_file present while armed")
            }

            fn release_handle_keep_cleanup(&mut self) {
                let _ = self.tmp_file.take();
            }

            fn disarm(&mut self) {
                self.armed = false;
                let _ = self.tmp_file.take();
            }
        }

        impl Drop for CommitTempFileGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let cleanup_res = if let Some(file) = self.tmp_file.take() {
                    self.dir
                        .dispose_open_child_file_handle(self.tmp_name, self.tmp_identity, file)
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
                if let Err(err) = cleanup_res {
                    eprintln!(
                        "[turret][pinned-dir] Windows 提交前中止后清理临时文件 '{}' 失败（残留路径保留）: {err}",
                        self.dir.path.join(self.tmp_name).display()
                    );
                }
            }
        }

        let mut tmp_guard = CommitTempFileGuard {
            dir: self,
            tmp_name,
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        };

        self.verify_pinned_handle_unchanged()?;
        before_atomic_commit()?;

        if !Self::verify_win_file_handle_exact_bytes(
            tmp_guard.file_mut(),
            tmp_identity,
            expected_new_bytes,
        )? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TEMP_FILE_TAMPERED: 临时文件在发布前被篡改或身份发生漂移，已拒绝发布",
            ));
        }

        let tmp_path = self.path.join(tmp_name);
        let target_path = self.path.join(target_name);
        let tmp_wide = os_str_to_wide_nul(tmp_path.as_os_str())?;
        let target_wide = os_str_to_wide_nul(target_path.as_os_str())?;

        // 释放独占写入句柄（守卫保持 armed，后续任意错误仍会按身份清理临时文件），再在分支体内复核临时文件字节（修复 P1-R3-03 E0596）
        tmp_guard.release_handle_keep_cleanup();
        let reopened_valid =
            Self::verify_win_path_exact_bytes(&tmp_path, tmp_identity, expected_new_bytes)?;
        if !reopened_valid {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TEMP_FILE_TAMPERED: 临时文件在发布前被篡改或替换，已拒绝发布",
            ));
        }

        match expected_old_target {
            None => {
                // 原文件不存在：MoveFileExW(flags=0) 绝不覆盖并发新建的 .gitignore
                let ok = unsafe { MoveFileExW(tmp_wide.as_ptr(), target_wide.as_ptr(), 0) };
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        || (err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                            && std::fs::symlink_metadata(&target_path).is_ok())
                    {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            "TARGET_CONCURRENTLY_CREATED: 目标文件在写入期间被并发新建，已中止发布以避免覆盖",
                        ));
                    }
                    return Err(err);
                }
                tmp_guard.disarm();
                // P1-R6-05：MoveFileExW 已完成原子交付，提交后目录复核仅记诊断日志，绝不将已生效的创建误报为失败
                if let Err(post_err) = self.verify_pinned_handle_unchanged() {
                    eprintln!(
                        "[turret][pinned-dir] Windows 新建 .gitignore 已原子生效，提交后目录诊断失败: {post_err}"
                    );
                }
                Ok(())
            }
            Some((old_id, old_bytes)) => {
                /// 保护主替换前预占的 0 字节独占备份槽位，若尚未进入交换即提前失败自动清理
                struct BackupPlaceholderGuard<'a> {
                    dir: &'a OsPinnedDirectory,
                    name: String,
                    identity: super::super::FileIdentity,
                    armed: bool,
                }
                impl Drop for BackupPlaceholderGuard<'_> {
                    fn drop(&mut self) {
                        if self.armed {
                            let _ = self
                                .dir
                                .unlink_child_if_identity_matches(&self.name, self.identity);
                        }
                    }
                }

                // P0-R5-03：使用不可预测随机名 + CREATE_NEW 独占槽位分配主备份路径，绝不覆盖工作区已有同名文件
                let (backup_name, backup_path, placeholder_id) =
                    self.allocate_exclusive_backup_slot("gitignore-bak")?;
                let mut placeholder_guard = BackupPlaceholderGuard {
                    dir: self,
                    name: backup_name.clone(),
                    identity: placeholder_id,
                    armed: true,
                };
                let backup_wide = os_str_to_wide_nul(backup_path.as_os_str())?;

                // 使用 Win32 ReplaceFileW 将旧目标保留至独占备份槽位，并原子发布新临时文件
                let ok = unsafe {
                    ReplaceFileW(
                        target_wide.as_ptr(),
                        tmp_wide.as_ptr(),
                        backup_wide.as_ptr(),
                        REPLACEFILE_WRITE_THROUGH,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    let target_probe = Self::probe_win_path_identity(&target_path, old_id);
                    let backup_probe = Self::probe_win_path_identity(&backup_path, old_id);
                    let backup_is_placeholder = matches!(
                        Self::probe_win_path_identity(&backup_path, placeholder_id),
                        WinPathVerifyOutcome::Matched
                    );
                    let tmp_probe = Self::probe_win_path_identity(&tmp_path, tmp_identity);
                    match classify_windows_replace_failure_with_placeholder(
                        &err,
                        &target_path,
                        &backup_path,
                        &tmp_path,
                        &target_probe,
                        &backup_probe,
                        backup_is_placeholder,
                        &tmp_probe,
                    ) {
                        WinReplaceFailureAction::SafeBeforeSwapCleanup => return Err(err),
                        WinReplaceFailureAction::PreserveAllPartialFailure(partial_err) => {
                            placeholder_guard.armed = false;
                            tmp_guard.disarm();
                            return Err(partial_err);
                        }
                    }
                }

                // 进入 Swapped 状态：立即解除占位守卫与临时文件守卫，避免后续异常误删文件
                placeholder_guard.armed = false;
                tmp_guard.disarm();

                // P1-R5-06 / P2-R5-01：复用跨平台共享生产验证与回滚控制流
                execute_windows_post_swap_verification(
                    &target_path,
                    &backup_path,
                    || Self::verify_win_path_exact_bytes(&backup_path, old_id, old_bytes),
                    || {
                        // P1-R6-05：在清理旧备份前完成目录句柄与目标字节核验，若出错则走 SWAP_VERIFY_IO_ERROR 并保留备份
                        self.verify_pinned_handle_unchanged()?;
                        Self::verify_win_path_exact_bytes(
                            &target_path,
                            tmp_identity,
                            expected_new_bytes,
                        )
                    },
                    || {
                        self.unlink_child_if_identity_matches(&backup_name, old_id)
                            .map(|_| ())
                    },
                    || {
                        // P0-R5-03：反向回滚备份同样使用不可预测随机名 + CREATE_NEW 独占槽位，绝不覆盖已有文件
                        let (rollback_backup_name, rollback_backup_path, rbk_placeholder_id) = self
                            .allocate_exclusive_backup_slot("gitignore-rbk")
                            .map_err(|err| (None, err))?;
                        let mut rbk_placeholder_guard = BackupPlaceholderGuard {
                            dir: self,
                            name: rollback_backup_name.clone(),
                            identity: rbk_placeholder_id,
                            armed: true,
                        };
                        let rollback_backup_wide =
                            os_str_to_wide_nul(rollback_backup_path.as_os_str())
                                .map_err(|err| (None, err))?;
                        let revert_ok = unsafe {
                            ReplaceFileW(
                                target_wide.as_ptr(),
                                backup_wide.as_ptr(),
                                rollback_backup_wide.as_ptr(),
                                REPLACEFILE_WRITE_THROUGH,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                            )
                        };
                        if revert_ok != 0 {
                            rbk_placeholder_guard.armed = false;
                            if let Err(clean_err) = self.unlink_child_if_identity_matches(
                                &rollback_backup_name,
                                tmp_identity,
                            ) {
                                eprintln!(
                                    "[turret][pinned-dir] Windows 并发冲突已无损回滚原文件，但清理回滚临时备份 '{}' 失败（已保留残留路径）: {clean_err}",
                                    rollback_backup_path.display()
                                );
                            }
                            return Ok(Some(rollback_backup_path));
                        }
                        let revert_err = std::io::Error::last_os_error();
                        // 回滚失败后绝不盲删回滚占位，保留全部路径供真实探测与诊断
                        rbk_placeholder_guard.armed = false;
                        Err((Some(rollback_backup_path), revert_err))
                    },
                    |rbk_path_opt| {
                        let target_probe =
                            Self::probe_win_path_identity(&target_path, tmp_identity);
                        let backup_probe = Self::probe_win_path_identity(&backup_path, old_id);
                        let rbk_probe = rbk_path_opt
                            .map(|p| Self::probe_win_path_identity(p, tmp_identity));
                        (target_probe, backup_probe, rbk_probe)
                    },
                )?;

                // P1-R6-05：上述函数已完成目录与内容核验并清理旧备份，不再在清理后二次 ? 推翻成功结果
                Ok(())
            }
        }
    }

    /// 核验已钉住 Windows 父目录句柄未漂移且直接子项类型与节点身份匹配（P0-05）
    pub(crate) fn verify_pinned_child_identity_nofollow(
        &self,
        child_name: &std::ffi::OsStr,
        expected_child_identity: super::super::FileIdentity,
        expect_dir: bool,
        expect_symlink: bool,
    ) -> std::io::Result<()> {
        self.verify_pinned_handle_unchanged()?;
        let src_path = self.path.join(child_name);
        let meta = std::fs::symlink_metadata(&src_path)?;
        let is_reparse = is_symlink_or_reparse_point(&src_path)?;
        let kind_ok = if expect_symlink {
            meta.file_type().is_symlink() || is_reparse
        } else if expect_dir {
            !is_reparse && meta.file_type().is_dir()
        } else {
            !is_reparse && meta.file_type().is_file()
        };
        if !kind_ok || symlink_file_identity(&src_path)? != expected_child_identity {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned child identity or type drifted during verification",
            ));
        }
        Ok(())
    }

    /// 在持续持有不含 `FILE_SHARE_DELETE` 的整条祖先链句柄期间核验子项并原子无覆盖移动至目标已钉住目录（P0-05）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rename_verified_child_to_pinned_dir_no_replace_with_barrier<FBeforeMove>(
        &self,
        child_name: &std::ffi::OsStr,
        expected_child_identity: super::super::FileIdentity,
        expect_dir: bool,
        expect_symlink: bool,
        dst_dir: &OsPinnedDirectory,
        dst_name: &std::ffi::OsStr,
        before_move_commit: FBeforeMove,
    ) -> std::io::Result<()>
    where
        FBeforeMove: FnOnce() -> std::io::Result<()>,
    {
        self.verify_pinned_handle_unchanged()?;
        dst_dir.verify_pinned_handle_unchanged()?;
        let src_path = self.path.join(child_name);
        let dst_path = dst_dir.path.join(dst_name);
        let meta = std::fs::symlink_metadata(&src_path)?;
        let is_reparse = is_symlink_or_reparse_point(&src_path)?;
        let kind_ok = if expect_symlink {
            meta.file_type().is_symlink() || is_reparse
        } else if expect_dir {
            !is_reparse && meta.file_type().is_dir()
        } else {
            !is_reparse && meta.file_type().is_file()
        };
        if !kind_ok || symlink_file_identity(&src_path)? != expected_child_identity {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned child identity or type drifted before move",
            ));
        }

        before_move_commit()?;

        self.verify_pinned_handle_unchanged()?;
        dst_dir.verify_pinned_handle_unchanged()?;
        let src_wide = os_str_to_wide_nul(src_path.as_os_str())?;
        let dst_wide = os_str_to_wide_nul(dst_path.as_os_str())?;
        let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                && std::fs::symlink_metadata(&dst_path).is_ok()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "Destination trash entry already exists",
                ));
            }
            return Err(err);
        }
        Ok(())
    }

    /// 在已钉住 Windows 目录内仅当直接子文件身份严格匹配时经句柄删除（对确认归属本操作的单硬链接只读临时节点先清除只读属性，绝不更改原文件，P1-07 / P2-R5-04）
    pub(crate) fn unlink_child_if_identity_matches(
        &self,
        name: &str,
        expected_identity: super::super::FileIdentity,
    ) -> std::io::Result<bool> {
        self.verify_pinned_handle_unchanged()?;
        let child_path = self.path.join(name);
        let child_wide = os_str_to_wide_nul(child_path.as_os_str())?;
        let mut raw_handle = unsafe {
            CreateFileW(
                child_wide.as_ptr(),
                DELETE_ACCESS | FILE_WRITE_ATTRIBUTES,
                FILE_SHARE_READ,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(false);
            }
            if err.kind() != std::io::ErrorKind::PermissionDenied {
                return Err(err);
            }
            raw_handle = unsafe {
                CreateFileW(
                    child_wide.as_ptr(),
                    DELETE_ACCESS,
                    FILE_SHARE_READ,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
                let err2 = std::io::Error::last_os_error();
                if err2.kind() == std::io::ErrorKind::NotFound {
                    return Ok(false);
                }
                return Err(err2);
            }
        }
        let handle = OwnedWinHandle(raw_handle);
        let mut info = ByHandleFileInformation::default();
        if unsafe { GetFileInformationByHandle(handle.raw(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dw_file_attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))
            != 0
        {
            return Ok(false);
        }
        let actual = super::super::FileIdentity {
            volume_id: u64::from(info.dw_volume_serial_number),
            file_id_high: 0,
            file_id_low: (u64::from(info.n_file_index_high) << 32)
                | u64::from(info.n_file_index_low),
        };
        if actual != expected_identity {
            return Ok(false);
        }
        // P2-R5-04：仅在确认节点身份与预期临时文件完全匹配且为单硬链接后，才通过同一句柄清除只读属性再删除
        if (info.dw_file_attributes & FILE_ATTRIBUTE_READONLY) != 0 {
            clear_readonly_if_single_link_handle(
                handle.raw(),
                info.dw_file_attributes,
                u64::from(info.n_number_of_links),
            )?;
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
        Ok(true)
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
