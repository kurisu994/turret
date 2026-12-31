use super::*;
use std::sync::{Mutex as StdMutex, MutexGuard};

#[derive(Debug)]
struct CancellationInner {
    cancelled: AtomicBool,
    /// 取消触发与子进程实际 `spawn` 之间的短期互斥门控（仅跨越同步 `spawn` 瞬间持有，绝不跨 `.await`，W3A-R2-P1-14）
    spawn_gate: StdMutex<bool>,
    notify: Notify,
}

/// 写命令实际拉起子进程期间持有的短期取消门控许可（W3A-R2-P1-14）：
/// 锁序严格位于 `SessionLaunchPermit` 之后，持有期间 `cancel()` 将等待同步 `spawn` 结束再返回，
/// 确保 `cancel()` 一旦先行落锁则绝不再启动新子进程。
#[derive(Debug)]
pub struct CancelSpawnPermit<'a> {
    _guard: MutexGuard<'a, bool>,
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
                spawn_gate: StdMutex::new(false),
                notify: Notify::new(),
            }),
        }
    }

    /// 触发取消并唤醒全部等待任务（幂等；与 `try_acquire_spawn_permit` 互斥以闭合取消-spawn 空档）
    pub fn cancel(&self) {
        let already_cancelled = {
            let mut guard = match self.inner.spawn_gate.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = true;
            self.inner.cancelled.swap(true, Ordering::SeqCst)
        };
        if !already_cancelled {
            self.inner.notify.notify_waiters();
        }
    }

    /// 查询取消标志是否已触发
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// 原子申请“当前尚未取消”的同步子进程启动许可（仅覆盖同步 `spawn` 瞬间，绝不跨 `.await` 持有，W3A-R2-P1-14）
    pub fn try_acquire_spawn_permit(&self) -> Option<CancelSpawnPermit<'_>> {
        let guard = match self.inner.spawn_gate.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *guard || self.is_cancelled() {
            return None;
        }
        Some(CancelSpawnPermit { _guard: guard })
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

        if self.timed_out || self.stream_drain_timed_out {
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
            None if self.status_code.is_none() => format!("{context}: terminated by signal"),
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
