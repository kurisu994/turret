//! Linux 系统常量、架构无关打开标志映射与 libc FFI 声明

pub(super) const SIGTERM: std::ffi::c_int = 15;
pub(super) const SIGKILL: std::ffi::c_int = 9;
pub(super) const X_OK: std::ffi::c_int = 1;
pub(super) const ESRCH: i32 = 3;
pub(super) const EPERM: i32 = 1;
pub(super) const SC_CLK_TCK: std::ffi::c_int = 2;
pub(super) const AT_FDCWD: std::ffi::c_int = -100;
pub(super) const AT_REMOVEDIR_LINUX: std::ffi::c_int = 0x200;
pub(super) const RENAME_NOREPLACE: std::ffi::c_uint = 1;
pub(super) const RENAME_EXCHANGE_LINUX: std::ffi::c_uint = 2;
pub(super) const O_RDWR_LINUX: std::ffi::c_int = 0o2;
pub(super) const O_CREAT_LINUX: std::ffi::c_int = 0o100;
pub(super) const O_EXCL_LINUX: std::ffi::c_int = 0o200;
pub(super) const ENOENT_LINUX: i32 = 2;
pub(super) const EINTR_LINUX: i32 = 4;
pub(super) const EEXIST_LINUX: i32 = 17;
pub(super) const EXDEV_LINUX: i32 = 18;
pub(super) const ENOTDIR_LINUX: i32 = 20;
pub(super) const EISDIR_LINUX: i32 = 21;
pub(super) const EINVAL: i32 = 22;
pub(super) const ENOSYS: i32 = 38;
pub(super) const ELOOP_LINUX: i32 = 40;
pub(super) const EOPNOTSUPP: i32 = 95;
pub(super) const ESTALE_LINUX: i32 = 116;
pub(super) const O_NONBLOCK_LINUX: std::ffi::c_int = 0o4000;
pub(super) const O_CLOEXEC_LINUX: std::ffi::c_int = 0o200_0000;
const F_GETFL_LINUX: std::ffi::c_int = 3;
const F_SETFL_LINUX: std::ffi::c_int = 4;

/// 运行时依据 `std::env::consts::ARCH` 返回 Linux 内核冻结 ABI 常量 `(O_DIRECTORY, O_NOFOLLOW)`（零新增平台 `#[cfg]`）
pub(super) fn linux_open_dir_nofollow_flags() -> (std::ffi::c_int, std::ffi::c_int) {
    match std::env::consts::ARCH {
        "aarch64" | "arm" | "powerpc" | "powerpc64" => (0o004_0000, 0o010_0000),
        _ => (0o020_0000, 0o040_0000),
    }
}

extern "C" {
    pub(super) fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn getpgrp() -> std::ffi::c_int;
    pub(super) fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn geteuid() -> u32;
    pub(super) fn sysconf(name: std::ffi::c_int) -> std::ffi::c_long;
    pub(super) fn renameat2(
        olddirfd: std::ffi::c_int,
        oldpath: *const std::ffi::c_char,
        newdirfd: std::ffi::c_int,
        newpath: *const std::ffi::c_char,
        flags: std::ffi::c_uint,
    ) -> std::ffi::c_int;
    pub(super) fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
    pub(super) fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn openat(
        dirfd: std::ffi::c_int,
        pathname: *const std::ffi::c_char,
        flags: std::ffi::c_int,
        ...
    ) -> std::ffi::c_int;
    fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
    pub(super) fn readlinkat(
        dirfd: std::ffi::c_int,
        pathname: *const std::ffi::c_char,
        buf: *mut std::ffi::c_char,
        bufsiz: usize,
    ) -> isize;
    pub(super) fn mkfifo(pathname: *const std::ffi::c_char, mode: u32) -> std::ffi::c_int;
    pub(super) fn unlinkat(
        dirfd: std::ffi::c_int,
        pathname: *const std::ffi::c_char,
        flags: std::ffi::c_int,
    ) -> std::ffi::c_int;
}

pub(super) fn clear_fd_nonblock_linux(fd: std::ffi::c_int) -> std::io::Result<()> {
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
