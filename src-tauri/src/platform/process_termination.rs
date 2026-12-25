//! 进程终止结果、输出管道观测与 Windows 监督状态机

use super::*;

/// 使用无损 `OsString` / `PathBuf` 参数构造的跨平台命令描述
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsCommandSpec {
    pub program: std::ffi::OsString,
    pub args: Vec<std::ffi::OsString>,
    pub cwd: Option<std::path::PathBuf>,
    pub policy: ProcessPolicy,
}

/// 进程树信号发送结果：区分成功发送信号与进程组已退出
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSignalOutcome {
    Signaled,
    AlreadyExited,
}

/// 进程树整树终止三态结果，严格区分已确认退出、终止失败与无法确认退出
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationOutcome {
    ConfirmedExited,
    TerminationFailed(String),
    ExitUnconfirmed(String),
}

impl TerminationOutcome {
    /// 判断进程树是否已严格确认完全退出
    pub fn is_confirmed_exited(&self) -> bool {
        matches!(self, Self::ConfirmedExited)
    }
}

/// 输出管道 EOF 与读取失败观测状态（严格区分真实 EOF 与读取异常，作为整树退出确认前置条件）
#[derive(Debug, Clone)]
pub struct PipeEofMonitor {
    stdout_eof: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stderr_eof: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stdout_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stderr_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PipeEofMonitor {
    /// 按 stdout/stderr 管道存在性初始化观测器（未连接管道的通道默认视为已 EOF 且未失败）
    pub fn new(has_stdout: bool, has_stderr: bool) -> Self {
        Self {
            stdout_eof: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!has_stdout)),
            stderr_eof: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!has_stderr)),
            stdout_failed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            stderr_failed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// 构造无输出管道的默认观测器（双通道默认已 EOF 且未失败）
    pub fn unpiped() -> Self {
        Self::new(false, false)
    }

    /// 返回 stdout 真实 EOF 原子标记句柄
    pub fn stdout_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stdout_eof)
    }

    /// 返回 stderr 真实 EOF 原子标记句柄
    pub fn stderr_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stderr_eof)
    }

    /// 返回 stdout 读取失败原子标记句柄
    pub fn stdout_failed_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stdout_failed)
    }

    /// 返回 stderr 读取失败原子标记句柄
    pub fn stderr_failed_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.stderr_failed)
    }

    /// 标记 stdout 已观测到真实 EOF（仅应在 `read()` 返回 `Ok(0)` 时调用）
    pub fn mark_stdout_eof(&self) {
        self.stdout_eof
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 标记 stderr 已观测到真实 EOF（仅应在 `read()` 返回 `Ok(0)` 时调用）
    pub fn mark_stderr_eof(&self) {
        self.stderr_eof
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 标记 stdout 发生读取失败或读取任务异常退出（绝不置位 EOF）
    pub fn mark_stdout_failed(&self) {
        self.stdout_failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 标记 stderr 发生读取失败或读取任务异常退出（绝不置位 EOF）
    pub fn mark_stderr_failed(&self) {
        self.stderr_failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 检查 stdout 是否已观测到真实 EOF 且未发生读取失败
    pub fn is_stdout_eof(&self) -> bool {
        self.stdout_eof.load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stdout_failed
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查 stderr 是否已观测到真实 EOF 且未发生读取失败
    pub fn is_stderr_eof(&self) -> bool {
        self.stderr_eof.load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stderr_failed
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查 stdout 是否发生读取失败
    pub fn is_stdout_failed(&self) -> bool {
        self.stdout_failed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查 stderr 是否发生读取失败
    pub fn is_stderr_failed(&self) -> bool {
        self.stderr_failed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 检查任一受监管输出管道是否发生读取失败
    pub fn has_read_failure(&self) -> bool {
        self.is_stdout_failed() || self.is_stderr_failed()
    }

    /// 严格检查所有受监管输出管道均已观测到真实 EOF 且无任何读取失败
    pub fn all_pipes_eof(&self) -> bool {
        self.stdout_eof.load(std::sync::atomic::Ordering::Acquire)
            && self.stderr_eof.load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stdout_failed
                .load(std::sync::atomic::Ordering::Acquire)
            && !self
                .stderr_failed
                .load(std::sync::atomic::Ordering::Acquire)
    }

    #[allow(dead_code)]
    fn failed_channels_label(&self) -> &'static str {
        match (self.is_stdout_failed(), self.is_stderr_failed()) {
            (true, true) => "stdout and stderr",
            (true, false) => "stdout",
            (false, true) => "stderr",
            (false, false) => "none",
        }
    }

    #[allow(dead_code)]
    pub(crate) fn read_failure_diagnostic(&self, platform_label: &str, pid: u32) -> String {
        format!(
            "{platform_label} process tree pid {pid} exit unconfirmed: pipe read failure on {} prevented verifying pipe EOF",
            self.failed_channels_label()
        )
    }

    #[allow(dead_code)]
    pub(crate) fn eof_timeout_diagnostic(
        &self,
        platform_label: &str,
        pid: u32,
        timeout_ms: u128,
    ) -> String {
        format!(
            "{platform_label} process tree pid {pid} exit unconfirmed: all tracked processes exited, but stdout/stderr pipes did not reach EOF within {timeout_ms}ms (stdout_eof={}, stderr_eof={}, untracked descendants may still hold pipes)",
            self.is_stdout_eof(),
            self.is_stderr_eof()
        )
    }
}

/// 构造曾观测到未知持管者时的未确认退出诊断文案
#[allow(dead_code)]
pub(crate) fn unknown_pipe_holder_diagnostic(platform_label: &str, pid: u32) -> String {
    format!(
        "{platform_label} process tree pid {pid} exit unconfirmed: stdout/stderr pipes remained open while tracked process set was empty, indicating an untracked pipe holder may still be running even after pipes later reached EOF"
    )
}

/// POSIX 整树终止管道确认跟踪器：
/// 一旦观测到「追踪集合为空但 stdout/stderr 管道尚未全部 EOF（存在未知持管者/脱组孤儿）」，
/// 立即单调锁定 `unknown_holder_observed = true`；后续即便双管道到达 EOF，也严禁自动升级为 `ConfirmedExited`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) struct PosixPipeConfirmationTracker {
    unknown_holder_observed: bool,
}

#[allow(dead_code)]
impl PosixPipeConfirmationTracker {
    /// 在确认根进程组与全部受追踪进程均已退出/清空后评估管道终态：
    /// - 存在管道读取失败 -> `Some(ExitUnconfirmed)`；
    /// - 全部管道已达真实 EOF：若此前曾观测到未知持管者则返回 `Some(ExitUnconfirmed)`，否则返回 `Some(ConfirmedExited)`；
    /// - 管道尚未全部 EOF：置位 `unknown_holder_observed = true` 并返回 `None`。
    pub(super) fn evaluate_when_tracked_empty(
        &mut self,
        platform_label: &str,
        pid: u32,
        pipe_monitor: &PipeEofMonitor,
    ) -> Option<TerminationOutcome> {
        if pipe_monitor.has_read_failure() {
            return Some(TerminationOutcome::ExitUnconfirmed(
                pipe_monitor.read_failure_diagnostic(platform_label, pid),
            ));
        }
        if pipe_monitor.all_pipes_eof() {
            if self.unknown_holder_observed {
                return Some(TerminationOutcome::ExitUnconfirmed(
                    unknown_pipe_holder_diagnostic(platform_label, pid),
                ));
            }
            return Some(TerminationOutcome::ConfirmedExited);
        }
        self.unknown_holder_observed = true;
        None
    }

    /// 返回是否曾观测到未知持管者状态
    pub(super) fn unknown_holder_observed(&self) -> bool {
        self.unknown_holder_observed
    }
}

/// 异步读取任务中止守卫：通过消费自身的 `mark_completed(mut self)` 确保整个守卫被 `move` 进异步任务，
/// 避免 Rust Edition 2021 精确字段捕获导致外层函数返回前提前析构并误置读取失败标志。
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(super) struct TaskAbortGuard {
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    completed: bool,
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
impl TaskAbortGuard {
    /// 构造未完成状态的异步读取任务中止守卫
    pub(super) fn new(
        eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            eof_flag,
            failed_flag,
            completed: false,
        }
    }

    /// 标记异步读取任务正常收敛并消费守卫，解除 Drop 阶段的失败置位保护
    pub(super) fn mark_completed(mut self) {
        self.completed = true;
    }
}

#[cfg(not(platform_branch_harness))]
impl Drop for TaskAbortGuard {
    fn drop(&mut self) {
        if !self.completed && !self.eof_flag.load(std::sync::atomic::Ordering::Acquire) {
            self.failed_flag
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// 结合输出管道观测状态收敛最终整树终止结果（凡管道失败或未达真实 EOF 一律降级为 `ExitUnconfirmed`）
#[allow(dead_code)]
pub(super) fn finalize_termination_with_pipes(
    outcome: TerminationOutcome,
    platform_label: &str,
    pid: u32,
    pipe_monitor: &PipeEofMonitor,
    timeout_ms: u128,
) -> TerminationOutcome {
    match outcome {
        TerminationOutcome::ConfirmedExited => {
            if pipe_monitor.has_read_failure() {
                TerminationOutcome::ExitUnconfirmed(
                    pipe_monitor.read_failure_diagnostic(platform_label, pid),
                )
            } else if pipe_monitor.all_pipes_eof() {
                TerminationOutcome::ConfirmedExited
            } else {
                TerminationOutcome::ExitUnconfirmed(pipe_monitor.eof_timeout_diagnostic(
                    platform_label,
                    pid,
                    timeout_ms,
                ))
            }
        }
        other => other,
    }
}

/// Windows 进程树监管操作抽象（供生产 Job Object 适配器与跨端故障注入单测共用）
pub trait WindowsSupervisionOps {
    /// 通过 Job Object 终止整棵进程树（`AlreadyExited` 表示 Job 内已无活跃进程）
    fn terminate_job(&mut self) -> std::io::Result<ProcessSignalOutcome>;
    /// 未绑定 Job Object 时的根进程树回退强杀
    fn terminate_root_fallback(&mut self, pid: u32) -> std::io::Result<ProcessSignalOutcome>;
    /// 探测进程树是否仍有活跃成员
    fn is_tree_alive(&mut self, pid: u32) -> std::io::Result<bool>;
}

/// Windows 进程树终止状态机策略参数
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsSupervisionPolicy {
    pub root_exited_early: bool,
    pub job_assigned: bool,
    pub confirm_timeout: std::time::Duration,
    pub poll_interval: std::time::Duration,
}

/// Windows 终止轮询单步决策（支持同步 `std::thread::sleep` 与异步 `tokio::time::sleep` 分别驱动）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsPollDecision {
    Done(TerminationOutcome),
    ContinueAfter(std::time::Duration),
}

/// 执行 Windows 进程树终止起始阶段（覆盖根进程先退出、Job 终止与回退失败分支）
pub fn start_windows_termination_step<O: WindowsSupervisionOps>(
    ops: &mut O,
    pid: u32,
    policy: WindowsSupervisionPolicy,
) -> Option<TerminationOutcome> {
    if policy.job_assigned {
        match ops.terminate_job() {
            Ok(ProcessSignalOutcome::AlreadyExited) => Some(TerminationOutcome::ConfirmedExited),
            Ok(ProcessSignalOutcome::Signaled) => None,
            Err(err) => {
                let _ = ops.terminate_root_fallback(pid);
                Some(TerminationOutcome::TerminationFailed(format!(
                    "Failed to terminate Windows Job Object for pid {pid}: {err}"
                )))
            }
        }
    } else {
        match ops.terminate_root_fallback(pid) {
            Err(err) => Some(TerminationOutcome::TerminationFailed(format!(
                "Failed to terminate Windows process tree fallback for pid {pid}: {err}"
            ))),
            Ok(ProcessSignalOutcome::AlreadyExited) => Some(TerminationOutcome::ExitUnconfirmed(
                format!(
                    "Windows process pid {pid} already exited without Job Object supervision; descendant exit unconfirmed"
                ),
            )),
            Ok(ProcessSignalOutcome::Signaled) if policy.root_exited_early => {
                Some(TerminationOutcome::ExitUnconfirmed(format!(
                    "Root process pid {pid} exited before Job Object assignment; descendant exit unconfirmed"
                )))
            }
            Ok(ProcessSignalOutcome::Signaled) => None,
        }
    }
}

/// 执行 Windows 进程树终止单步探活决策（超时或持续探活失败均返回 `ExitUnconfirmed`）
pub fn poll_windows_termination_step<O: WindowsSupervisionOps>(
    ops: &mut O,
    pid: u32,
    policy: WindowsSupervisionPolicy,
    elapsed: std::time::Duration,
    last_probe_err: &mut Option<String>,
) -> WindowsPollDecision {
    match ops.is_tree_alive(pid) {
        Ok(false) => WindowsPollDecision::Done(TerminationOutcome::ConfirmedExited),
        Ok(true) => {
            if elapsed >= policy.confirm_timeout {
                WindowsPollDecision::Done(TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process tree pid {pid} remained alive after {}ms confirmation timeout",
                    policy.confirm_timeout.as_millis()
                )))
            } else {
                let remaining = policy.confirm_timeout.saturating_sub(elapsed);
                WindowsPollDecision::ContinueAfter(policy.poll_interval.min(remaining))
            }
        }
        Err(err) => {
            *last_probe_err = Some(err.to_string());
            if elapsed >= policy.confirm_timeout {
                let detail = last_probe_err
                    .as_deref()
                    .unwrap_or("unknown liveness probe failure");
                WindowsPollDecision::Done(TerminationOutcome::ExitUnconfirmed(format!(
                    "Windows process tree pid {pid} liveness probe failed persistently: {detail}"
                )))
            } else {
                let remaining = policy.confirm_timeout.saturating_sub(elapsed);
                WindowsPollDecision::ContinueAfter(policy.poll_interval.min(remaining))
            }
        }
    }
}

/// 同步驱动 Windows 进程树终止策略状态机（可供生产与虚拟时钟单测共用）
pub fn execute_windows_termination_policy<O: WindowsSupervisionOps>(
    ops: &mut O,
    pid: u32,
    policy: WindowsSupervisionPolicy,
    mut sleep_fn: impl FnMut(std::time::Duration),
) -> TerminationOutcome {
    if let Some(outcome) = start_windows_termination_step(ops, pid, policy) {
        return outcome;
    }
    let start = std::time::Instant::now();
    let mut simulated_elapsed = std::time::Duration::ZERO;
    let mut last_probe_err = None;
    loop {
        let elapsed = start.elapsed().max(simulated_elapsed);
        match poll_windows_termination_step(ops, pid, policy, elapsed, &mut last_probe_err) {
            WindowsPollDecision::Done(outcome) => return outcome,
            WindowsPollDecision::ContinueAfter(dur) => {
                sleep_fn(dur);
                if dur.is_zero() {
                    simulated_elapsed = policy.confirm_timeout;
                } else {
                    simulated_elapsed = simulated_elapsed.saturating_add(dur);
                }
            }
        }
    }
}
