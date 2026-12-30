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
pub(super) const O_NOCTTY_LINUX: std::ffi::c_int = 0o400;
pub(super) const O_CLOEXEC_LINUX: std::ffi::c_int = 0o200_0000;
pub(super) const F_GETFD_LINUX: std::ffi::c_int = 1;
pub(super) const FD_CLOEXEC_LINUX: std::ffi::c_int = 1;
pub(super) const F_GETFL_LINUX: std::ffi::c_int = 3;
pub(super) const F_SETFL_LINUX: std::ffi::c_int = 4;
pub(super) const EIO_LINUX: i32 = 5;
pub(super) const EAGAIN_LINUX: i32 = 11;
pub(super) const ERANGE_LINUX: i32 = 34;
pub(super) const ENODATA_LINUX: i32 = 61;
pub(super) const POLLIN_LINUX: i16 = 0x0001;
pub(super) const POLLERR_LINUX: i16 = 0x0008;
pub(super) const POLLHUP_LINUX: i16 = 0x0010;
pub(super) const POLLNVAL_LINUX: i16 = 0x0020;
pub(super) const OPOST_LINUX: u32 = 0o000_0001;
pub(super) const ONLCR_LINUX: u32 = 0o000_0004;
pub(super) const ISIG_LINUX: u32 = 0o000_0001;
pub(super) const ECHO_LINUX: u32 = 0o000_0010;
pub(super) const ECHONL_LINUX: u32 = 0o000_0100;
pub(super) const TCSANOW_LINUX: std::ffi::c_int = 0;
pub(super) const TIOCSWINSZ_LINUX: std::ffi::c_ulong = 0x5414;
#[cfg(test)]
pub(super) const TIOCGWINSZ_LINUX: std::ffi::c_ulong = 0x5413;

/// Linux `<poll.h>` `struct pollfd` 精确 ABI 布局
#[repr(C)]
pub(super) struct LinuxPollFd {
    pub(super) fd: std::ffi::c_int,
    pub(super) events: i16,
    pub(super) revents: i16,
}

/// Linux glibc `<bits/termios-struct.h>` `struct termios` ABI 布局（x86_64 / aarch64 固定 60 字节）
#[repr(C)]
pub(super) struct LinuxTermios {
    pub(super) c_iflag: u32,
    pub(super) c_oflag: u32,
    pub(super) c_cflag: u32,
    pub(super) c_lflag: u32,
    pub(super) c_line: u8,
    pub(super) c_cc: [u8; 32],
    pub(super) c_ispeed: u32,
    pub(super) c_ospeed: u32,
}

/// Linux `<sys/ioctl.h>` `struct winsize` 精确 ABI 布局（固定 8 字节）
#[repr(C)]
pub(super) struct LinuxWinSize {
    pub(super) ws_row: u16,
    pub(super) ws_col: u16,
    pub(super) ws_xpixel: u16,
    pub(super) ws_ypixel: u16,
}

const _: () = {
    assert!(std::mem::size_of::<LinuxPollFd>() == 8);
    assert!(std::mem::size_of::<LinuxTermios>() == 60);
    assert!(std::mem::offset_of!(LinuxTermios, c_oflag) == 4);
    assert!(std::mem::offset_of!(LinuxTermios, c_lflag) == 12);
    assert!(std::mem::offset_of!(LinuxTermios, c_line) == 16);
    assert!(std::mem::offset_of!(LinuxTermios, c_cc) == 17);
    assert!(std::mem::offset_of!(LinuxTermios, c_ispeed) == 52);
    assert!(std::mem::offset_of!(LinuxTermios, c_ospeed) == 56);
    assert!(std::mem::size_of::<LinuxWinSize>() == 8);
    assert!(TIOCSWINSZ_LINUX == 0x5414);
};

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
    pub(super) fn renameat(
        olddirfd: std::ffi::c_int,
        oldpath: *const std::ffi::c_char,
        newdirfd: std::ffi::c_int,
        newpath: *const std::ffi::c_char,
    ) -> std::ffi::c_int;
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
    pub(super) fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
    pub(super) fn open(
        pathname: *const std::ffi::c_char,
        flags: std::ffi::c_int,
        ...
    ) -> std::ffi::c_int;
    pub(super) fn posix_openpt(flags: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn grantpt(fd: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn unlockpt(fd: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn ptsname_r(
        fd: std::ffi::c_int,
        buf: *mut std::ffi::c_char,
        buflen: usize,
    ) -> std::ffi::c_int;
    pub(super) fn poll(
        fds: *mut LinuxPollFd,
        nfds: std::ffi::c_ulong,
        timeout: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn tcgetattr(fd: std::ffi::c_int, termios_p: *mut LinuxTermios) -> std::ffi::c_int;
    pub(super) fn tcsetattr(
        fd: std::ffi::c_int,
        optional_actions: std::ffi::c_int,
        termios_p: *const LinuxTermios,
    ) -> std::ffi::c_int;
    pub(super) fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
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
    pub(super) fn fchmod(fd: std::ffi::c_int, mode: u32) -> std::ffi::c_int;
    pub(super) fn flistxattr(
        fd: std::ffi::c_int,
        list: *mut std::ffi::c_char,
        size: usize,
    ) -> isize;
    pub(super) fn fgetxattr(
        fd: std::ffi::c_int,
        name: *const std::ffi::c_char,
        value: *mut std::ffi::c_void,
        size: usize,
    ) -> isize;
    pub(super) fn fsetxattr(
        fd: std::ffi::c_int,
        name: *const std::ffi::c_char,
        value: *const std::ffi::c_void,
        size: usize,
        flags: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn llistxattr(
        path: *const std::ffi::c_char,
        list: *mut std::ffi::c_char,
        size: usize,
    ) -> isize;
    pub(super) fn lgetxattr(
        path: *const std::ffi::c_char,
        name: *const std::ffi::c_char,
        value: *mut std::ffi::c_void,
        size: usize,
    ) -> isize;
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
