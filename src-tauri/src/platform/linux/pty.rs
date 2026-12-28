//! Linux 克隆子进程 stderr 伪终端（PTY）分配与流式消费（原子 O_CLOEXEC、关闭 OPOST/ONLCR 原始字节保真、真实 EOF 语义与安全中止）

use super::super::process_termination::TaskAbortGuard;
use super::ffi::{
    fcntl, grantpt, ioctl, open, poll, posix_openpt, ptsname_r, read, tcgetattr, tcsetattr,
    unlockpt, LinuxPollFd, LinuxTermios, LinuxWinSize, EAGAIN_LINUX, ECHONL_LINUX, ECHO_LINUX,
    EINTR_LINUX, EINVAL, EIO_LINUX, FD_CLOEXEC_LINUX, F_GETFD_LINUX, F_GETFL_LINUX, F_SETFL_LINUX,
    ISIG_LINUX, ONLCR_LINUX, OPOST_LINUX, O_CLOEXEC_LINUX, O_NOCTTY_LINUX, O_NONBLOCK_LINUX,
    O_RDWR_LINUX, POLLERR_LINUX, POLLHUP_LINUX, POLLIN_LINUX, POLLNVAL_LINUX, TCSANOW_LINUX,
    TIOCSWINSZ_LINUX,
};
use super::pty_consumer::{
    consume_pty_master_loop, PtyConsumerConfig, PtyConsumerContext, PtyMasterIo, PtyPollEvents,
    PtyPollOutcome, PtyReadOutcome,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 以原子 `O_CLOEXEC` 方式打开 Linux PTY master 描述符，消除打开与 `fcntl(F_SETFD)` 之间的多线程继承窗口：
/// - 优先调用 `posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC)`（Linux glibc 原生将标志透传给 `open("/dev/ptmx")`）；
/// - 若兼容环境返回 `EINVAL`，立即回退至原子 `open("/dev/ptmx", O_RDWR | O_NOCTTY | O_CLOEXEC)`；
/// - 随后经 `fcntl(F_GETFD)` 复核 `FD_CLOEXEC` 已由内核原子置位，未生效则直接报错回退管道。
fn open_pty_master_atomic_cloexec() -> std::io::Result<OwnedFd> {
    let flags = O_RDWR_LINUX | O_NOCTTY_LINUX | O_CLOEXEC_LINUX;
    // SAFETY: posix_openpt 为标准接口，Linux 原生支持 O_CLOEXEC
    let raw = unsafe { posix_openpt(flags) };
    let master_fd = if raw >= 0 {
        // SAFETY: raw 为刚打开且独占所有的有效文件描述符
        unsafe { OwnedFd::from_raw_fd(raw) }
    } else {
        let first_err = std::io::Error::last_os_error();
        if first_err.raw_os_error() != Some(EINVAL) {
            return Err(first_err);
        }
        const PTMX_PATH: &[u8] = b"/dev/ptmx\0";
        // SAFETY: PTMX_PATH 为 NUL 终止静态常量路径，使用 open(2) 原子带 O_CLOEXEC 避免继承竞态
        let fallback_raw = unsafe { open(PTMX_PATH.as_ptr().cast::<std::ffi::c_char>(), flags) };
        if fallback_raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fallback_raw 为刚打开且独占所有的有效文件描述符
        unsafe { OwnedFd::from_raw_fd(fallback_raw) }
    };

    let fd_flags = unsafe { fcntl(master_fd.as_raw_fd(), F_GETFD_LINUX) };
    if fd_flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (fd_flags & FD_CLOEXEC_LINUX) == 0 {
        return Err(std::io::Error::other(
            "Linux PTY master 未能原子启用 FD_CLOEXEC，已放弃 PTY 并回退管道",
        ));
    }
    Ok(master_fd)
}

/// 关闭 Linux PTY slave 输出后处理（`OPOST` 与 `ONLCR`）及回显/信号解释，防止 `\n` 被改写为 `\r\n`；
/// 若 `tcgetattr`、`tcsetattr` 失败或二次复核未关闭 `OPOST`/`ONLCR`，直接返回错误并回退管道。
pub(super) fn configure_slave_termios(slave_raw_fd: std::ffi::c_int) -> std::io::Result<()> {
    let mut termios = std::mem::MaybeUninit::<LinuxTermios>::zeroed();
    if unsafe { tcgetattr(slave_raw_fd, termios.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: tcgetattr 返回 0 表示结构体已由内核完整初始化
    let mut t = unsafe { termios.assume_init() };
    t.c_oflag &= !(OPOST_LINUX | ONLCR_LINUX);
    t.c_lflag &= !(ECHO_LINUX | ECHONL_LINUX | ISIG_LINUX);
    if unsafe { tcsetattr(slave_raw_fd, TCSANOW_LINUX, &t) } != 0 {
        return Err(std::io::Error::last_os_error());
    }

    let mut verified = std::mem::MaybeUninit::<LinuxTermios>::zeroed();
    if unsafe { tcgetattr(slave_raw_fd, verified.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: 二次 tcgetattr 返回 0 表示结构体已完整初始化
    let actual = unsafe { verified.assume_init() };
    if (actual.c_oflag & (OPOST_LINUX | ONLCR_LINUX)) != 0 {
        return Err(std::io::Error::other(
            "Linux PTY slave 未能关闭 OPOST/ONLCR 输出换行转换，已回退管道",
        ));
    }
    Ok(())
}

/// 分配一对独立的 Linux 伪终端（`master`, `slave`），两端均原子关闭控制终端关联并启用 `O_CLOEXEC`，
/// 强制关闭 slave 输出换行转换，任何配置失败均自动关闭 PTY 并由外层回退原有管道。
pub(super) fn open_stderr_pty_pair() -> std::io::Result<(std::fs::File, std::fs::File)> {
    let master_fd = open_pty_master_atomic_cloexec()?;
    if unsafe { grantpt(master_fd.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { unlockpt(master_fd.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }

    let mut name_buf = [0u8; 256];
    let rc = unsafe {
        ptsname_r(
            master_fd.as_raw_fd(),
            name_buf.as_mut_ptr().cast::<std::ffi::c_char>(),
            name_buf.len(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc));
    }
    if !name_buf.contains(&0) {
        return Err(std::io::Error::other(
            "ptsname_r 返回的伪终端设备路径缺少 NUL 终止符",
        ));
    }

    // SAFETY: name_buf 已确认包含 NUL 终止符，使用 O_NOCTTY | O_CLOEXEC 避免影响控制终端与子进程泄漏
    let slave_raw = unsafe {
        open(
            name_buf.as_ptr().cast::<std::ffi::c_char>(),
            O_RDWR_LINUX | O_NOCTTY_LINUX | O_CLOEXEC_LINUX,
        )
    };
    if slave_raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: slave_raw 为刚成功打开且独占所有的有效文件描述符
    let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };

    // 强制关闭输出换行转换；失败时自动释放 OwnedFd 并由外层回退原有管道
    configure_slave_termios(slave_fd.as_raw_fd())?;

    let winsize = LinuxWinSize {
        ws_row: 24,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCSWINSZ_LINUX (0x5414) 仅从用户态读取 struct winsize，绝不写入调用方内存
    if unsafe {
        ioctl(
            slave_fd.as_raw_fd(),
            TIOCSWINSZ_LINUX,
            &winsize as *const LinuxWinSize,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }

    let flags = unsafe { fcntl(master_fd.as_raw_fd(), F_GETFL_LINUX) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe {
        fcntl(
            master_fd.as_raw_fd(),
            F_SETFL_LINUX,
            flags | O_NONBLOCK_LINUX,
        )
    } < 0
    {
        return Err(std::io::Error::last_os_error());
    }

    Ok((
        std::fs::File::from(master_fd),
        std::fs::File::from(slave_fd),
    ))
}

struct LinuxPtyMasterIo {
    raw_fd: std::ffi::c_int,
}

impl PtyMasterIo for LinuxPtyMasterIo {
    fn poll_master(&mut self, timeout_ms: i32) -> PtyPollOutcome {
        let mut pfd = LinuxPollFd {
            fd: self.raw_fd,
            events: POLLIN_LINUX,
            revents: 0,
        };
        // SAFETY: pfd 指向合法单元素 pollfd 结构体
        let ready = unsafe { poll(&mut pfd, 1, timeout_ms) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR_LINUX) {
                return PtyPollOutcome::Interrupted;
            }
            return PtyPollOutcome::Error(err);
        }
        if ready == 0 {
            return PtyPollOutcome::Timeout;
        }
        PtyPollOutcome::Ready(PtyPollEvents {
            readable: (pfd.revents & POLLIN_LINUX) != 0,
            hangup: (pfd.revents & POLLHUP_LINUX) != 0,
            error: (pfd.revents & POLLERR_LINUX) != 0,
            invalid: (pfd.revents & POLLNVAL_LINUX) != 0,
        })
    }

    fn read_master(&mut self, buf: &mut [u8]) -> PtyReadOutcome {
        // SAFETY: raw_fd 在 master_file 生命周期内有效，buf 为合法可写切片
        let n = unsafe { read(self.raw_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            return PtyReadOutcome::Bytes(n as usize);
        }
        if n == 0 {
            return PtyReadOutcome::Eof;
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(EINTR_LINUX) => PtyReadOutcome::Interrupted,
            // Linux PTY 在全部 slave 关闭后返回 EIO，按合法 EOF 处理
            Some(EIO_LINUX) => PtyReadOutcome::Eio,
            Some(EAGAIN_LINUX) => PtyReadOutcome::WouldBlock,
            _ => PtyReadOutcome::Error(err),
        }
    }

    fn backoff_after_unconfirmed_eagain(&mut self) {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

struct PtyStopOnDrop {
    stop_flag: Arc<AtomicBool>,
}

impl Drop for PtyStopOnDrop {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
    }
}

/// 在专用线程中流式消费 Linux PTY master 描述符字节块，严守真实 EOF / EIO 语义，
/// `POLLHUP`/`POLLERR`+`EAGAIN` 绝不伪造 EOF。
pub(super) fn spawn_pty_stream_consumer<F>(
    master_file: std::fs::File,
    mut slave_hold: Option<std::fs::File>,
    on_chunk: F,
    eof_flag: Arc<AtomicBool>,
    failed_flag: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<std::io::Result<()>>
where
    F: FnMut(&[u8]) + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);
    let thread_eof = Arc::clone(&eof_flag);
    let thread_failed = Arc::clone(&failed_flag);

    let spawn_res = std::thread::Builder::new()
        .name("turret-linux-pty-stderr".to_string())
        .spawn(move || {
            let mut io = LinuxPtyMasterIo {
                raw_fd: master_file.as_raw_fd(),
            };
            let outcome = consume_pty_master_loop(
                &mut io,
                on_chunk,
                || {
                    drop(slave_hold.take());
                },
                PtyConsumerContext {
                    stop_flag: &thread_stop,
                    eof_flag: &thread_eof,
                    failed_flag: &thread_failed,
                    config: PtyConsumerConfig::default(),
                },
            );
            drop(slave_hold);
            drop(master_file);
            let _ = tx.send(outcome);
        });

    match spawn_res {
        Ok(_join_handle) => {
            let abort_guard = TaskAbortGuard::new(eof_flag, Arc::clone(&failed_flag));
            let stop_guard = PtyStopOnDrop { stop_flag };
            tokio::spawn(async move {
                let _stop = stop_guard;
                let result = match rx.await {
                    Ok(res) => res,
                    Err(_) => {
                        failed_flag.store(true, Ordering::Release);
                        Err(std::io::Error::other(
                            "Linux PTY stderr 读取线程在汇报 EOF 前意外退出",
                        ))
                    }
                };
                abort_guard.mark_completed();
                result
            })
        }
        Err(err) => {
            failed_flag.store(true, Ordering::Release);
            tokio::spawn(async move {
                Err(std::io::Error::new(
                    err.kind(),
                    format!("启动 Linux PTY stderr 读取线程失败: {err}"),
                ))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ffi::TIOCGWINSZ_LINUX;
    use super::*;

    #[test]
    fn linux_pty_winsize_ioctl_constants_and_roundtrip() {
        assert_eq!(
            TIOCSWINSZ_LINUX, 0x5414,
            "Linux TIOCSWINSZ 请求值必须为 0x5414，不能误写成读取方向 TIOCGWINSZ (0x5413)"
        );
        assert_eq!(
            TIOCGWINSZ_LINUX, 0x5413,
            "Linux TIOCGWINSZ 请求值必须为 0x5413"
        );

        let (_master, slave) = open_stderr_pty_pair().expect("分配 Linux stderr PTY 对必须成功");
        let mut actual = std::mem::MaybeUninit::<LinuxWinSize>::zeroed();
        // SAFETY: TIOCGWINSZ_LINUX (0x5413) 将内核窗口尺寸写入独立可变缓冲区 actual
        let rc = unsafe { ioctl(slave.as_raw_fd(), TIOCGWINSZ_LINUX, actual.as_mut_ptr()) };
        assert_eq!(rc, 0, "通过 TIOCGWINSZ 读回 Linux PTY 窗口尺寸必须成功");
        // SAFETY: ioctl 返回 0 表示结构体已由内核完整写入
        let actual = unsafe { actual.assume_init() };
        assert_eq!(actual.ws_row, 24, "Linux PTY 窗口行数必须生效为 24");
        assert_eq!(actual.ws_col, 120, "Linux PTY 窗口列数必须生效为 120");
    }
}
