//! 排他临时目录、受控命令输出与异步流读取守卫

pub(super) static EXCLUSIVE_TEMP_DIR_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(super) static PROCESS_TREE_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 排他创建的临时目录守卫（仅通过 `fs::create_dir` 原子创建并仅清理自身创建的目录，绝不预删同名路径）
#[derive(Debug)]
pub struct ExclusiveTempDir {
    path: std::path::PathBuf,
    created_by_self: bool,
}

impl ExclusiveTempDir {
    /// 在系统临时目录下排他创建唯一目录，遇冲突自动重试（最多 1024 次）
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let seq = EXCLUSIVE_TEMP_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sanitized_prefix: String = prefix
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let clean_prefix = if sanitized_prefix.is_empty() {
            "turret-tmp"
        } else {
            sanitized_prefix.as_str()
        };

        for attempt in 0..1024u32 {
            let candidate = base.join(format!("{clean_prefix}-{pid}-{seq}-{attempt}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => {
                    return Ok(Self {
                        path: candidate,
                        created_by_self: true,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }

        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "Failed to exclusively create temp dir for prefix '{clean_prefix}' after 1024 attempts"
            ),
        ))
    }

    /// 排他创建临时目录，失败时 panic（供测试辅助使用）
    pub fn new_or_panic(prefix: &str) -> Self {
        Self::new(prefix).unwrap_or_else(|err| {
            panic!("Failed to create exclusive temp dir '{prefix}': {err}");
        })
    }

    /// 返回当前排他临时目录路径
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for ExclusiveTempDir {
    fn drop(&mut self) {
        if !self.created_by_self {
            return;
        }
        if let Err(err) = std::fs::remove_dir_all(&self.path) {
            if self.path.exists() {
                eprintln!(
                    "[turret][platform] failed to remove ExclusiveTempDir {}: {err}",
                    self.path.display()
                );
            }
        }
    }
}

#[allow(dead_code)]
pub(super) fn run_command_output_bounded(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("Missing piped stdout for bounded command"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("Missing piped stderr for bounded command"))?;

    let stdout_handle = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut reader = stdout;
        reader.read_to_end(&mut buf)?;
        Ok(buf)
    });
    let stderr_handle = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut reader = stderr;
        reader.read_to_end(&mut buf)?;
        Ok(buf)
    });

    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("Helper command timed out after {}ms", timeout.as_millis()),
                    ));
                }
                let sleep_dur = (deadline - now).min(std::time::Duration::from_millis(5));
                std::thread::sleep(sleep_dur);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(err);
            }
        }
    };

    let stdout_bytes = stdout_handle
        .join()
        .map_err(|_| std::io::Error::other("Stdout reader thread panicked"))??;
    let stderr_bytes = stderr_handle
        .join()
        .map_err(|_| std::io::Error::other("Stderr reader thread panicked"))??;

    Ok(std::process::Output {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(super) fn read_tokio_stream_into<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> impl std::future::Future<Output = std::io::Result<()>> {
    struct StreamAbortGuard {
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    // 在进入 async 状态机前构造守卫，确保即便任务在首次 poll 前被 abort/Drop 也能可靠置位读取失败
    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                Ok(count) => {
                    let mut sink_guard = sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sink_guard.extend_from_slice(&buf[..count]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard
                        .failed_flag
                        .store(true, std::sync::atomic::Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}

/// 增量流式消费异步子进程管道字节块（消费后立即释放读取缓冲，避免长克隆无限累积内存）
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(super) fn read_tokio_stream_with_consumer<R, F>(
    mut reader: R,
    mut on_chunk: F,
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> impl std::future::Future<Output = std::io::Result<()>>
where
    R: tokio::io::AsyncRead + Unpin,
    F: FnMut(&[u8]) + Send + 'static,
{
    struct StreamAbortGuard {
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                Ok(count) => {
                    on_chunk(&buf[..count]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard
                        .failed_flag
                        .store(true, std::sync::atomic::Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}
