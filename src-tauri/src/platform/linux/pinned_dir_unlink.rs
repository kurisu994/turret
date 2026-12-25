//! Linux 钉住目录受约束原子交换删除与空目录删除

use super::ffi::{
    clear_fd_nonblock_linux, linux_open_dir_nofollow_flags, openat, readlinkat, renameat2,
    unlinkat, AT_REMOVEDIR_LINUX, EINVAL, EISDIR_LINUX, ELOOP_LINUX, ENOENT_LINUX, ENOSYS,
    ENOTDIR_LINUX, EOPNOTSUPP, EXDEV_LINUX, O_CLOEXEC_LINUX, O_CREAT_LINUX, O_EXCL_LINUX,
    O_NONBLOCK_LINUX, O_RDWR_LINUX, RENAME_EXCHANGE_LINUX,
};
use super::pinned_dir::OsPinnedDirectory;

impl OsPinnedDirectory {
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
        let matches_guard = guard_file
            .metadata()
            .is_ok_and(|m| m.file_type().is_file() && m.dev() == guard_dev && m.ino() == guard_ino);
        drop(guard_file);
        if matches_guard {
            let _ = unsafe { unlinkat(dir_fd, c_guard.as_ptr(), 0) };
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
            let proc_child = std::path::PathBuf::from(format!("/proc/self/fd/{dir_fd}")).join(name);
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
            if target_bytes.len() as u64 != expected_len || !verify_symlink_target(&target_bytes) {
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
                    format!(
                        "Atomic object-bound exchange delete unavailable or entry vanished: {err}"
                    ),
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

        Self::cleanup_unlink_guard_file_linux(dir_fd, &c_name, o_nofollow, guard_dev, guard_ino);
        if unsafe { unlinkat(dir_fd, c_guard.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        drop(verified_regular_file);
        Ok(())
    }

    pub(crate) fn rmdir_child_dir_nofollow(
        &self,
        name: &std::ffi::OsStr,
        expected_identity: super::super::FileIdentity,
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
}
