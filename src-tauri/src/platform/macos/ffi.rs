//! macOS Darwin 系统常量、ProcBsdInfo ABI 布局与 libc/libproc FFI 声明

pub(super) const SIGTERM: std::ffi::c_int = 15;
pub(super) const SIGKILL: std::ffi::c_int = 9;
pub(super) const X_OK: std::ffi::c_int = 1;
pub(super) const ESRCH: i32 = 3;
pub(super) const EPERM: i32 = 1;
pub(super) const ENOMEM: i32 = 12;
pub(super) const CTL_KERN: std::ffi::c_int = 1;
pub(super) const KERN_PROCARGS2: std::ffi::c_int = 49;
pub(super) const PROC_PIDTBSDINFO: std::ffi::c_int = 3;
pub(super) const RENAME_EXCL: std::ffi::c_uint = 0x0000_0004;
pub(super) const PC_CASE_SENSITIVE: std::ffi::c_int = 11;
pub(super) const O_NONBLOCK_DARWIN: std::ffi::c_int = 0x0004;
pub(super) const O_NOFOLLOW_DARWIN: std::ffi::c_int = 0x0100;
pub(super) const O_NOCTTY_DARWIN: std::ffi::c_int = 0x0002_0000;
pub(super) const O_DIRECTORY_DARWIN: std::ffi::c_int = 0x0010_0000;
pub(super) const O_SYMLINK_DARWIN: std::ffi::c_int = 0x0020_0000;
pub(super) const O_CLOEXEC_DARWIN: std::ffi::c_int = 0x0100_0000;
pub(super) const F_GETFD_DARWIN: std::ffi::c_int = 1;
pub(super) const FD_CLOEXEC_DARWIN: std::ffi::c_int = 1;
pub(super) const F_GETFL_DARWIN: std::ffi::c_int = 3;
pub(super) const F_SETFL_DARWIN: std::ffi::c_int = 4;
pub(super) const AT_FDCWD_DARWIN: std::ffi::c_int = -2;
pub(super) const AT_REMOVEDIR_DARWIN: std::ffi::c_int = 0x0080;
pub(super) const RENAME_SWAP_DARWIN: std::ffi::c_uint = 0x0000_0002;
pub(super) const O_RDWR_DARWIN: std::ffi::c_int = 0x0002;
pub(super) const O_CREAT_DARWIN: std::ffi::c_int = 0x0200;
pub(super) const O_EXCL_DARWIN: std::ffi::c_int = 0x0800;
pub(super) const ENOENT_DARWIN: i32 = 2;
pub(super) const EINTR_DARWIN: i32 = 4;
pub(super) const EIO_DARWIN: i32 = 5;
pub(super) const ERANGE_DARWIN: i32 = 34;
pub(super) const EAGAIN_DARWIN: i32 = 35;
pub(super) const EEXIST_DARWIN: i32 = 17;
pub(super) const EXDEV_DARWIN: i32 = 18;
pub(super) const ENOTDIR_DARWIN: i32 = 20;
pub(super) const EISDIR_DARWIN: i32 = 21;
pub(super) const EINVAL_DARWIN: i32 = 22;
pub(super) const ENOTSUP_DARWIN: i32 = 45;
pub(super) const ELOOP_DARWIN: i32 = 62;
pub(super) const ESTALE_DARWIN: i32 = 70;
pub(super) const ENOATTR_DARWIN: i32 = 93;
pub(super) const ACL_TYPE_EXTENDED_DARWIN: std::ffi::c_int = 0x0000_0100;
pub(super) const ACL_FIRST_ENTRY_DARWIN: std::ffi::c_int = 0;
pub(super) const POLLIN_DARWIN: i16 = 0x0001;
pub(super) const POLLERR_DARWIN: i16 = 0x0008;
pub(super) const POLLHUP_DARWIN: i16 = 0x0010;
pub(super) const POLLNVAL_DARWIN: i16 = 0x0020;
pub(super) const OPOST_DARWIN: u64 = 0x0001;
pub(super) const ONLCR_DARWIN: u64 = 0x0002;
pub(super) const ECHO_DARWIN: u64 = 0x0008;
pub(super) const ECHONL_DARWIN: u64 = 0x0010;
pub(super) const ISIG_DARWIN: u64 = 0x0080;
pub(super) const TCSANOW_DARWIN: std::ffi::c_int = 0;
pub(super) const TIOCSWINSZ_DARWIN: std::ffi::c_ulong = 0x8008_7467;
#[cfg(test)]
pub(super) const TIOCGWINSZ_DARWIN: std::ffi::c_ulong = 0x4008_7468;

/// macOS `<poll.h>` `struct pollfd` 精确 ABI 布局
#[repr(C)]
pub(super) struct DarwinPollFd {
    pub(super) fd: std::ffi::c_int,
    pub(super) events: i16,
    pub(super) revents: i16,
}

/// macOS `<sys/termios.h>` `struct termios` 精确 ABI 布局（固定 72 字节，aarch64/x86_64 零偏差）
#[repr(C)]
pub(super) struct DarwinTermios {
    pub(super) c_iflag: u64,
    pub(super) c_oflag: u64,
    pub(super) c_cflag: u64,
    pub(super) c_lflag: u64,
    pub(super) c_cc: [u8; 20],
    pub(super) c_ispeed: u64,
    pub(super) c_ospeed: u64,
}

/// macOS `<sys/ttycom.h>` `struct winsize` 精确 ABI 布局（固定 8 字节）
#[repr(C)]
pub(super) struct DarwinWinSize {
    pub(super) ws_row: u16,
    pub(super) ws_col: u16,
    pub(super) ws_xpixel: u16,
    pub(super) ws_ypixel: u16,
}

const _: () = {
    assert!(std::mem::size_of::<DarwinPollFd>() == 8);
    assert!(std::mem::size_of::<DarwinTermios>() == 72);
    assert!(std::mem::offset_of!(DarwinTermios, c_oflag) == 8);
    assert!(std::mem::offset_of!(DarwinTermios, c_lflag) == 24);
    assert!(std::mem::offset_of!(DarwinTermios, c_cc) == 32);
    assert!(std::mem::offset_of!(DarwinTermios, c_ispeed) == 56);
    assert!(std::mem::offset_of!(DarwinTermios, c_ospeed) == 64);
    assert!(std::mem::size_of::<DarwinWinSize>() == 8);
    assert!(TIOCSWINSZ_DARWIN == 0x8008_7467);
};

/// macOS `<sys/proc_info.h>` 中 `struct proc_bsdinfo` 的精确 ABI 布局（固定 136 字节，aarch64/x86_64 零偏差）
#[repr(C)]
#[allow(dead_code)]
pub(super) struct ProcBsdInfo {
    pub(super) pbi_flags: u32,
    pub(super) pbi_status: u32,
    pub(super) pbi_xstatus: u32,
    pub(super) pbi_pid: u32,
    pub(super) pbi_ppid: u32,
    pub(super) pbi_uid: u32,
    pub(super) pbi_gid: u32,
    pub(super) pbi_ruid: u32,
    pub(super) pbi_rgid: u32,
    pub(super) pbi_svuid: u32,
    pub(super) pbi_svgid: u32,
    pub(super) rfu_1: u32,
    pub(super) pbi_comm: [u8; 16],
    pub(super) pbi_name: [u8; 32],
    pub(super) pbi_nfiles: u32,
    pub(super) pbi_pgid: u32,
    pub(super) pbi_pjobc: u32,
    pub(super) e_tdev: u32,
    pub(super) e_tpgid: u32,
    pub(super) pbi_nice: i32,
    pub(super) pbi_start_tvsec: u64,
    pub(super) pbi_start_tvusec: u64,
}

const _: () = {
    assert!(std::mem::size_of::<ProcBsdInfo>() == 136);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_pid) == 12);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_comm) == 48);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_name) == 64);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_nfiles) == 96);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_nice) == 116);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvsec) == 120);
    assert!(std::mem::offset_of!(ProcBsdInfo, pbi_start_tvusec) == 128);
};

extern "C" {
    pub(super) fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn getpgrp() -> std::ffi::c_int;
    pub(super) fn getpgid(pid: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn geteuid() -> u32;
    pub(super) fn sysctl(
        name: *mut std::ffi::c_int,
        namelen: u32,
        oldp: *mut std::ffi::c_void,
        oldlenp: *mut usize,
        newp: *const std::ffi::c_void,
        newlen: usize,
    ) -> std::ffi::c_int;
    pub(super) fn proc_pidinfo(
        pid: std::ffi::c_int,
        flavor: std::ffi::c_int,
        arg: u64,
        buffer: *mut std::ffi::c_void,
        buffersize: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn renamex_np(
        from: *const std::ffi::c_char,
        to: *const std::ffi::c_char,
        flags: std::ffi::c_uint,
    ) -> std::ffi::c_int;
    pub(super) fn renameatx_np(
        fromfd: std::ffi::c_int,
        from: *const std::ffi::c_char,
        tofd: std::ffi::c_int,
        to: *const std::ffi::c_char,
        flags: std::ffi::c_uint,
    ) -> std::ffi::c_int;
    pub(super) fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
    pub(super) fn pathconf(
        path: *const std::ffi::c_char,
        name: std::ffi::c_int,
    ) -> std::ffi::c_long;
    pub(super) fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn openat(
        dirfd: std::ffi::c_int,
        path: *const std::ffi::c_char,
        oflag: std::ffi::c_int,
        ...
    ) -> std::ffi::c_int;
    pub(super) fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
    pub(super) fn open(
        path: *const std::ffi::c_char,
        oflag: std::ffi::c_int,
        ...
    ) -> std::ffi::c_int;
    pub(super) fn posix_openpt(oflag: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn grantpt(fd: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn unlockpt(fd: std::ffi::c_int) -> std::ffi::c_int;
    pub(super) fn ptsname_r(
        fd: std::ffi::c_int,
        buf: *mut std::ffi::c_char,
        buflen: usize,
    ) -> std::ffi::c_int;
    pub(super) fn poll(
        fds: *mut DarwinPollFd,
        nfds: u32,
        timeout: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn tcgetattr(fd: std::ffi::c_int, termios_p: *mut DarwinTermios) -> std::ffi::c_int;
    pub(super) fn tcsetattr(
        fd: std::ffi::c_int,
        optional_actions: std::ffi::c_int,
        termios_p: *const DarwinTermios,
    ) -> std::ffi::c_int;
    pub(super) fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    pub(super) fn readlinkat(
        dirfd: std::ffi::c_int,
        path: *const std::ffi::c_char,
        buf: *mut std::ffi::c_char,
        bufsize: usize,
    ) -> isize;
    pub(super) fn mkfifo(path: *const std::ffi::c_char, mode: u16) -> std::ffi::c_int;
    pub(super) fn unlinkat(
        dirfd: std::ffi::c_int,
        path: *const std::ffi::c_char,
        flag: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn flistxattr(
        fd: std::ffi::c_int,
        namebuf: *mut std::ffi::c_char,
        size: usize,
        options: std::ffi::c_int,
    ) -> isize;
    pub(super) fn fgetxattr(
        fd: std::ffi::c_int,
        name: *const std::ffi::c_char,
        value: *mut std::ffi::c_void,
        size: usize,
        position: u32,
        options: std::ffi::c_int,
    ) -> isize;
    pub(super) fn fsetxattr(
        fd: std::ffi::c_int,
        name: *const std::ffi::c_char,
        value: *const std::ffi::c_void,
        size: usize,
        position: u32,
        options: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn fchmod(fd: std::ffi::c_int, mode: u16) -> std::ffi::c_int;
    pub(super) fn acl_init(count: std::ffi::c_int) -> *mut std::ffi::c_void;
    pub(super) fn acl_get_fd_np(
        fd: std::ffi::c_int,
        acl_type: std::ffi::c_int,
    ) -> *mut std::ffi::c_void;
    pub(super) fn acl_set_fd_np(
        fd: std::ffi::c_int,
        acl: *mut std::ffi::c_void,
        acl_type: std::ffi::c_int,
    ) -> std::ffi::c_int;
    pub(super) fn acl_free(obj_p: *mut std::ffi::c_void) -> std::ffi::c_int;
    pub(super) fn acl_get_entry(
        acl: *mut std::ffi::c_void,
        entry_id: std::ffi::c_int,
        entry_p: *mut *mut std::ffi::c_void,
    ) -> std::ffi::c_int;
    pub(super) fn acl_to_text(
        acl: *mut std::ffi::c_void,
        len_p: *mut isize,
    ) -> *mut std::ffi::c_char;
    pub(super) fn acl_size(acl: *mut std::ffi::c_void) -> isize;
    pub(super) fn acl_copy_ext_native(
        buf_p: *mut std::ffi::c_void,
        acl: *mut std::ffi::c_void,
        size: isize,
    ) -> isize;
    pub(super) fn acl_copy_int_native(buf_p: *const std::ffi::c_void) -> *mut std::ffi::c_void;
}

/// 清除已确认常规文件描述符上的 `O_NONBLOCK` 标志，确保后续常规读写语义正常
pub(super) fn clear_fd_nonblock_darwin(fd: std::ffi::c_int) -> std::io::Result<()> {
    // SAFETY: fd 为有效已打开文件描述符，F_GETFL / F_SETFL 符合 Darwin ABI
    let flags = unsafe { fcntl(fd, F_GETFL_DARWIN) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (flags & O_NONBLOCK_DARWIN) != 0 {
        let cleared = flags & !O_NONBLOCK_DARWIN;
        if unsafe { fcntl(fd, F_SETFL_DARWIN, cleared) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}
