//! macOS 钉住目录句柄、非跟随子项探测/打开与子进程严格 CWD 绑定

use super::ffi::{
    clear_fd_nonblock_darwin, fchdir, openat, read, renameatx_np, unlinkat, AT_FDCWD_DARWIN,
    EEXIST_DARWIN, EINTR_DARWIN, EISDIR_DARWIN, ELOOP_DARWIN, ENOENT_DARWIN, ESTALE_DARWIN,
    EXDEV_DARWIN, O_CLOEXEC_DARWIN, O_CREAT_DARWIN, O_DIRECTORY_DARWIN, O_EXCL_DARWIN,
    O_NOFOLLOW_DARWIN, O_NONBLOCK_DARWIN, O_RDWR_DARWIN, O_SYMLINK_DARWIN, RENAME_EXCL,
    RENAME_SWAP_DARWIN,
};
use super::filesystem::{enforce_private_fd_isolation, symlink_file_identity};

/// macOS 钉住目录句柄：持有经 `O_NOFOLLOW | O_DIRECTORY` 打开的目录 fd，支持 `openat` 非跟随子项校验与 `fchdir` 子进程绑定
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

    /// 直接对已钉住的目录内核描述符执行 `fchmod` 并 `fstat` 核验权限，绝不按路径重新解析或跟随符号链接（R2-07）
    pub(crate) fn set_permissions_verified(
        &self,
        perms: &std::fs::Permissions,
        expected_mode: u32,
    ) -> std::io::Result<()> {
        self.dir_file.set_permissions(perms.clone())?;
        let meta = self.dir_file.metadata()?;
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

    pub(crate) fn inspect_child_entry_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<Option<super::super::PinnedChildEntryInfo>> {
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
            Some(ENOENT_DARWIN) => Ok(None),
            Some(ELOOP_DARWIN) => Ok(Some(super::super::PinnedChildEntryInfo::SymlinkOrReparse)),
            Some(EISDIR_DARWIN) => Ok(Some(super::super::PinnedChildEntryInfo::OtherFileType)),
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

    /// 锚定在当前已钉住目录 fd 上独占创建非跟随常规子文件（用于 `.gitignore` 等同目录安全原子写入，P1-07 / P1-R7-06 / P2-R7-03）
    pub(crate) fn create_child_file_exclusive_nofollow(
        &self,
        name: &str,
    ) -> std::io::Result<(super::super::RegularFileNoFollowInfo, std::fs::File)> {
        self.create_child_file_exclusive_nofollow_with_probe(name, |file| file.metadata())
    }

    /// 内部核心（支持单测注入首次 `metadata()` 普通 I/O 错误以覆盖创建后至身份交付前的清理与残留诊断路径，P1-R7-06 / P2-R7-03）
    pub(crate) fn create_child_file_exclusive_nofollow_with_probe<FMeta>(
        &self,
        name: &str,
        probe_metadata: FMeta,
    ) -> std::io::Result<(super::super::RegularFileNoFollowInfo, std::fs::File)>
    where
        FMeta: FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
    {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let c_name = std::ffi::CString::new(name).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Child entry name contains NUL byte",
            )
        })?;
        let dir_fd = self.dir_file.as_raw_fd();
        // SAFETY: 锚定在已钉住 dir_fd 上独占新建常规文件，O_CREAT|O_EXCL|O_NOFOLLOW 绝不跟随符号链接或覆盖已有节点，
        // 且创建瞬间即锁定为 0o600 私有权限，并在写入第一字节前立即清除父目录继承 ACL（P1-07 / P1-R6-08 / P1-R7-06）
        let fd = unsafe {
            openat(
                dir_fd,
                c_name.as_ptr(),
                O_CREAT_DARWIN
                    | O_EXCL_DARWIN
                    | O_RDWR_DARWIN
                    | O_NOFOLLOW_DARWIN
                    | O_CLOEXEC_DARWIN,
                0o600 as std::ffi::c_uint,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd 为 openat 返回的独占有效文件描述符
        let file = unsafe { std::fs::File::from_raw_fd(fd) };

        let finalize_res: std::io::Result<super::super::RegularFileNoFollowInfo> = (|| {
            // P1-R7-06：写入第一字节前清除共享父目录继承 ACL 并核验 0o600 私有权限
            enforce_private_fd_isolation(&file, 0o600)?;
            let meta = probe_metadata(&file)?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Created child descriptor is not a regular file",
                ));
            }
            Ok(super::super::RegularFileNoFollowInfo {
                identity: super::super::FileIdentity {
                    volume_id: meta.dev(),
                    file_id_high: 0,
                    file_id_low: meta.ino(),
                },
                nlink: meta.nlink(),
                readonly: meta.permissions().readonly(),
            })
        })();

        match finalize_res {
            Ok(info) => Ok((info, file)),
            Err(primary_err) => {
                // P2-R7-03：独占创建成功后、身份交付前的任意元数据/权限隔离失败，必须立即经已钉住 dir_fd 清理刚创建的空临时文件
                let unlink_rc = unsafe { unlinkat(dir_fd, c_name.as_ptr(), 0) };
                let unlink_err = if unlink_rc == 0 {
                    None
                } else {
                    let e = std::io::Error::last_os_error();
                    if e.raw_os_error() == Some(ENOENT_DARWIN) {
                        None
                    } else {
                        Some(e)
                    }
                };
                drop(file);
                match unlink_err {
                    None => Err(primary_err),
                    Some(clean_err) => {
                        let residual = self.path.join(name);
                        Err(std::io::Error::new(
                            primary_err.kind(),
                            format!(
                                "{primary_err}（同时清理新建空临时文件 '{}' 失败，残留路径已保留: {clean_err}）",
                                residual.display()
                            ),
                        ))
                    }
                }
            }
        }
    }

    /// 校验已打开常规文件句柄的身份、单硬链接状态及完整字节内容（不经路径重解析，P0-N03）
    fn verify_regular_file_handle_exact_bytes(
        file: &mut std::fs::File,
        expected_identity: super::super::FileIdentity,
        expected_bytes: &[u8],
    ) -> std::io::Result<bool> {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::unix::fs::MetadataExt;

        let meta = file.metadata()?;
        if !meta.file_type().is_file()
            || meta.nlink() != 1
            || meta.dev() != expected_identity.volume_id
            || meta.ino() != expected_identity.file_id_low
            || meta.len() != expected_bytes.len() as u64
        {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(0))?;
        let mut actual = Vec::with_capacity(expected_bytes.len());
        file.read_to_end(&mut actual)?;
        Ok(actual.as_slice() == expected_bytes)
    }

    /// 锚定 `dir_fd` 非跟随打开直接子文件并校验身份、单硬链接与完整字节（严格区分不匹配与读取 I/O 错误，P1-R3-04）
    fn verify_dir_child_exact_bytes(
        dir_fd: std::ffi::c_int,
        c_name: &std::ffi::CString,
        expected_identity: super::super::FileIdentity,
        expected_bytes: &[u8],
    ) -> std::io::Result<bool> {
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let fd = unsafe {
            openat(
                dir_fd,
                c_name.as_ptr(),
                O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(ENOENT_DARWIN) | Some(ELOOP_DARWIN) | Some(EISDIR_DARWIN)
            ) {
                return Ok(false);
            }
            return Err(err);
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        clear_fd_nonblock_darwin(file.as_raw_fd())?;
        Self::verify_regular_file_handle_exact_bytes(&mut file, expected_identity, expected_bytes)
    }

    /// 在 `dir_fd` 上基于非跟随 `openat` 核验当前目录项底层节点身份与预期严格一致后直接 `unlinkat`（零额外磁盘/inode 消耗，不依赖 `RENAME_SWAP` 或清理哨兵，P1-07 / P2-R4-01）
    pub(crate) fn unlink_child_if_identity_matches(
        &self,
        name: &str,
        expected_identity: super::super::FileIdentity,
    ) -> std::io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let c_name = std::ffi::CString::new(name).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Child entry name contains NUL byte",
            )
        })?;
        let dir_fd = self.dir_file.as_raw_fd();

        // 1. 锚定 dir_fd 非跟随打开该子项核验类型与 (dev, ino)
        let fd = unsafe {
            openat(
                dir_fd,
                c_name.as_ptr(),
                O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(ENOENT_DARWIN) | Some(ELOOP_DARWIN) | Some(EISDIR_DARWIN)
            ) {
                return Ok(false);
            }
            return Err(err);
        }
        let matches = {
            let opened = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = opened.metadata()?;
            meta.file_type().is_file()
                && meta.dev() == expected_identity.volume_id
                && meta.ino() == expected_identity.file_id_low
        };
        if !matches {
            // 外来节点：保留不删，防止误删他人文件
            return Ok(false);
        }

        // 2. 确认归属后直接经已钉住 dir_fd 执行相对 unlinkat（无需额外磁盘配额或新 inode）
        if unsafe { unlinkat(dir_fd, c_name.as_ptr(), 0) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ENOENT_DARWIN) {
                return Ok(false);
            }
            return Err(err);
        }
        Ok(true)
    }

    /// 接管已打开的临时文件句柄并在核验身份后通过零额外资源相对 `unlinkat` 清理（P1-07 / P2-N02 / P2-R4-01）
    pub(crate) fn dispose_open_child_file_handle(
        &self,
        name: &str,
        expected_identity: super::super::FileIdentity,
        file: std::fs::File,
    ) -> std::io::Result<bool> {
        let res = self.unlink_child_if_identity_matches(name, expected_identity);
        drop(file);
        res
    }

    /// 锚定 `dir_fd` 核验临时文件与原目标身份后，经 `renameatx_np(..., 0)` 原子替换已有常规目标文件（不将整文件读入内存；
    /// 入口即持有 RAII 清理守卫，替换前任何元数据/身份/重命名失败均清理临时文件并保留清理失败诊断，P0-R5-02 / P2-R6-03）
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

    /// 内部核心（支持单测分别注入 `tmp_file.metadata()` 与 `target_file.metadata()` 的普通 I/O 错误，验证清理守卫与诊断，P2-R6-03 / P2-R7-01）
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
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        struct ReplaceTempFileGuard<'a> {
            dir: &'a OsPinnedDirectory,
            tmp_name: &'a str,
            tmp_identity: super::super::FileIdentity,
            tmp_file: Option<std::fs::File>,
            armed: bool,
        }

        impl<'a> ReplaceTempFileGuard<'a> {
            fn file_ref(&self) -> &std::fs::File {
                self.tmp_file.as_ref().expect("tmp_file present while armed")
            }

            fn disarm(&mut self) {
                self.armed = false;
            }

            fn cleanup_and_annotate(&mut self, primary_err: std::io::Error) -> std::io::Error {
                if !self.armed {
                    return primary_err;
                }
                self.armed = false;
                let cleanup_res = if let Some(file) = self.tmp_file.take() {
                    self.dir.dispose_open_child_file_handle(
                        self.tmp_name,
                        self.tmp_identity,
                        file,
                    )
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
                match cleanup_res {
                    Ok(_) => primary_err,
                    Err(clean_err) => {
                        let residual = self.dir.path.join(self.tmp_name);
                        std::io::Error::new(
                            primary_err.kind(),
                            format!(
                                "{primary_err}（同时清理临时文件 '{}' 失败，残留路径已保留: {clean_err}）",
                                residual.display()
                            ),
                        )
                    }
                }
            }
        }

        impl Drop for ReplaceTempFileGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let cleanup_res = if let Some(file) = self.tmp_file.take() {
                    self.dir.dispose_open_child_file_handle(
                        self.tmp_name,
                        self.tmp_identity,
                        file,
                    )
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
                if let Err(err) = cleanup_res {
                    eprintln!(
                        "[turret][pinned-dir] 替换前中止后清理临时文件 '{}' 失败（残留路径保留）: {err}",
                        self.dir.path.join(self.tmp_name).display()
                    );
                }
            }
        }

        let mut tmp_guard = ReplaceTempFileGuard {
            dir: self,
            tmp_name,
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        };

        let c_tmp = match std::ffi::CString::new(tmp_name) {
            Ok(v) => v,
            Err(_) => {
                return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Source child name contains NUL byte",
                )));
            }
        };
        let c_target = match std::ffi::CString::new(target_name.as_bytes()) {
            Ok(v) => v,
            Err(_) => {
                return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Target child name contains NUL byte",
                )));
            }
        };
        let dir_fd = self.dir_file.as_raw_fd();

        // 核验待发布临时文件句柄自身身份与单硬链接
        let tmp_meta = match probe_tmp_meta(tmp_guard.file_ref()) {
            Ok(m) => m,
            Err(err) => return Err(tmp_guard.cleanup_and_annotate(err)),
        };
        if !tmp_meta.file_type().is_file()
            || tmp_meta.dev() != tmp_identity.volume_id
            || tmp_meta.ino() != tmp_identity.file_id_low
            || tmp_meta.nlink() != 1
        {
            return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TEMP_FILE_TAMPERED: 待发布临时文件身份在原子替换前漂移，已中止替换并保留原文件",
            )));
        }

        // 锚定 dir_fd 非跟随核验目标文件身份仍为预期的原常规文件
        let target_fd = unsafe {
            openat(
                dir_fd,
                c_target.as_ptr(),
                O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN,
            )
        };
        if target_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(tmp_guard.cleanup_and_annotate(err));
        }
        let target_matches = {
            let target_file = unsafe { std::fs::File::from_raw_fd(target_fd) };
            let target_meta = match probe_target_meta(&target_file) {
                Ok(m) => m,
                Err(err) => return Err(tmp_guard.cleanup_and_annotate(err)),
            };
            target_meta.file_type().is_file()
                && target_meta.dev() == expected_target_identity.volume_id
                && target_meta.ino() == expected_target_identity.file_id_low
        };
        if !target_matches {
            return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "TARGET_CONCURRENTLY_MODIFIED: 目标文件身份在原子替换前发生变化，已中止替换并保留原文件",
            )));
        }

        // 执行 POSIX 同目录原子替换（不需额外磁盘配额，失败时原文件保持原位完好无损）
        let rc = unsafe { renameatx_np(dir_fd, c_tmp.as_ptr(), dir_fd, c_target.as_ptr(), 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(tmp_guard.cleanup_and_annotate(err));
        }
        tmp_guard.disarm();
        let _ = tmp_guard.tmp_file.take();
        let _ = self.dir_file.sync_all();
        Ok(())
    }

    /// 锚定 `dir_fd` 核验临时文件身份与单硬链接后，经 `renameatx_np(..., RENAME_EXCL)` 原子禁止覆盖发布为新目标文件（用于已删除文本文件反向创建，P1-R6-03 / P2-R6-03）
    pub(crate) fn publish_new_child_from_verified_temp_no_replace_nofollow(
        &self,
        tmp_name: &str,
        tmp_identity: super::super::FileIdentity,
        tmp_file: std::fs::File,
        target_name: &std::ffi::OsStr,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::AsRawFd;

        struct PublishNewTempGuard<'a> {
            dir: &'a OsPinnedDirectory,
            tmp_name: &'a str,
            tmp_identity: super::super::FileIdentity,
            tmp_file: Option<std::fs::File>,
            armed: bool,
        }

        impl<'a> PublishNewTempGuard<'a> {
            fn file_ref(&self) -> &std::fs::File {
                self.tmp_file.as_ref().expect("tmp_file present while armed")
            }

            fn disarm(&mut self) {
                self.armed = false;
            }

            fn cleanup_and_annotate(&mut self, primary_err: std::io::Error) -> std::io::Error {
                if !self.armed {
                    return primary_err;
                }
                self.armed = false;
                let cleanup_res = if let Some(file) = self.tmp_file.take() {
                    self.dir.dispose_open_child_file_handle(
                        self.tmp_name,
                        self.tmp_identity,
                        file,
                    )
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
                match cleanup_res {
                    Ok(_) => primary_err,
                    Err(clean_err) => {
                        let residual = self.dir.path.join(self.tmp_name);
                        std::io::Error::new(
                            primary_err.kind(),
                            format!(
                                "{primary_err}（同时清理临时文件 '{}' 失败，残留路径已保留: {clean_err}）",
                                residual.display()
                            ),
                        )
                    }
                }
            }
        }

        impl Drop for PublishNewTempGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let cleanup_res = if let Some(file) = self.tmp_file.take() {
                    self.dir.dispose_open_child_file_handle(
                        self.tmp_name,
                        self.tmp_identity,
                        file,
                    )
                } else {
                    self.dir
                        .unlink_child_if_identity_matches(self.tmp_name, self.tmp_identity)
                };
                if let Err(err) = cleanup_res {
                    eprintln!(
                        "[turret][pinned-dir] 禁止覆盖发布中止后清理临时文件 '{}' 失败（残留路径保留）: {err}",
                        self.dir.path.join(self.tmp_name).display()
                    );
                }
            }
        }

        let mut tmp_guard = PublishNewTempGuard {
            dir: self,
            tmp_name,
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        };

        let c_tmp = match std::ffi::CString::new(tmp_name) {
            Ok(v) => v,
            Err(_) => {
                return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Source child name contains NUL byte",
                )));
            }
        };
        let c_target = match std::ffi::CString::new(target_name.as_bytes()) {
            Ok(v) => v,
            Err(_) => {
                return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Target child name contains NUL byte",
                )));
            }
        };
        let dir_fd = self.dir_file.as_raw_fd();

        let tmp_meta = match tmp_guard.file_ref().metadata() {
            Ok(m) => m,
            Err(err) => return Err(tmp_guard.cleanup_and_annotate(err)),
        };
        if !tmp_meta.file_type().is_file()
            || tmp_meta.dev() != tmp_identity.volume_id
            || tmp_meta.ino() != tmp_identity.file_id_low
            || tmp_meta.nlink() != 1
        {
            return Err(tmp_guard.cleanup_and_annotate(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TEMP_FILE_TAMPERED: 待发布临时文件身份在禁止覆盖发布前漂移，已中止发布",
            )));
        }

        let rc = unsafe {
            renameatx_np(
                dir_fd,
                c_tmp.as_ptr(),
                dir_fd,
                c_target.as_ptr(),
                RENAME_EXCL,
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            let mapped = if err.raw_os_error() == Some(EEXIST_DARWIN) {
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "TARGET_CONCURRENTLY_CREATED: 目标路径已存在，禁止覆盖发布并已保留现有文件",
                )
            } else {
                err
            };
            return Err(tmp_guard.cleanup_and_annotate(mapped));
        }
        tmp_guard.disarm();
        let _ = tmp_guard.tmp_file.take();
        let _ = self.dir_file.sync_all();
        Ok(())
    }

    /// 锚定 `dir_fd` 的原子 Compare-And-Swap 临时文件提交（P0-06 / P1-R3-04 / P2-R3-03）：
    /// - 入口即由 RAII 守卫接管 `tmp_file` 完整生命周期，保证交换前所有错误分支均清理自身创建的临时文件；
    /// - 目标原不存在时使用 `RENAME_EXCL` 原子无覆盖创建，发布成功后绝不再删除目标文件；
    /// - 目标原已存在时使用 `RENAME_SWAP` 原子交换并区分交换前/交换完成/验证完成/回滚完成状态：
    ///   验证遇 I/O 错误或目标已被外部进一步修改时保留双方文件并如实报告恢复路径，反向换回失败时绝不声称已恢复。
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
        use std::os::unix::io::AsRawFd;

        /// 接收方全生命周期临时文件清理守卫：发布前任意错误路径返回均安全清理我方临时文件（P2-R3-03）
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

            fn disarm(&mut self) {
                self.armed = false;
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
                        "[turret][pinned-dir] 提交前中止后清理临时文件 '{}' 失败（残留路径保留）: {err}",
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

        let c_tmp = std::ffi::CString::new(tmp_name).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Source child name contains NUL byte",
            )
        })?;
        let c_target = std::ffi::CString::new(target_name).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Target child name contains NUL byte",
            )
        })?;
        let dir_fd = self.dir_file.as_raw_fd();

        // 1. 交换前阶段（BeforeSwap）：触发提交前屏障（供最后取消复核与测试注入）
        before_atomic_commit()?;

        // 2. 校验我方持有的临时文件句柄及目录项身份与完整字节精确匹配 expected_new_bytes
        let handle_ok = Self::verify_regular_file_handle_exact_bytes(
            tmp_guard.file_mut(),
            tmp_identity,
            expected_new_bytes,
        )?;
        let dir_entry_ok =
            Self::verify_dir_child_exact_bytes(dir_fd, &c_tmp, tmp_identity, expected_new_bytes)?;
        if !handle_ok || !dir_entry_ok {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TEMP_FILE_TAMPERED: 临时文件在发布前被篡改或身份发生漂移，已拒绝发布",
            ));
        }

        match expected_old_target {
            None => {
                // 3a. 原目标不存在：使用 RENAME_EXCL 原子无覆盖创建，绝不覆盖并发新建的 .gitignore；
                //     发布成功后绝不再删除目标文件（撤掉会误删用户新内容的发布后撤销逻辑，P0-06）
                if unsafe {
                    renameatx_np(
                        dir_fd,
                        c_tmp.as_ptr(),
                        dir_fd,
                        c_target.as_ptr(),
                        RENAME_EXCL,
                    )
                } != 0
                {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(EEXIST_DARWIN) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            "TARGET_CONCURRENTLY_CREATED: 目标文件在写入期间被并发新建，已中止发布以避免覆盖",
                        ));
                    }
                    return Err(err);
                }

                tmp_guard.disarm();
                Ok(())
            }
            Some((old_id, old_bytes)) => {
                // 3b. 原目标已存在：使用 RENAME_SWAP 原子双向交换，并在交换后严格跟踪状态（Swapped -> Verified / RolledBack）
                if unsafe {
                    renameatx_np(
                        dir_fd,
                        c_tmp.as_ptr(),
                        dir_fd,
                        c_target.as_ptr(),
                        RENAME_SWAP_DARWIN,
                    )
                } != 0
                {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(ENOENT_DARWIN) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            "TARGET_CONCURRENTLY_MODIFIED: 目标文件在原子交换前被外部移除，已中止发布",
                        ));
                    }
                    return Err(err);
                }

                // 进入 Swapped 状态：此时 tmp_name 槽位承载的是用户的原目标文件，立即解除临时文件清理守卫，绝不误删原文件！
                tmp_guard.disarm();
                let backup_full = self.path.join(tmp_name);
                let target_full = self.path.join(target_name);

                // 核验被换出到 c_tmp 的旧文件与换入到 c_target 的新文件（严格区分读取 I/O 错误与内容不匹配，P1-R3-04）
                let old_check =
                    Self::verify_dir_child_exact_bytes(dir_fd, &c_tmp, old_id, old_bytes);
                let new_check = Self::verify_dir_child_exact_bytes(
                    dir_fd,
                    &c_target,
                    tmp_identity,
                    expected_new_bytes,
                );

                let (old_ok, new_ok) = match (old_check, new_check) {
                    (Ok(old_ok), Ok(new_ok)) => (old_ok, new_ok),
                    (Err(io_err), _) | (_, Err(io_err)) => {
                        return Err(std::io::Error::other(format!(
                            "SWAP_VERIFY_IO_ERROR: 原子交换已完成但读取校验发生 I/O 错误（{io_err}），未删除任何文件；原文件副本保留在 '{}'，当前目标位于 '{}'，请核对后手动处理",
                            backup_full.display(),
                            target_full.display()
                        )));
                    }
                };

                if old_ok && new_ok {
                    // 状态进入 Verified：确认旧文件未在读取后被修改且新文件完整，清理已换出的旧副本；
                    // P2-R4-01：区分主替换成功与备份清理结果，清理失败时记录诊断而不把已成功的替换改报为失败
                    if let Err(clean_err) = self.unlink_child_if_identity_matches(tmp_name, old_id)
                    {
                        eprintln!(
                            "[turret][pinned-dir] 主文件替换已成功，但清理已换出的旧副本 '{}' 失败（已保留残留路径）: {clean_err}",
                            backup_full.display()
                        );
                    }
                    return Ok(());
                }

                // 若当前目标已不再是我方刚写入的精确新内容（例如交换后已被用户再次修改），绝不反向覆盖或删除任何一方！
                if !new_ok {
                    return Err(std::io::Error::other(format!(
                        "SWAP_CONCURRENT_TARGET_CHANGED: 原子交换后目标文件 '{}' 内容已不再匹配本次写入结果，为避免覆盖新编辑已停止回滚并保留双方文件（原文件副本位于 '{}'）",
                        target_full.display(),
                        backup_full.display()
                    )));
                }

                // 仅当目标仍为我方未改动的新内容、而被换出的原文件已被并发修改时，执行反向原子换回
                let revert_rc = unsafe {
                    renameatx_np(
                        dir_fd,
                        c_tmp.as_ptr(),
                        dir_fd,
                        c_target.as_ptr(),
                        RENAME_SWAP_DARWIN,
                    )
                };
                if revert_rc == 0 {
                    // 状态进入 RolledBack：原文件已确认换回目标路径，再清理换回 tmp_name 的我方临时文件
                    if let Err(clean_err) =
                        self.unlink_child_if_identity_matches(tmp_name, tmp_identity)
                    {
                        eprintln!(
                            "[turret][pinned-dir] 并发冲突已无损回滚原文件，但清理换回的临时文件 '{}' 失败（残留路径保留）: {clean_err}",
                            backup_full.display()
                        );
                    }
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "TARGET_CONCURRENTLY_MODIFIED: 目标文件在读取后至原子交换之间被并发修改，已无损换回原文件并中止发布",
                    ));
                }

                // 反向换回失败：绝不删除任何文件，如实报告恢复位置，严禁声称已恢复
                let revert_err = std::io::Error::last_os_error();
                Err(std::io::Error::other(format!(
                    "ROLLBACK_FAILED: 检测到并发修改但反向原子换回失败（{revert_err}），未删除任何文件；原文件副本仍保留在 '{}'，当前目标位于 '{}'，请手动恢复",
                    backup_full.display(),
                    target_full.display()
                )))
            }
        }
    }

    /// 核验已钉住父目录路径身份未漂移，并经 `dir_fd` 相对 `openat` 核验直接子项类型与节点身份（P0-05 / P0-R3-01）
    pub(crate) fn verify_pinned_child_identity_nofollow(
        &self,
        child_name: &std::ffi::OsStr,
        expected_child_identity: super::super::FileIdentity,
        expect_dir: bool,
        expect_symlink: bool,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let parent_meta = std::fs::symlink_metadata(&self.path)?;
        if parent_meta.file_type().is_symlink() || !parent_meta.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned parent path became symlink or non-directory",
            ));
        }
        let live_parent_id = symlink_file_identity(&self.path)?;
        if live_parent_id != self.identity {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned parent directory identity drifted on path",
            ));
        }

        let c_child = std::ffi::CString::new(child_name.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Child name contains NUL byte",
            )
        })?;
        let open_flags = if expect_symlink {
            O_SYMLINK_DARWIN | O_CLOEXEC_DARWIN
        } else if expect_dir {
            O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN | O_CLOEXEC_DARWIN
        } else {
            O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN
        };
        let check_fd = unsafe { openat(self.dir_file.as_raw_fd(), c_child.as_ptr(), open_flags) };
        if check_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let check_file = unsafe { std::fs::File::from_raw_fd(check_fd) };
        let meta = check_file.metadata()?;
        let kind_ok = if expect_symlink {
            meta.file_type().is_symlink()
        } else if expect_dir {
            meta.file_type().is_dir()
        } else {
            meta.file_type().is_file()
        };
        if !kind_ok
            || meta.dev() != expected_child_identity.volume_id
            || meta.ino() != expected_child_identity.file_id_low
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Pinned child identity or type drifted during dir-fd verification",
            ));
        }
        Ok(())
    }

    /// 锚定 `dir_fd` 核验直接子项节点身份后，相对原子无覆盖移动至目标已钉住目录句柄（绝不按绝对路径重解析父目录，P0-05）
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
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let c_child = std::ffi::CString::new(child_name.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Child name contains NUL byte",
            )
        })?;
        let c_dst = std::ffi::CString::new(dst_name.as_bytes()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Destination name contains NUL byte",
            )
        })?;
        let src_dir_fd = self.dir_file.as_raw_fd();
        let dst_dir_fd = dst_dir.dir_file.as_raw_fd();

        // 1. 锚定 src_dir_fd 非跟随核验目标子项类型与节点身份（绝不解析父路径）
        let open_flags = if expect_symlink {
            O_SYMLINK_DARWIN | O_CLOEXEC_DARWIN
        } else if expect_dir {
            O_NOFOLLOW_DARWIN | O_DIRECTORY_DARWIN | O_CLOEXEC_DARWIN
        } else {
            O_NOFOLLOW_DARWIN | O_CLOEXEC_DARWIN | O_NONBLOCK_DARWIN
        };
        let check_fd = unsafe { openat(src_dir_fd, c_child.as_ptr(), open_flags) };
        if check_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        {
            let check_file = unsafe { std::fs::File::from_raw_fd(check_fd) };
            let meta = check_file.metadata()?;
            let kind_ok = if expect_symlink {
                meta.file_type().is_symlink()
            } else if expect_dir {
                meta.file_type().is_dir()
            } else {
                meta.file_type().is_file()
            };
            if !kind_ok
                || meta.dev() != expected_child_identity.volume_id
                || meta.ino() != expected_child_identity.file_id_low
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Pinned child identity or type drifted before dir-fd move",
                ));
            }
        }

        // 2. 触发最终复核后、实际移动前的回调（供最终取消复核与 P0-05 父目录替换屏障测试）
        before_move_commit()?;

        // 3. 直接在已钉住的 src_dir_fd 与 dst_dir_fd 之间执行 RENAME_EXCL 原子无覆盖移动（永不按路径重解析父目录）
        if unsafe {
            renameatx_np(
                src_dir_fd,
                c_child.as_ptr(),
                dst_dir_fd,
                c_dst.as_ptr(),
                RENAME_EXCL,
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(EEXIST_DARWIN) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "Destination trash entry already exists during dir-fd move",
                ));
            }
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn bind_command_cwd(&self, cmd: &mut std::process::Command) -> std::io::Result<()> {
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
        expected_ancestors_and_dir: &[(std::path::PathBuf, super::super::FileIdentity)],
        expected_config_identity: Option<super::super::FileIdentity>,
        expected_config_bytes: Option<std::sync::Arc<[u8]>>,
    ) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};
        use std::os::unix::process::CommandExt;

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
        expected_config_identity: Option<super::super::FileIdentity>,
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
    let fd_id = super::super::FileIdentity {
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
