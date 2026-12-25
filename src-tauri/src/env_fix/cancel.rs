use super::*;

#[derive(Debug)]
struct CancellationInner {
    cancelled: AtomicBool,
    notify: Notify,
}

/// 幂等、可克隆的异步取消令牌（支持多监听者无丢唤醒等待）
#[derive(Debug, Clone)]
pub struct CancellationToken {
    inner: Arc<CancellationInner>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    /// 创建未触发状态的取消令牌
    pub fn new() -> Self {
        Self {
            inner: Arc::new(CancellationInner {
                cancelled: AtomicBool::new(false),
                notify: Notify::new(),
            }),
        }
    }

    /// 触发取消并唤醒全部等待任务（幂等）
    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            self.inner.notify.notify_waiters();
        }
    }

    /// 查询取消标志是否已触发
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// 异步等待取消信号触发（先启用通知节点再检查原子标志，防止并发唤醒丢失）
    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            let mut pinned = std::pin::pin!(notified);
            pinned.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            pinned.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

/// 子进程原始执行输出与取消/超时终态
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: Option<i32>,
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub cancelled: bool,
    pub timed_out: bool,
    pub stream_drain_timed_out: bool,
}

impl CommandOutput {
    /// 将标准输出字节以有损 UTF-8 解码为字符串
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// 将标准错误字节以有损 UTF-8 解码为字符串
    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// 对标准错误输出执行统一凭据脱敏
    pub fn sanitized_stderr(&self) -> String {
        sanitize_diagnostic(&self.stderr_lossy())
    }

    /// 将失败/取消/超时结果转换为经脱敏边界的 `AppError`
    pub fn to_git_error(&self, context: &str, operation_id: Option<String>) -> AppError {
        if self.cancelled {
            return AppError::cancelled(
                operation_id,
                format!("{context}: operation cancelled"),
                None,
                None,
            );
        }

        let stderr = self.sanitized_stderr();
        let stderr_opt = (!stderr.is_empty()).then_some(stderr);

        if self.timed_out {
            let detail = if self.stream_drain_timed_out {
                format!("{context}: command stream drain timed out")
            } else {
                format!("{context}: command timed out")
            };
            return AppError::git_error(
                detail,
                self.status_code,
                stderr_opt,
                operation_id,
                None,
                None,
            );
        }

        let message = match &stderr_opt {
            Some(detail) => format!("{context}: {detail}"),
            None => format!("{context} (exit code {:?})", self.status_code),
        };
        AppError::git_error(
            message,
            self.status_code,
            stderr_opt,
            operation_id,
            None,
            None,
        )
    }
}
