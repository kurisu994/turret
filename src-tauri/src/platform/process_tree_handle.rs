//! 跨平台进程树监管句柄与受监管同步/异步子进程封装

use super::*;

/// 跨平台子进程树监管句柄（POSIX 联合管控 PGID 与脱离进程组的后代，Windows 绑定 Job Object）
pub struct ProcessTreeHandle {
    inner: os_adapter::OsProcessTreeState,
    pipe_monitor: PipeEofMonitor,
}

impl ProcessTreeHandle {
    /// 为待启动命令注入高熵双因子进程树追踪令牌并准备独立进程组
    pub fn prepare(cmd: &mut std::process::Command) -> Self {
        let token = next_process_tree_token();
        cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
        cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
        prepare_process_group(cmd);
        Self {
            inner: os_adapter::OsProcessTreeState::new(token),
            pipe_monitor: PipeEofMonitor::unpiped(),
        }
    }

    /// 绑定已启动根进程的 PID（Windows 立即通过 `OpenProcess` 挂载到 Job Object）
    pub fn attach_pid(&mut self, pid: u32) {
        self.inner.attach_pid(pid);
    }

    /// 在调用 `try_wait` / `wait` 之前采样精确回收前时间上界快照（保证记录上界严格 <= 实际内核回收时刻）
    pub fn sample_pre_reap_bound() -> ReapBoundSnapshot {
        ReapBoundSnapshot::from_raw(os_adapter::sample_reap_bound())
    }

    /// 记录根进程已提前退出并被回收，单调锁定回收时刻上界（首次锁定后永不放宽）
    pub fn record_root_exited_early(&mut self) {
        self.inner.record_root_exited_early();
    }

    /// 使用调用方在 `try_wait` / `wait` 前采样的上界快照单调锁定回收时刻（严格不晚于内核回收时刻）
    pub fn record_root_exited_early_with_bound(&mut self, bound: ReapBoundSnapshot) {
        self.inner
            .record_root_exited_early_with_bound(bound.into_raw());
    }

    /// 在同步 `std::process::Child::try_wait()` 前先采样回收上界，仅在确认回收时单调锁定上界
    pub fn try_wait_std_child(
        &mut self,
        child: &mut std::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let pre_reap_bound = Self::sample_pre_reap_bound();
        let result = child.try_wait()?;
        if result.is_some() {
            self.record_root_exited_early_with_bound(pre_reap_bound);
        }
        Ok(result)
    }

    /// 在异步 `tokio::process::Child::try_wait()` 前先采样回收上界，仅在确认回收时单调锁定上界
    #[cfg(not(platform_branch_harness))]
    pub fn try_wait_tokio_child(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let pre_reap_bound = Self::sample_pre_reap_bound();
        let result = child.try_wait()?;
        if result.is_some() {
            self.record_root_exited_early_with_bound(pre_reap_bound);
        }
        Ok(result)
    }

    /// 包装异步 `tokio::process::Child::wait()`：每次 poll 调用底层 `waitpid(WNOHANG)` 前采样上界，
    /// `Pending` 时丢弃，仅在实际回收子进程的同一次 poll 中单调锁定，既不受回收后调度延迟影响也不漏杀等待期间派生的合法孤儿
    #[cfg(not(platform_branch_harness))]
    pub async fn wait_tokio_child(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> std::io::Result<std::process::ExitStatus> {
        let mut wait_fut = std::pin::pin!(child.wait());
        std::future::poll_fn(|cx| {
            let pre_reap_bound = Self::sample_pre_reap_bound();
            match std::future::Future::poll(wait_fut.as_mut(), cx) {
                std::task::Poll::Ready(Ok(status)) => {
                    self.record_root_exited_early_with_bound(pre_reap_bound);
                    std::task::Poll::Ready(Ok(status))
                }
                other => other,
            }
        })
        .await
    }

    /// 返回是否已锁定根进程回收时刻上界
    #[allow(dead_code)]
    pub(crate) fn has_reap_bound(&self) -> bool {
        self.inner.has_reap_bound()
    }

    /// 返回当前已锁定的回收时刻上界快照（未锁定时为空快照）
    #[allow(dead_code)]
    pub(crate) fn recorded_reap_bound_snapshot(&self) -> ReapBoundSnapshot {
        ReapBoundSnapshot::from_raw(self.inner.recorded_reap_bound())
    }

    /// 返回是否已捕获根进程的精确启动时间戳
    #[allow(dead_code)]
    pub(crate) fn has_root_start_time(&self) -> bool {
        self.inner.has_root_start_time()
    }

    /// 绑定输出管道 EOF 观测器（作为整树退出确认前置条件）
    pub fn set_pipe_eof_monitor(&mut self, monitor: PipeEofMonitor) {
        self.pipe_monitor = monitor;
    }

    /// 绑定“是否已实际发送终止信号”观测标志，用于精确区分发信号前的自然退出与发信号后的受控终止（W3A-R3-P1-02）
    pub fn set_signal_sent_flag(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.inner.set_signal_sent_flag(flag);
    }

    /// 返回当前关联的输出管道 EOF 观测器引用
    pub fn pipe_eof_monitor(&self) -> &PipeEofMonitor {
        &self.pipe_monitor
    }

    /// 返回当前已绑定的根进程 PID
    pub fn pid(&self) -> Option<u32> {
        self.inner.root_pid()
    }

    /// 快照当前仍存活的受控后代进程 PID 列表
    pub fn snapshot_descendants(&self) -> std::io::Result<Vec<u32>> {
        self.inner.snapshot_descendants()
    }

    /// 同步终止整棵进程树并返回严格三态结果（探活前后持续调用 `try_reap` 防止 POSIX 僵尸死锁）
    pub fn terminate_tree_sync(
        &mut self,
        root_exited_early: bool,
        grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        try_reap: impl FnMut(),
    ) -> TerminationOutcome {
        self.inner.terminate_tree_sync(
            root_exited_early,
            grace,
            confirm_timeout,
            &self.pipe_monitor,
            try_reap,
        )
    }

    /// 异步终止整棵进程树并返回严格三态结果（探活前后持续调用 `try_reap` 防止 POSIX 僵尸死锁）
    #[cfg(not(platform_branch_harness))]
    pub async fn terminate_tree_async(
        &mut self,
        root_exited_early: bool,
        grace: std::time::Duration,
        confirm_timeout: std::time::Duration,
        try_reap: impl FnMut(),
    ) -> TerminationOutcome {
        self.inner
            .terminate_tree_async(
                root_exited_early,
                grace,
                confirm_timeout,
                &self.pipe_monitor,
                try_reap,
            )
            .await
    }

    /// 非破坏性确认整棵进程树与全部输出管道已完全退出（用于正常退出后复核是否存在关闭管道但仍存活的后代进程）
    #[cfg(not(platform_branch_harness))]
    pub async fn confirm_tree_exited_async(
        &mut self,
        root_exited_early: bool,
        confirm_timeout: std::time::Duration,
        try_reap: impl FnMut(),
    ) -> TerminationOutcome {
        self.inner
            .confirm_tree_exited_async(
                root_exited_early,
                confirm_timeout,
                &self.pipe_monitor,
                try_reap,
            )
            .await
    }

    /// Drop 阶段的同步 OS 级强杀兜底（零异步运行时依赖）
    pub fn drop_kill_sync(&mut self) {
        self.inner.drop_kill_sync();
    }
}

/// 受监管的同步子进程封装（Windows 在挂起态绑定 Job Object 后再恢复主线程，彻底消除竞态空窗）
#[allow(dead_code)]
pub(crate) struct SupervisedStdChild {
    inner: os_adapter::OsSupervisedStdChild,
}

/// 启动受监管同步子进程并原子绑定进程树句柄
#[allow(dead_code)]
pub(crate) fn spawn_supervised_std(
    mut cmd: std::process::Command,
) -> std::io::Result<(SupervisedStdChild, ProcessTreeHandle)> {
    let token = next_process_tree_token();
    cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
    cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
    prepare_process_group(&mut cmd);
    let (inner, state) = os_adapter::spawn_supervised_std(cmd, token)?;
    let tree = ProcessTreeHandle {
        inner: state,
        pipe_monitor: PipeEofMonitor::unpiped(),
    };
    Ok((SupervisedStdChild { inner }, tree))
}

#[allow(dead_code)]
impl SupervisedStdChild {
    pub(crate) fn id(&self) -> u32 {
        self.inner.id()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<std::fs::File> {
        self.inner.take_stdout()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<std::fs::File> {
        self.inner.take_stderr()
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.inner.try_wait()
    }

    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        self.inner.kill()
    }
}

/// 受监管的异步子进程封装（Windows 基于 `CreateProcessW(CREATE_SUSPENDED)` + Job Object 零空窗启动）
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(crate) struct SupervisedAsyncChild {
    inner: os_adapter::OsSupervisedAsyncChild,
}

/// 启动受监管异步子进程并原子绑定进程树句柄
#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
pub(crate) fn spawn_supervised_async(
    mut cmd: std::process::Command,
) -> std::io::Result<(SupervisedAsyncChild, ProcessTreeHandle)> {
    let token = next_process_tree_token();
    cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
    cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
    prepare_process_group(&mut cmd);
    let (inner, state) = os_adapter::spawn_supervised_async(cmd, token)?;
    let tree = ProcessTreeHandle {
        inner: state,
        pipe_monitor: PipeEofMonitor::unpiped(),
    };
    Ok((SupervisedAsyncChild { inner }, tree))
}

/// 启动受监管异步子进程并在 POSIX 平台仅为 stderr 分配伪终端（PTY），Windows 保持管道；
/// 严格沿用进程树令牌注入、独立进程组隔离与三态退出确认能力。
#[cfg(not(platform_branch_harness))]
pub(crate) fn spawn_supervised_async_with_stderr_pty(
    mut cmd: std::process::Command,
) -> std::io::Result<(SupervisedAsyncChild, ProcessTreeHandle)> {
    let token = next_process_tree_token();
    cmd.env(PROCESS_TREE_ID_ENV, &token.tree_id);
    cmd.env(PROCESS_TREE_NONCE_ENV, &token.nonce);
    prepare_process_group(&mut cmd);
    let (inner, state) = os_adapter::spawn_supervised_async_with_stderr_pty(cmd, token)?;
    let tree = ProcessTreeHandle {
        inner: state,
        pipe_monitor: PipeEofMonitor::unpiped(),
    };
    Ok((SupervisedAsyncChild { inner }, tree))
}

#[cfg(not(platform_branch_harness))]
#[allow(dead_code)]
impl SupervisedAsyncChild {
    pub(crate) fn id(&self) -> Option<u32> {
        self.inner.id()
    }

    pub(crate) fn spawn_stdout_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        self.inner.spawn_stdout_reader(sink, monitor)
    }

    pub(crate) fn spawn_stderr_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        self.inner.spawn_stderr_reader(sink, monitor)
    }

    pub(crate) fn spawn_stdout_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        self.inner.spawn_stdout_consumer(on_chunk, monitor)
    }

    pub(crate) fn spawn_stderr_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        self.inner.spawn_stderr_consumer(on_chunk, monitor)
    }

    pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.inner.wait().await
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.inner.try_wait()
    }

    pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
        self.inner.start_kill()
    }
}
