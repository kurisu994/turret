//! macOS 钉住目录受约束原子交换删除与空目录删除

use super::ffi::{
    clear_fd_nonblock_darwin, openat, readlinkat, renameatx_np, unlinkat, AT_REMOVEDIR_DARWIN,
    EINVAL_DARWIN, EISDIR_DARWIN, ELOOP_DARWIN, ENOENT_DARWIN, ENOTDIR_DARWIN, ENOTSUP_DARWIN,
    EXDEV_DARWIN, O_CLOEXEC_DARWIN, O_CREAT_DARWIN, O_DIRECTORY_DARWIN, O_EXCL_DARWIN,
    O_NOFOLLOW_DARWIN, O_NONBLOCK_DARWIN, O_RDWR_DARWIN, RENAME_SWAP_DARWIN,
};
use super::filesystem::symlink_file_identity;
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
                    format!("Atomic object-bound swap delete unavailable or entry vanished: {err}"),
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
        expected_identity: super::super::FileIdentity,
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
}
