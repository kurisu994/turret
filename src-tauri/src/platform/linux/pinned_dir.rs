//! Linux 钉住目录句柄、非跟随子项探测/打开与子进程严格 CWD 绑定

use super::ffi::{
    clear_fd_nonblock_linux, fchdir, linux_open_dir_nofollow_flags, openat, read, AT_FDCWD,
    EEXIST_LINUX, EINTR_LINUX, EISDIR_LINUX, ELOOP_LINUX, ENOENT_LINUX, ESTALE_LINUX, EXDEV_LINUX,
    O_CLOEXEC_LINUX, O_NONBLOCK_LINUX,
};

/// Linux 钉住目录句柄：持有经 `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` 打开的目录 fd，经 `openat` 原子非跟随校验子项并通过 `fchdir` 绑定子进程
pub(crate) struct OsPinnedDirectory {
    pub(super) dir_file: std::fs::File,
    pub(super) path: std::path::PathBuf,
    pub(super) identity: super::super::FileIdentity,
}

impl OsPinnedDirectory {
    pub(crate) fn identity(&self) -> super::super::FileIdentity {
        self.identity
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(crate) fn inspect_child_entry_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<Option<super::super::PinnedChildEntryInfo>> {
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
                return Ok(Some(super::super::PinnedChildEntryInfo::RegularFile(
                    super::super::RegularFileNoFollowInfo {
                        identity: super::super::FileIdentity {
                            volume_id: meta.dev(),
                            file_id_high: 0,
                            file_id_low: meta.ino(),
                        },
                        nlink: meta.nlink(),
                        readonly: meta.permissions().readonly(),
                    },
                )));
            }
            return Ok(Some(super::super::PinnedChildEntryInfo::OtherFileType));
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(ENOENT_LINUX) => Ok(None),
            Some(ELOOP_LINUX) => Ok(Some(super::super::PinnedChildEntryInfo::SymlinkOrReparse)),
            Some(EISDIR_LINUX) => Ok(Some(super::super::PinnedChildEntryInfo::OtherFileType)),
            _ if err.kind() == std::io::ErrorKind::PermissionDenied => {
                let proc_child = std::path::PathBuf::from(format!(
                    "/proc/self/fd/{}",
                    self.dir_file.as_raw_fd()
                ))
                .join(name);
                let meta = std::fs::symlink_metadata(&proc_child)?;
                if meta.file_type().is_symlink() {
                    Ok(Some(super::super::PinnedChildEntryInfo::SymlinkOrReparse))
                } else if meta.file_type().is_file() {
                    Ok(Some(super::super::PinnedChildEntryInfo::RegularFile(
                        super::super::RegularFileNoFollowInfo {
                            identity: super::super::FileIdentity {
                                volume_id: meta.dev(),
                                file_id_high: 0,
                                file_id_low: meta.ino(),
                            },
                            nlink: meta.nlink(),
                            readonly: meta.permissions().readonly(),
                        },
                    )))
                } else {
                    Ok(Some(super::super::PinnedChildEntryInfo::OtherFileType))
                }
            }
            _ => Err(err),
        }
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
        _allow_delete_share: bool,
    ) -> std::io::Result<Option<(super::super::RegularFileNoFollowInfo, std::fs::File)>> {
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
        let info = super::super::RegularFileNoFollowInfo {
            identity: super::super::FileIdentity {
                volume_id: meta.dev(),
                file_id_high: 0,
                file_id_low: meta.ino(),
            },
            nlink: meta.nlink(),
            readonly: meta.permissions().readonly(),
        };
        Ok(Some((info, file)))
    }

    pub(crate) fn bind_command_cwd(&self, cmd: &mut std::process::Command) -> std::io::Result<()> {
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
        expected_ancestors_and_dir: &[(std::path::PathBuf, super::super::FileIdentity)],
        expected_config_identity: Option<super::super::FileIdentity>,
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
            let c_path = std::ffi::CString::new(anc_path.as_os_str().as_bytes()).map_err(|_| {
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
        expected_config_identity: Option<super::super::FileIdentity>,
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
    let fd_id = super::super::FileIdentity {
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
