//! 跨平台 POSIX PTY master 流式消费状态机（无平台条件编译分支，供 macOS/Linux 适配层共用并支持确定性异常注入测试）。
//!
//! 关键退出证据约束（P1-01 / P0-04）：
//! - 仅将真实 `read() == 0` 或符合平台语义的 master `EIO`（全部 slave 关闭）认定为真实 EOF；
//! - 绝不把 `POLLHUP`/`POLLERR` 叠加 `EAGAIN` 推断为 EOF，避免提前结束 stderr 采集或向三态退出确认提供虚假 EOF 信号；
//! - 出现挂起后继续非阻塞排空内核缓冲；若持续陷入无法确认的异常读取状态（如持续 `POLLERR` 或 `POLLHUP` + `EAGAIN`），
//!   显式标记读取失败并返回错误，使进程树退出确认保持 `StartedExitUnconfirmed`。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 单次 `poll(2)` 就绪事件摘要
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PtyPollEvents {
    pub(crate) readable: bool,
    pub(crate) hangup: bool,
    pub(crate) error: bool,
    pub(crate) invalid: bool,
}

/// 单次 `poll(2)` 轮询结果抽象
#[derive(Debug)]
pub(crate) enum PtyPollOutcome {
    Ready(PtyPollEvents),
    Timeout,
    Interrupted,
    Error(std::io::Error),
}

/// 单次非阻塞 `read(2)` 结果抽象
#[derive(Debug)]
pub(crate) enum PtyReadOutcome {
    Bytes(usize),
    Eof,
    Eio,
    WouldBlock,
    Interrupted,
    Error(std::io::Error),
}

/// PTY master 底层 I/O 操作抽象（生产由 macOS/Linux 系统调用实现，测试可确定性注入任意事件序列）
pub(crate) trait PtyMasterIo {
    fn poll_master(&mut self, timeout_ms: i32) -> PtyPollOutcome;
    fn read_master(&mut self, buf: &mut [u8]) -> PtyReadOutcome;
    fn backoff_after_unconfirmed_eagain(&mut self);
}

/// PTY master 消费循环参数
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PtyConsumerConfig {
    /// 单次 `poll` 等待超时（毫秒），保证取消时可快速感知 `stop_flag`
    pub(crate) poll_timeout_ms: i32,
    /// `POLLHUP` 下连续无数据 `EAGAIN` 允许的最大确认重试次数；超过上限仍未观测到真实 `0`/`EIO` 时按读取失败收口，严禁伪造 EOF
    pub(crate) max_unconfirmed_hangup_eagain: u32,
    /// `POLLERR` 下连续无数据 `EAGAIN` 允许的最大确认重试次数；超过上限按读取失败收口，严禁伪造 EOF
    pub(crate) max_unconfirmed_error_eagain: u32,
}

impl Default for PtyConsumerConfig {
    fn default() -> Self {
        Self {
            poll_timeout_ms: 50,
            max_unconfirmed_hangup_eagain: 25,
            max_unconfirmed_error_eagain: 8,
        }
    }
}

/// PTY master 消费循环运行上下文（收敛原子控制标志与轮询策略参数，避免多参数签名）
pub(crate) struct PtyConsumerContext<'a> {
    pub(crate) stop_flag: &'a Arc<AtomicBool>,
    pub(crate) eof_flag: &'a Arc<AtomicBool>,
    pub(crate) failed_flag: &'a Arc<AtomicBool>,
    pub(crate) config: PtyConsumerConfig,
}

/// 在专用线程或单测中驱动 PTY master 非阻塞流式读取循环：
/// - 启动时先执行一轮非阻塞初始排空，再触发 `on_initial_drain_done`（释放父进程短暂持有的 `slave_hold`，防短命子进程先退出丢字节）；
/// - 仅在观测到真实 `PtyReadOutcome::Eof`（`read() == 0`）或 `PtyReadOutcome::Eio`（全部 slave 关闭）时置位 `eof_flag`；
/// - 任何未观测到真实 EOF 的退出路径（包括 `stop_flag` 中止、真实读取错误、`POLLNVAL` 及持续异常 `POLLHUP`/`POLLERR`+`EAGAIN`）
///   均严格置位 `failed_flag`，绝不置位 `eof_flag`。
pub(crate) fn consume_pty_master_loop<IO, F, D>(
    io: &mut IO,
    mut on_chunk: F,
    mut on_initial_drain_done: D,
    ctx: PtyConsumerContext<'_>,
) -> std::io::Result<()>
where
    IO: PtyMasterIo,
    F: FnMut(&[u8]),
    D: FnMut(),
{
    let PtyConsumerContext {
        stop_flag,
        eof_flag,
        failed_flag,
        config,
    } = ctx;
    struct ThreadFailGuard<'a> {
        failed_flag: &'a Arc<AtomicBool>,
        saw_eof: bool,
    }

    impl Drop for ThreadFailGuard<'_> {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag.store(true, Ordering::Release);
            }
        }
    }

    let mut guard = ThreadFailGuard {
        failed_flag,
        saw_eof: false,
    };
    let mut buf = [0u8; 8192];

    // 1. 初始非阻塞排空：在释放父进程侧 `slave_hold` 前先读出已写入内核队列的字节（消除短命子进程先退出导致丢尾部的竞态）
    loop {
        if stop_flag.load(Ordering::Acquire) {
            on_initial_drain_done();
            return Ok(());
        }
        match io.read_master(&mut buf) {
            PtyReadOutcome::Bytes(n) if n > 0 => {
                on_chunk(&buf[..n]);
            }
            PtyReadOutcome::Bytes(_) | PtyReadOutcome::Eof | PtyReadOutcome::Eio => {
                on_initial_drain_done();
                guard.saw_eof = true;
                eof_flag.store(true, Ordering::Release);
                return Ok(());
            }
            PtyReadOutcome::Interrupted => continue,
            PtyReadOutcome::WouldBlock => break,
            PtyReadOutcome::Error(err) => {
                on_initial_drain_done();
                failed_flag.store(true, Ordering::Release);
                return Err(err);
            }
        }
    }
    on_initial_drain_done();

    let mut consecutive_hangup_eagain = 0u32;
    let mut consecutive_error_eagain = 0u32;

    // 2. 主循环：持续 poll 并尽量读尽内核缓冲，直到真正观测到 EOF / EIO 或读取失败
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return Ok(());
        }

        let events = match io.poll_master(config.poll_timeout_ms) {
            PtyPollOutcome::Interrupted => continue,
            PtyPollOutcome::Timeout => {
                // 正常超时说明当前并非持续错误/挂起自旋，重置异常计数
                consecutive_hangup_eagain = 0;
                consecutive_error_eagain = 0;
                continue;
            }
            PtyPollOutcome::Error(err) => {
                failed_flag.store(true, Ordering::Release);
                return Err(err);
            }
            PtyPollOutcome::Ready(events) => events,
        };

        if events.invalid {
            failed_flag.store(true, Ordering::Release);
            return Err(std::io::Error::other(
                "PTY master 文件描述符无效（POLLNVAL）",
            ));
        }

        let mut drained_any = false;
        loop {
            match io.read_master(&mut buf) {
                PtyReadOutcome::Bytes(n) if n > 0 => {
                    drained_any = true;
                    consecutive_hangup_eagain = 0;
                    consecutive_error_eagain = 0;
                    on_chunk(&buf[..n]);
                    if stop_flag.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    continue;
                }
                PtyReadOutcome::Bytes(_) | PtyReadOutcome::Eof | PtyReadOutcome::Eio => {
                    guard.saw_eof = true;
                    eof_flag.store(true, Ordering::Release);
                    return Ok(());
                }
                PtyReadOutcome::Interrupted => continue,
                PtyReadOutcome::WouldBlock => {
                    if drained_any {
                        // 本轮已读尽当前缓冲，回到外层继续等待更多数据或真实 EOF/EIO
                        break;
                    }
                    if events.error {
                        consecutive_error_eagain = consecutive_error_eagain.saturating_add(1);
                        if consecutive_error_eagain >= config.max_unconfirmed_error_eagain.max(1) {
                            failed_flag.store(true, Ordering::Release);
                            return Err(std::io::Error::other(
                                "PTY master 持续处于 POLLERR 且读取返回 EAGAIN，无法确认真实 EOF",
                            ));
                        }
                        io.backoff_after_unconfirmed_eagain();
                    } else if events.hangup {
                        consecutive_hangup_eagain = consecutive_hangup_eagain.saturating_add(1);
                        if consecutive_hangup_eagain >= config.max_unconfirmed_hangup_eagain.max(1)
                        {
                            failed_flag.store(true, Ordering::Release);
                            return Err(std::io::Error::other(
                                "PTY master 持续处于 POLLHUP 且读取返回 EAGAIN，未观测到真实 EOF 或 EIO",
                            ));
                        }
                        io.backoff_after_unconfirmed_eagain();
                    } else {
                        // 无挂起/错误事件时的虚假可读唤醒：清零异常计数并继续轮询
                        consecutive_hangup_eagain = 0;
                        consecutive_error_eagain = 0;
                    }
                    break;
                }
                PtyReadOutcome::Error(err) => {
                    failed_flag.store(true, Ordering::Release);
                    return Err(err);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct ScriptedPtyIo {
        polls: VecDeque<PtyPollOutcome>,
        reads: VecDeque<ScriptedRead>,
        backoff_calls: u32,
    }

    enum ScriptedRead {
        Bytes(Vec<u8>),
        Eof,
        Eio,
        WouldBlock,
        Interrupted,
        Error(std::io::ErrorKind),
    }

    impl PtyMasterIo for ScriptedPtyIo {
        fn poll_master(&mut self, _timeout_ms: i32) -> PtyPollOutcome {
            self.polls.pop_front().unwrap_or(PtyPollOutcome::Timeout)
        }

        fn read_master(&mut self, buf: &mut [u8]) -> PtyReadOutcome {
            match self.reads.pop_front().unwrap_or(ScriptedRead::WouldBlock) {
                ScriptedRead::Bytes(data) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    PtyReadOutcome::Bytes(n)
                }
                ScriptedRead::Eof => PtyReadOutcome::Eof,
                ScriptedRead::Eio => PtyReadOutcome::Eio,
                ScriptedRead::WouldBlock => PtyReadOutcome::WouldBlock,
                ScriptedRead::Interrupted => PtyReadOutcome::Interrupted,
                ScriptedRead::Error(kind) => {
                    PtyReadOutcome::Error(std::io::Error::new(kind, "注入的读取错误"))
                }
            }
        }

        fn backoff_after_unconfirmed_eagain(&mut self) {
            self.backoff_calls += 1;
        }
    }

    #[test]
    fn pty_hangup_with_consecutive_eagain_followed_by_data_drains_all_bytes_before_real_eof() {
        // 挂起（POLLHUP）叠加连续 5 次 EAGAIN 后仍有数据块，随后才返回真实 read() == 0：
        // 绝不得在第 3 次 EAGAIN 时提前判定 EOF，必须完整读尽全部数据后再确认 EOF。
        let hup = PtyPollEvents {
            readable: false,
            hangup: true,
            error: false,
            invalid: false,
        };
        let mut io = ScriptedPtyIo {
            polls: VecDeque::from([
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
            ]),
            reads: VecDeque::from([
                ScriptedRead::WouldBlock, // 初始排空
                ScriptedRead::WouldBlock, // 第 1 次 POLLHUP + EAGAIN
                ScriptedRead::WouldBlock, // 第 2 次 POLLHUP + EAGAIN
                ScriptedRead::WouldBlock, // 第 3 次 POLLHUP + EAGAIN（旧实现此处已误判 EOF）
                ScriptedRead::WouldBlock, // 第 4 次 POLLHUP + EAGAIN
                ScriptedRead::WouldBlock, // 第 5 次 POLLHUP + EAGAIN
                ScriptedRead::Bytes(b"Unpacking objects:  50% (32/63)\r".to_vec()),
                ScriptedRead::Bytes(b"Unpacking objects: 100% (63/63), done.\n".to_vec()),
                ScriptedRead::Eof,
            ]),
            backoff_calls: 0,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let mut collected = Vec::new();
        let mut initial_drain_called = false;

        let res = consume_pty_master_loop(
            &mut io,
            |chunk| collected.extend_from_slice(chunk),
            || initial_drain_called = true,
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof,
                failed_flag: &failed,
                config: PtyConsumerConfig {
                    poll_timeout_ms: 10,
                    max_unconfirmed_hangup_eagain: 10,
                    max_unconfirmed_error_eagain: 4,
                },
            },
        );

        assert!(
            res.is_ok(),
            "挂起后连续 EAGAIN 随后出现数据与真实 EOF 应正常收敛: {res:?}"
        );
        assert!(initial_drain_called, "必须触发初始排空完成回调");
        assert!(
            eof.load(Ordering::Acquire),
            "观测到真实 read()==0 后必须置位 eof_flag"
        );
        assert!(
            !failed.load(Ordering::Acquire),
            "正常观测到真实 EOF 时不应置位 failed_flag"
        );
        assert_eq!(io.backoff_calls, 5, "前 5 次无数据挂起 EAGAIN 应执行退避");
        assert_eq!(
            collected, b"Unpacking objects:  50% (32/63)\rUnpacking objects: 100% (63/63), done.\n",
            "挂起后仍须完整读尽全部内核缓冲字节"
        );
    }

    #[test]
    fn pty_persistent_hangup_eagain_marks_read_failure_instead_of_fake_eof() {
        let hup = PtyPollEvents {
            readable: false,
            hangup: true,
            error: false,
            invalid: false,
        };
        let mut io = ScriptedPtyIo {
            polls: VecDeque::from([
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
            ]),
            reads: VecDeque::from([
                ScriptedRead::WouldBlock, // 初始排空
                ScriptedRead::WouldBlock,
                ScriptedRead::WouldBlock,
                ScriptedRead::WouldBlock,
                ScriptedRead::WouldBlock,
            ]),
            backoff_calls: 0,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));

        let res = consume_pty_master_loop(
            &mut io,
            |_| {},
            || {},
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof,
                failed_flag: &failed,
                config: PtyConsumerConfig {
                    poll_timeout_ms: 10,
                    max_unconfirmed_hangup_eagain: 4,
                    max_unconfirmed_error_eagain: 3,
                },
            },
        );

        assert!(
            res.is_err(),
            "持续 POLLHUP+EAGAIN 无法确认 EOF 时必须返回错误"
        );
        assert!(
            !eof.load(Ordering::Acquire),
            "持续 POLLHUP+EAGAIN 严禁伪造 eof_flag"
        );
        assert!(
            failed.load(Ordering::Acquire),
            "持续无法确认读取状态必须置位 failed_flag，保持退出未确认"
        );
    }

    #[test]
    fn pty_standalone_pollerr_does_not_fabricate_eof_and_fails_when_persistent() {
        // 场景 A：POLLERR 独立出现但随后仍有数据与真实 EIO -> 不得提前 EOF，完整读尽后由真实 EIO 收敛
        let standalone_err = PtyPollEvents {
            readable: false,
            hangup: false,
            error: true,
            invalid: false,
        };
        let mut io_recover = ScriptedPtyIo {
            polls: VecDeque::from([
                PtyPollOutcome::Ready(standalone_err),
                PtyPollOutcome::Ready(standalone_err),
                PtyPollOutcome::Ready(standalone_err),
            ]),
            reads: VecDeque::from([
                ScriptedRead::WouldBlock, // 初始排空
                ScriptedRead::WouldBlock, // 第 1 次 POLLERR + EAGAIN
                ScriptedRead::WouldBlock, // 第 2 次 POLLERR + EAGAIN
                ScriptedRead::Bytes(b"fatal: tail after pollerr".to_vec()),
                ScriptedRead::Eio,
            ]),
            backoff_calls: 0,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let mut collected = Vec::new();

        let recover_res = consume_pty_master_loop(
            &mut io_recover,
            |chunk| collected.extend_from_slice(chunk),
            || {},
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof,
                failed_flag: &failed,
                config: PtyConsumerConfig {
                    poll_timeout_ms: 10,
                    max_unconfirmed_hangup_eagain: 10,
                    max_unconfirmed_error_eagain: 4,
                },
            },
        );
        assert!(
            recover_res.is_ok(),
            "POLLERR 后读到真实数据与 EIO 应正常完成: {recover_res:?}"
        );
        assert!(eof.load(Ordering::Acquire), "真实 EIO 必须置位 eof_flag");
        assert!(
            !failed.load(Ordering::Acquire),
            "真实 EIO 不应置位 failed_flag"
        );
        assert_eq!(collected, b"fatal: tail after pollerr");

        // 场景 B：POLLERR 独立持续出现且读取始终 EAGAIN -> 绝不推断 EOF，必须标记读取失败
        let mut io_fail = ScriptedPtyIo {
            polls: VecDeque::from([
                PtyPollOutcome::Ready(standalone_err),
                PtyPollOutcome::Ready(standalone_err),
                PtyPollOutcome::Ready(standalone_err),
            ]),
            reads: VecDeque::from([
                ScriptedRead::WouldBlock,
                ScriptedRead::WouldBlock,
                ScriptedRead::WouldBlock,
                ScriptedRead::WouldBlock,
            ]),
            backoff_calls: 0,
        };
        let eof2 = Arc::new(AtomicBool::new(false));
        let failed2 = Arc::new(AtomicBool::new(false));
        let fail_res = consume_pty_master_loop(
            &mut io_fail,
            |_| {},
            || {},
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof2,
                failed_flag: &failed2,
                config: PtyConsumerConfig {
                    poll_timeout_ms: 10,
                    max_unconfirmed_hangup_eagain: 10,
                    max_unconfirmed_error_eagain: 3,
                },
            },
        );
        assert!(
            fail_res.is_err(),
            "独立 POLLERR 持续 EAGAIN 必须返回读取失败"
        );
        assert!(
            !eof2.load(Ordering::Acquire),
            "独立 POLLERR 严禁置位 eof_flag"
        );
        assert!(
            failed2.load(Ordering::Acquire),
            "独立 POLLERR 必须置位 failed_flag"
        );
    }

    #[test]
    fn pty_poll_timeout_resets_unconfirmed_eagain_counters() {
        let hup = PtyPollEvents {
            readable: false,
            hangup: true,
            error: false,
            invalid: false,
        };
        let mut io = ScriptedPtyIo {
            polls: VecDeque::from([
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Timeout,
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
                PtyPollOutcome::Ready(hup),
            ]),
            reads: VecDeque::from([
                ScriptedRead::WouldBlock, // 初始排空
                ScriptedRead::WouldBlock, // 计数 1
                ScriptedRead::WouldBlock, // 计数 2（紧接着 Timeout 清零）
                ScriptedRead::WouldBlock, // 计数 1
                ScriptedRead::WouldBlock, // 计数 2
                ScriptedRead::Interrupted,
                ScriptedRead::Bytes(b"after-timeout".to_vec()),
                ScriptedRead::Eof,
            ]),
            backoff_calls: 0,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let mut collected = Vec::new();

        let res = consume_pty_master_loop(
            &mut io,
            |chunk| collected.extend_from_slice(chunk),
            || {},
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof,
                failed_flag: &failed,
                config: PtyConsumerConfig {
                    poll_timeout_ms: 10,
                    max_unconfirmed_hangup_eagain: 3,
                    max_unconfirmed_error_eagain: 3,
                },
            },
        );
        assert!(
            res.is_ok(),
            "poll 超时应重置连续 EAGAIN 计数，避免累计误判失败: {res:?}"
        );
        assert!(eof.load(Ordering::Acquire), "真实 EOF 必须置位 eof_flag");
        assert!(!failed.load(Ordering::Acquire), "不应置位 failed_flag");
        assert_eq!(collected, b"after-timeout");
    }

    #[test]
    fn pty_read_io_error_and_pollnval_mark_failed_without_fabricating_eof() {
        let readable = PtyPollEvents {
            readable: true,
            hangup: false,
            error: false,
            invalid: false,
        };
        let mut io_err = ScriptedPtyIo {
            polls: VecDeque::from([PtyPollOutcome::Ready(readable)]),
            reads: VecDeque::from([
                ScriptedRead::WouldBlock,
                ScriptedRead::Error(std::io::ErrorKind::BrokenPipe),
            ]),
            backoff_calls: 0,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let res = consume_pty_master_loop(
            &mut io_err,
            |_| {},
            || {},
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof,
                failed_flag: &failed,
                config: PtyConsumerConfig::default(),
            },
        );
        assert!(res.is_err(), "底层读取返回非 EIO/EAGAIN 错误时必须返回 Err");
        assert!(!eof.load(Ordering::Acquire), "读取错误严禁置位 eof_flag");
        assert!(
            failed.load(Ordering::Acquire),
            "读取错误必须置位 failed_flag"
        );

        let invalid = PtyPollEvents {
            readable: false,
            hangup: false,
            error: false,
            invalid: true,
        };
        let mut io_nval = ScriptedPtyIo {
            polls: VecDeque::from([PtyPollOutcome::Ready(invalid)]),
            reads: VecDeque::from([ScriptedRead::WouldBlock]),
            backoff_calls: 0,
        };
        let eof2 = Arc::new(AtomicBool::new(false));
        let failed2 = Arc::new(AtomicBool::new(false));
        let res2 = consume_pty_master_loop(
            &mut io_nval,
            |_| {},
            || {},
            PtyConsumerContext {
                stop_flag: &stop,
                eof_flag: &eof2,
                failed_flag: &failed2,
                config: PtyConsumerConfig::default(),
            },
        );
        assert!(res2.is_err(), "POLLNVAL 必须立即返回错误");
        assert!(!eof2.load(Ordering::Acquire), "POLLNVAL 严禁置位 eof_flag");
        assert!(
            failed2.load(Ordering::Acquire),
            "POLLNVAL 必须置位 failed_flag"
        );
    }
}
