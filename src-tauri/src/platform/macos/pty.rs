//! macOS 克隆子进程 stderr 伪终端（PTY）分配与流式消费（原子 O_CLOEXEC、原始字节保真、真实 EOF 语义与安全中止）

use super::super::process_termination::TaskAbortGuard;
use super::ffi::{
    fcntl, grantpt, ioctl, open, poll, posix_openpt, ptsname_r, read, tcgetattr, tcsetattr,
    unlockpt, DarwinPollFd, DarwinTermios, DarwinWinSize, EAGAIN_DARWIN, ECHONL_DARWIN,
    ECHO_DARWIN, EINTR_DARWIN, EINVAL_DARWIN, EIO_DARWIN, FD_CLOEXEC_DARWIN, F_GETFD_DARWIN,
    F_GETFL_DARWIN, F_SETFL_DARWIN, ISIG_DARWIN, ONLCR_DARWIN, OPOST_DARWIN, O_CLOEXEC_DARWIN,
    O_NOCTTY_DARWIN, O_NONBLOCK_DARWIN, O_RDWR_DARWIN, POLLERR_DARWIN, POLLHUP_DARWIN,
    POLLIN_DARWIN, POLLNVAL_DARWIN, TCSANOW_DARWIN, TIOCSWINSZ_DARWIN,
};
use super::pty_consumer::{
    consume_pty_master_loop, PtyConsumerConfig, PtyConsumerContext, PtyMasterIo, PtyPollEvents,
    PtyPollOutcome, PtyReadOutcome,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 以原子 `O_CLOEXEC` 方式打开 macOS PTY master 描述符，消除打开与 `fcntl(F_SETFD)` 之间的多线程继承窗口：
/// - 优先直接调用 `posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC)`（现代 macOS XNU 内核原生原子支持）；
/// - 若旧版系统对 `posix_openpt` 的 `O_CLOEXEC` 标志返回 `EINVAL`，立即回退为原子 `open("/dev/ptmx", O_RDWR | O_NOCTTY | O_CLOEXEC)`；
/// - 随后使用 `fcntl(F_GETFD)` 复核 `FD_CLOEXEC` 确已由内核原子置位，若未生效直接报错回退管道。
fn open_pty_master_atomic_cloexec() -> std::io::Result<OwnedFd> {
    let flags = O_RDWR_DARWIN | O_NOCTTY_DARWIN | O_CLOEXEC_DARWIN;
    // SAFETY: posix_openpt 为 POSIX 标准接口，传入合法 Darwin O_* 标志组合
    let raw = unsafe { posix_openpt(flags) };
    let master_fd = if raw >= 0 {
        // SAFETY: raw 为刚打开且独占所有的有效文件描述符
        unsafe { OwnedFd::from_raw_fd(raw) }
    } else {
        let first_err = std::io::Error::last_os_error();
        if first_err.raw_os_error() != Some(EINVAL_DARWIN) {
            return Err(first_err);
        }
        const PTMX_PATH: &[u8] = b"/dev/ptmx\0";
        // SAFETY: PTMX_PATH 为 NUL 终止静态常量路径，使用 open(2) 原子带 O_CLOEXEC 避免竞态窗口
        let fallback_raw = unsafe { open(PTMX_PATH.as_ptr().cast::<std::ffi::c_char>(), flags) };
        if fallback_raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fallback_raw 为刚打开且独占所有的有效文件描述符
        unsafe { OwnedFd::from_raw_fd(fallback_raw) }
    };

    // 复核内核确实已原子置位 FD_CLOEXEC，严禁在打开后存在可被并发子进程继承的空窗
    let fd_flags = unsafe { fcntl(master_fd.as_raw_fd(), F_GETFD_DARWIN) };
    if fd_flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (fd_flags & FD_CLOEXEC_DARWIN) == 0 {
        return Err(std::io::Error::other(
            "macOS PTY master 未能原子启用 FD_CLOEXEC，已放弃 PTY 并回退管道",
        ));
    }
    Ok(master_fd)
}

/// 关闭 macOS PTY slave 输出后处理（`OPOST` 与 `ONLCR`）及回显/信号解释，确保 Git stderr 逐字节保真；
/// 若 `tcgetattr`、`tcsetattr` 失败或二次复核未生效，直接返回错误以关闭 PTY 并安全回退原有管道。
pub(super) fn configure_slave_termios(slave_raw_fd: std::ffi::c_int) -> std::io::Result<()> {
    let mut termios = std::mem::MaybeUninit::<DarwinTermios>::zeroed();
    if unsafe { tcgetattr(slave_raw_fd, termios.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: tcgetattr 返回 0 表示结构体已由内核完整初始化
    let mut t = unsafe { termios.assume_init() };
    t.c_oflag &= !(OPOST_DARWIN | ONLCR_DARWIN);
    t.c_lflag &= !(ECHO_DARWIN | ECHONL_DARWIN | ISIG_DARWIN);
    if unsafe { tcsetattr(slave_raw_fd, TCSANOW_DARWIN, &t) } != 0 {
        return Err(std::io::Error::last_os_error());
    }

    // POSIX tcsetattr 允许部分生效仍返回 0，必须二次读取确认输出换行转换确实已关闭
    let mut verified = std::mem::MaybeUninit::<DarwinTermios>::zeroed();
    if unsafe { tcgetattr(slave_raw_fd, verified.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: 二次 tcgetattr 返回 0 表示结构体已完整初始化
    let actual = unsafe { verified.assume_init() };
    if (actual.c_oflag & (OPOST_DARWIN | ONLCR_DARWIN)) != 0 {
        return Err(std::io::Error::other(
            "macOS PTY slave 未能关闭 OPOST/ONLCR 输出换行转换，已回退管道",
        ));
    }
    Ok(())
}

/// 分配一对独立的 macOS 伪终端（`master`, `slave`），两端均原子关闭控制终端关联并启用 `O_CLOEXEC`：
/// - `slave` 供子进程仅绑定 stderr（满足 `isatty(2)` 触发 Git `Unpacking objects` 实时进度）；
/// - `slave` 强制关闭 `OPOST` / `ONLCR` / `ECHO` / `ISIG` 并设置标准窗口尺寸，配置失败时关闭 PTY 并返回错误回退管道；
/// - `master` 设为非阻塞模式供专用读取线程流式消费。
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
            O_RDWR_DARWIN | O_NOCTTY_DARWIN | O_CLOEXEC_DARWIN,
        )
    };
    if slave_raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: slave_raw 为刚成功打开且独占所有的有效文件描述符
    let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };

    // 强制关闭输出换行转换；失败时自动释放 OwnedFd 并由外层回退原有管道
    configure_slave_termios(slave_fd.as_raw_fd())?;

    let winsize = DarwinWinSize {
        ws_row: 24,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCSWINSZ_DARWIN (0x8008_7467) 仅从用户态读取 struct winsize，绝不写入调用方内存
    if unsafe {
        ioctl(
            slave_fd.as_raw_fd(),
            TIOCSWINSZ_DARWIN,
            &winsize as *const DarwinWinSize,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }

    // 将 master 切换为非阻塞模式以配合 poll 轮询与可中止退出
    let flags = unsafe { fcntl(master_fd.as_raw_fd(), F_GETFL_DARWIN) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe {
        fcntl(
            master_fd.as_raw_fd(),
            F_SETFL_DARWIN,
            flags | O_NONBLOCK_DARWIN,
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

struct DarwinPtyMasterIo {
    raw_fd: std::ffi::c_int,
}

impl PtyMasterIo for DarwinPtyMasterIo {
    fn poll_master(&mut self, timeout_ms: i32) -> PtyPollOutcome {
        let mut pfd = DarwinPollFd {
            fd: self.raw_fd,
            events: POLLIN_DARWIN,
            revents: 0,
        };
        // SAFETY: pfd 指向合法单元素 pollfd 结构体
        let ready = unsafe { poll(&mut pfd, 1, timeout_ms) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR_DARWIN) {
                return PtyPollOutcome::Interrupted;
            }
            return PtyPollOutcome::Error(err);
        }
        if ready == 0 {
            return PtyPollOutcome::Timeout;
        }
        PtyPollOutcome::Ready(PtyPollEvents {
            readable: (pfd.revents & POLLIN_DARWIN) != 0,
            hangup: (pfd.revents & POLLHUP_DARWIN) != 0,
            error: (pfd.revents & POLLERR_DARWIN) != 0,
            invalid: (pfd.revents & POLLNVAL_DARWIN) != 0,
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
            Some(EINTR_DARWIN) => PtyReadOutcome::Interrupted,
            // POSIX PTY 在全部 slave 关闭后可能返回 EIO，按合法 EOF 处理
            Some(EIO_DARWIN) => PtyReadOutcome::Eio,
            Some(EAGAIN_DARWIN) => PtyReadOutcome::WouldBlock,
            _ => PtyReadOutcome::Error(err),
        }
    }

    fn backoff_after_unconfirmed_eagain(&mut self) {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// 异步中止时同步唤醒并停止专用 PTY 读取线程的守卫
struct PtyStopOnDrop {
    stop_flag: Arc<AtomicBool>,
}

impl Drop for PtyStopOnDrop {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
    }
}

/// 在专用线程中流式消费 macOS PTY master 描述符字节块：
/// - 在首次非阻塞排空后再释放 `slave_hold`，防止极短命子进程先退出导致内核冲刷未读诊断字节；
/// - 仅将真实 `read() == 0` 或平台合法 `EIO` 视为 EOF，`POLLHUP`/`POLLERR`+`EAGAIN` 绝不伪造 EOF；
/// - 配合 `TaskAbortGuard` 与 `stop_flag`，异步任务被取消时可靠终止线程并回收描述符。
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
        .name("turret-macos-pty-stderr".to_string())
        .spawn(move || {
            let mut io = DarwinPtyMasterIo {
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
                            "macOS PTY stderr 读取线程在汇报 EOF 前意外退出",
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
                    format!("启动 macOS PTY stderr 读取线程失败: {err}"),
                ))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ffi::TIOCGWINSZ_DARWIN;
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn macos_pty_master_and_slave_have_atomic_fd_cloexec_and_reject_non_tty_termios() {
        let (master, slave) = open_stderr_pty_pair().expect("分配 macOS stderr PTY 对必须成功");
        let mut actual_winsize = std::mem::MaybeUninit::<DarwinWinSize>::zeroed();
        // SAFETY: TIOCGWINSZ_DARWIN 将内核窗口尺寸写入独立可变缓冲区 actual_winsize
        let winsize_rc = unsafe {
            ioctl(
                slave.as_raw_fd(),
                TIOCGWINSZ_DARWIN,
                actual_winsize.as_mut_ptr(),
            )
        };
        assert_eq!(
            winsize_rc, 0,
            "通过 TIOCGWINSZ 读回 macOS PTY 窗口尺寸必须成功"
        );
        // SAFETY: ioctl 返回 0 表示结构体已由内核完整写入
        let actual_winsize = unsafe { actual_winsize.assume_init() };
        assert_eq!(actual_winsize.ws_row, 24, "macOS PTY 窗口行数必须生效为 24");
        assert_eq!(
            actual_winsize.ws_col, 120,
            "macOS PTY 窗口列数必须生效为 120"
        );
        let master_flags = unsafe { fcntl(master.as_raw_fd(), F_GETFD_DARWIN) };
        let slave_flags = unsafe { fcntl(slave.as_raw_fd(), F_GETFD_DARWIN) };
        assert!(master_flags >= 0, "读取 master FD_CLOEXEC 标志不应失败");
        assert!(slave_flags >= 0, "读取 slave FD_CLOEXEC 标志不应失败");
        assert_ne!(
            master_flags & FD_CLOEXEC_DARWIN,
            0,
            "PTY master 必须已原子启用 FD_CLOEXEC"
        );
        assert_ne!(
            slave_flags & FD_CLOEXEC_DARWIN,
            0,
            "PTY slave 必须已原子启用 FD_CLOEXEC"
        );

        // 对非终端文件调用 configure_slave_termios 必须返回 Err，严禁静默忽略
        let tmp = super::super::super::ExclusiveTempDir::new_or_panic("turret-macos-termios-err");
        let regular_path = tmp.path().join("plain.txt");
        let regular_file = std::fs::File::create(&regular_path).expect("创建临时常规文件必须成功");
        let err = configure_slave_termios(regular_file.as_raw_fd())
            .expect_err("常规文件不是 TTY，configure_slave_termios 必须失败并触发管道回退");
        assert!(
            err.raw_os_error().is_some(),
            "termios 配置失败应保留底层系统错误码"
        );
    }

    #[test]
    fn macos_pty_master_not_inherited_by_concurrently_spawned_children() {
        // 多线程并发高频打开/关闭 PTY 与并发 spawn 子进程，校验每个子进程可见 /dev/fd 中均不存在泄漏的额外非标准描述符
        let barrier = Arc::new(Barrier::new(2));
        let stop = Arc::new(AtomicBool::new(false));
        let b1 = Arc::clone(&barrier);
        let s1 = Arc::clone(&stop);

        let opener = std::thread::spawn(move || {
            b1.wait();
            let mut opened = 0usize;
            while !s1.load(Ordering::Acquire) && opened < 80 {
                if let Ok((master, slave)) = open_stderr_pty_pair() {
                    let fd_flags = unsafe { fcntl(master.as_raw_fd(), F_GETFD_DARWIN) };
                    assert_ne!(
                        fd_flags & FD_CLOEXEC_DARWIN,
                        0,
                        "并发打开的 PTY master 必须始终带 FD_CLOEXEC"
                    );
                    opened += 1;
                    drop(slave);
                    drop(master);
                }
            }
            opened
        });

        barrier.wait();
        let mut child_checks = 0usize;
        for _ in 0..20 {
            // 显式挂载 pre_exec 强制走与生产受监管进程一致的 fork+exec 路径（绕开 posix_spawn 的 CLOEXEC_DEFAULT），
            // 并在子进程中核对 /dev/fd 不存在任何大于 2 的已继承字符设备（PTY master/slave）描述符
            use std::os::unix::process::CommandExt;
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.arg("-c")
                .arg("for f in /dev/fd/*; do b=$(basename \"$f\"); [ \"$b\" -gt 2 ] && [ -c \"$f\" ] && echo \"$b\"; done; exit 0")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            // SAFETY: 仅空操作返回 Ok(())，确保走 fork+exec 路径以真实检验 FD_CLOEXEC 原子性
            unsafe {
                cmd.pre_exec(|| Ok(()));
            }
            let out = cmd.output().expect("并发启动检查子进程必须成功");
            assert!(out.status.success(), "子进程检查脚本必须成功退出");
            let leaked = String::from_utf8_lossy(&out.stdout).trim().to_string();
            assert!(
                leaked.is_empty(),
                "并发 fork+exec 启动的子进程不应继承任何字符设备（PTY master/slave）fd，实际发现: {leaked}"
            );
            child_checks += 1;
        }

        stop.store(true, Ordering::Release);
        let opened_count = opener.join().expect("并发 PTY 打开线程不应 panic");
        assert!(opened_count > 0, "并发 PTY 打开线程应至少完成一次分配");
        assert_eq!(child_checks, 20, "应完成全部 20 次并发子进程继承检查");
    }

    #[test]
    fn macos_pty_consumer_abort_marks_failed_and_never_fabricates_eof() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("构建 Tokio 测试运行时必须成功");
        rt.block_on(async {
            let (master, slave) = open_stderr_pty_pair().expect("分配 PTY 对必须成功");
            let eof_flag = Arc::new(AtomicBool::new(false));
            let failed_flag = Arc::new(AtomicBool::new(false));
            let handle = spawn_pty_stream_consumer(
                master,
                None,
                |_chunk| {},
                Arc::clone(&eof_flag),
                Arc::clone(&failed_flag),
            );
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            handle.abort();
            let join_res = handle.await;
            assert!(join_res.is_err(), "abort 后的异步读取任务应返回取消错误");
            assert!(
                !eof_flag.load(Ordering::Acquire),
                "abort 后未观测真实 EOF 时严禁置位 eof_flag"
            );
            assert!(
                failed_flag.load(Ordering::Acquire),
                "abort 后必须置位 failed_flag 以保持三态退出未确认"
            );
            drop(slave);
        });
    }
}
