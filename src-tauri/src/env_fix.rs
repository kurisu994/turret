//! 非阻塞 PATH 环境补全、进程树级取消与跨平台子进程执行器

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use tokio::sync::Notify;

use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, AuthMode, CommandSpec, PathResolutionMode, PlatformTarget};

const LOGIN_PATH_START_MARKER: &str = "__TURRET_PATH_START__";
const LOGIN_PATH_END_MARKER: &str = "__TURRET_PATH_END__";
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);
const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// 环境 PATH 解析状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvPathStatus {
    Fallback,
    Ready,
    Failed,
}

/// 当前环境 PATH 状态与诊断快照
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathEnvironmentSnapshot {
    pub status: EnvPathStatus,
    pub paths: Vec<PathBuf>,
    pub diagnostic: Option<String>,
}

#[derive(Debug)]
struct EnvFixInner {
    status: EnvPathStatus,
    paths: Vec<PathBuf>,
    initial_fallback_paths: Vec<PathBuf>,
    applied_generation: u64,
    diagnostic: Option<String>,
}

/// 非阻塞环境 PATH 管理状态（首帧立即使用内置系统路径，后台异步融合登录 Shell 环境）
#[derive(Debug, Clone)]
pub struct EnvFixState {
    inner: Arc<RwLock<EnvFixInner>>,
    initial_system_path: OsString,
    generation: Arc<AtomicU64>,
    refresh_started: Arc<AtomicBool>,
}

enum RefreshExtractOutcome {
    Paths(Vec<PathBuf>),
    Failed(String),
    TimedOut,
}

impl Default for EnvFixState {
    fn default() -> Self {
        Self::new()
    }
}

impl EnvFixState {
    /// 获取进程级全局共享 `EnvFixState` 实例
    pub fn shared() -> &'static EnvFixState {
        static SHARED: OnceLock<EnvFixState> = OnceLock::new();
        SHARED.get_or_init(EnvFixState::new)
    }

    /// 立即构造包含当前进程 `PATH` 与平台常见系统路径的初始状态（绝不阻塞登录 Shell）
    pub fn new() -> Self {
        let initial_system_path = std::env::var_os("PATH")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| {
                join_paths_lossy(&builtin_system_paths(platform::current_platform()))
            });
        Self::new_with_initial_system_path_and_paths(initial_system_path, current_process_paths())
    }

    /// 构造在系统 PATH 最前端插入指定目录的 `EnvFixState`（仅供集成测试挂载透明 Git argv 审计包装器，不改变生产逻辑）
    #[doc(hidden)]
    pub fn with_prepended_path_for_test(prepend_dir: PathBuf) -> Self {
        let mut paths = Vec::new();
        paths.push(prepend_dir);
        for p in current_process_paths() {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        let initial_system_path = join_paths_lossy(&paths);
        Self::new_with_initial_system_path_and_paths(initial_system_path, paths)
    }

    /// 使用指定初始系统 `PATH` 构造状态（供测试确定性验证两轮真实 Shell 刷新隔离）
    #[cfg(test)]
    pub(crate) fn new_with_initial_system_path(initial_system_path: OsString) -> Self {
        let primary_paths: Vec<PathBuf> = std::env::split_paths(&initial_system_path)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        Self::new_with_initial_system_path_and_paths(initial_system_path, primary_paths)
    }

    fn new_with_initial_system_path_and_paths(
        initial_system_path: OsString,
        primary_paths: Vec<PathBuf>,
    ) -> Self {
        let initial_paths = merge_paths(
            primary_paths,
            builtin_system_paths(platform::current_platform()),
        );
        Self {
            inner: Arc::new(RwLock::new(EnvFixInner {
                status: EnvPathStatus::Fallback,
                paths: initial_paths.clone(),
                initial_fallback_paths: initial_paths,
                applied_generation: 0,
                diagnostic: None,
            })),
            initial_system_path,
            generation: Arc::new(AtomicU64::new(0)),
            refresh_started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 幂等零阻塞触发后台登录 Shell PATH 刷新（全局仅触发一次，兼容非 Tokio 线程调用）
    pub fn ensure_background_refresh(&self, timeout: Duration) {
        if !self.refresh_started.swap(true, Ordering::SeqCst) {
            if tokio::runtime::Handle::try_current().is_ok() {
                drop(self.spawn_background_refresh(timeout));
            } else {
                let state = self.clone();
                tauri::async_runtime::spawn(async move {
                    drop(state.spawn_background_refresh(timeout));
                });
            }
        }
    }

    /// 获取当前环境 PATH 状态快照
    pub fn snapshot(&self) -> PathEnvironmentSnapshot {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        PathEnvironmentSnapshot {
            status: guard.status,
            paths: guard.paths.clone(),
            diagnostic: guard.diagnostic.clone(),
        }
    }

    /// 返回当前去重合并后的 `PATH` 环境变量值
    pub fn merged_path_env(&self) -> OsString {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        join_paths_lossy(&guard.paths)
    }

    /// 无损解析 Git 可执行程序路径（锁内仅复制快照，锁外校验真实可执行权限）
    pub fn resolve_git_program_os(&self, override_path: Option<&OsStr>) -> OsString {
        if let Some(custom) = override_path {
            if !custom.is_empty() && !custom.to_str().is_some_and(|s| s.trim().is_empty()) {
                return custom.to_os_string();
            }
        }

        let default_program = platform::default_git_program(platform::current_platform());
        let paths = {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.paths.clone()
        };
        for dir in &paths {
            let candidate = dir.join(default_program);
            if platform::is_executable_file(&candidate) {
                return candidate.into_os_string();
            }
        }
        OsString::from(default_program)
    }

    /// 解析 Git 可执行程序路径（忽略空串与纯空白覆盖，保留含空格真实路径）
    pub fn resolve_git_program(&self, override_path: Option<&str>) -> String {
        self.resolve_git_program_os(override_path.map(OsStr::new))
            .to_string_lossy()
            .into_owned()
    }

    /// 启动后台登录 Shell PATH 刷新（不阻塞调用线程，超时或失败时保留回退路径）
    pub fn spawn_background_refresh(
        &self,
        timeout: Duration,
    ) -> tokio::task::JoinHandle<EnvPathStatus> {
        self.spawn_background_refresh_with_shell(timeout, None)
    }

    /// 使用可选自定义 Shell 路径执行后台 PATH 刷新（复用统一 `ProcessRunner` 监管与超时整树终止）
    pub fn spawn_background_refresh_with_shell(
        &self,
        timeout: Duration,
        shell_override: Option<PathBuf>,
    ) -> tokio::task::JoinHandle<EnvPathStatus> {
        let runner = ProcessRunner::new(self.clone());
        self.spawn_background_refresh_outcome(timeout, move || async move {
            extract_login_shell_paths_with_runner(&runner, shell_override, timeout).await
        })
    }

    /// 使用自定义提取器执行后台 PATH 刷新（支持确定性超时与异常注入测试）
    pub fn spawn_background_refresh_with<F, Fut>(
        &self,
        timeout: Duration,
        extractor: F,
    ) -> tokio::task::JoinHandle<EnvPathStatus>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Vec<PathBuf>, String>> + Send + 'static,
    {
        self.spawn_background_refresh_outcome(timeout, move || async move {
            match tokio::time::timeout(timeout, extractor()).await {
                Ok(Ok(paths)) => RefreshExtractOutcome::Paths(paths),
                Ok(Err(err_msg)) => RefreshExtractOutcome::Failed(err_msg),
                Err(_) => RefreshExtractOutcome::TimedOut,
            }
        })
    }

    fn spawn_background_refresh_outcome<F, Fut>(
        &self,
        timeout: Duration,
        run_extract: F,
    ) -> tokio::task::JoinHandle<EnvPathStatus>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = RefreshExtractOutcome> + Send + 'static,
    {
        let gen_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let generation = Arc::clone(&self.generation);
        let inner = Arc::clone(&self.inner);

        tokio::spawn(async move {
            let outcome = run_extract().await;
            let mut guard = inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            match outcome {
                RefreshExtractOutcome::Paths(extracted) => {
                    let clean_extracted: Vec<PathBuf> = extracted
                        .into_iter()
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect();
                    if clean_extracted.is_empty() {
                        if generation.load(Ordering::SeqCst) == gen_id
                            && guard.status != EnvPathStatus::Ready
                        {
                            guard.status = EnvPathStatus::Failed;
                            guard.diagnostic =
                                Some(sanitize_diagnostic("Login shell returned empty PATH"));
                        }
                    } else if gen_id > guard.applied_generation {
                        guard.paths =
                            merge_paths(clean_extracted, guard.initial_fallback_paths.clone());
                        guard.status = EnvPathStatus::Ready;
                        guard.diagnostic = None;
                        guard.applied_generation = gen_id;
                    }
                }
                RefreshExtractOutcome::Failed(err_msg) => {
                    if generation.load(Ordering::SeqCst) == gen_id
                        && guard.status != EnvPathStatus::Ready
                    {
                        guard.status = EnvPathStatus::Failed;
                        guard.diagnostic = Some(sanitize_diagnostic(&err_msg));
                    }
                }
                RefreshExtractOutcome::TimedOut => {
                    if generation.load(Ordering::SeqCst) == gen_id
                        && guard.status != EnvPathStatus::Ready
                    {
                        guard.status = EnvPathStatus::Fallback;
                        guard.diagnostic = Some(sanitize_diagnostic(&format!(
                            "Login shell PATH refresh timed out after {}ms",
                            timeout.as_millis()
                        )));
                    }
                }
            }

            guard.status
        })
    }
}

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

/// 绑定 `EnvFixState` 的跨平台异步进程执行器，统一注入 `PATH`、可选隔离环境变量、进程组与整树取消策略
#[derive(Debug, Clone)]
pub struct ProcessRunner {
    env_state: EnvFixState,
    extra_envs: Vec<(OsString, OsString)>,
}

fn is_protected_runner_env_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_DIR"
            | "GIT_WORK_TREE"
            | "GIT_COMMON_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_OBJECT_DIRECTORY"
            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | "GIT_OPTIONAL_LOCKS"
    )
}

fn is_runner_non_interactive_blocked_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_TERMINAL_PROMPT"
            | "GCM_INTERACTIVE"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "SSH_ASKPASS_REQUIRE"
    )
}

struct ProcessTreeGuard {
    tree: Option<platform::ProcessTreeHandle>,
    stdout_abort: Option<tokio::task::AbortHandle>,
    stderr_abort: Option<tokio::task::AbortHandle>,
    completed_cleanly: bool,
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if self.completed_cleanly {
            return;
        }
        if let Some(handle) = self.stdout_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_abort.take() {
            handle.abort();
        }
        if let Some(mut tree) = self.tree.take() {
            tree.drop_kill_sync();
        }
    }
}

struct DrainOutcome {
    timed_out: bool,
}

struct SupervisedRunParts {
    program_label: String,
    child: platform::SupervisedAsyncChild,
    tree: platform::ProcessTreeHandle,
    stdout_sink: Arc<std::sync::Mutex<Vec<u8>>>,
    stderr_sink: Arc<std::sync::Mutex<Vec<u8>>>,
    pipe_monitor: platform::PipeEofMonitor,
    stdout_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    stderr_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

fn take_sink_bytes(sink: &Arc<std::sync::Mutex<Vec<u8>>>) -> Vec<u8> {
    let mut guard = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

async fn poll_stream_task(
    task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    deadline: tokio::time::Instant,
    abort_on_timeout: bool,
    is_eof: impl Fn() -> bool,
    mark_failed: impl Fn(),
) -> Result<bool, AppError> {
    let Some(handle) = task.as_mut() else {
        return Ok(false);
    };
    let timed_result = if handle.is_finished() {
        Ok(handle.await)
    } else {
        tokio::time::timeout_at(deadline, handle).await
    };
    match timed_result {
        Ok(joined) => {
            let _ = task.take();
            match joined {
                Ok(Ok(())) => {
                    if !is_eof() {
                        mark_failed();
                        return Err(AppError::io_error(
                            "Process stream reader exited without observing EOF",
                        ));
                    }
                    Ok(false)
                }
                Ok(Err(err)) => {
                    mark_failed();
                    Err(AppError::io_error(format!(
                        "Failed reading process stream: {err}"
                    )))
                }
                Err(join_err) if join_err.is_cancelled() => {
                    if !is_eof() {
                        mark_failed();
                    }
                    if abort_on_timeout {
                        Ok(false)
                    } else {
                        Err(AppError::io_error(
                            "Process stream reader was cancelled before observing EOF",
                        ))
                    }
                }
                Err(join_err) => {
                    if !is_eof() {
                        mark_failed();
                    }
                    Err(AppError::io_error(format!(
                        "Failed joining stream reader: {join_err}"
                    )))
                }
            }
        }
        Err(_) => {
            if abort_on_timeout {
                if let Some(h) = task.take() {
                    h.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(25), h).await;
                }
                if !is_eof() {
                    mark_failed();
                }
            }
            Ok(true)
        }
    }
}

async fn drain_streams_bounded(
    stdout_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    stderr_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pipe_monitor: &platform::PipeEofMonitor,
    timeout: Duration,
    abort_on_timeout: bool,
) -> Result<DrainOutcome, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let out_timed_out = poll_stream_task(
        stdout_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stdout_eof(),
        || pipe_monitor.mark_stdout_failed(),
    )
    .await?;
    let err_timed_out = poll_stream_task(
        stderr_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stderr_eof(),
        || pipe_monitor.mark_stderr_failed(),
    )
    .await?;
    Ok(DrainOutcome {
        timed_out: out_timed_out || err_timed_out,
    })
}

impl ProcessRunner {
    /// 基于指定环境 PATH 状态构造进程执行器
    pub fn new(env_state: EnvFixState) -> Self {
        Self {
            env_state,
            extra_envs: Vec::new(),
        }
    }

    /// 附加受控隔离环境变量覆盖（如测试夹具注入的 `HOME` / `XDG_CONFIG_HOME` / `GIT_CONFIG_GLOBAL` / `GIT_CONFIG_NOSYSTEM`）
    pub fn with_extra_envs(mut self, envs: Vec<(OsString, OsString)>) -> Self {
        self.extra_envs = envs;
        self
    }

    /// 构建跨平台 Git 命令描述（自动解析可执行路径并应用认证与进程树策略）
    pub fn build_git_spec(
        &self,
        override_path: Option<&str>,
        args: &[&str],
        cwd: Option<&Path>,
        auth_mode: AuthMode,
        path_mode: PathResolutionMode,
    ) -> CommandSpec {
        let program = self.env_state.resolve_git_program(override_path);
        let cwd_str = cwd.map(|dir| dir.to_string_lossy().into_owned());
        platform::build_git_command_spec(
            platform::current_platform(),
            Some(&program),
            args,
            cwd_str.as_deref(),
            auth_mode,
            path_mode,
        )
    }

    /// 使用无损 `OsStr` / `Path` 构造可执行的跨平台 Git `std::process::Command`
    pub fn build_git_std_command(
        &self,
        override_path: Option<&OsStr>,
        args: &[&OsStr],
        cwd: Option<&Path>,
        auth_mode: AuthMode,
        path_mode: PathResolutionMode,
    ) -> std::process::Command {
        let program = self.env_state.resolve_git_program_os(override_path);
        let policy_spec = platform::build_git_command_spec(
            platform::current_platform(),
            None,
            &[],
            None,
            auth_mode,
            path_mode,
        );
        let os_spec = platform::OsCommandSpec {
            program,
            args: args.iter().map(|arg| (*arg).to_os_string()).collect(),
            cwd: cwd.map(Path::to_path_buf),
            policy: policy_spec.policy,
        };
        let mut std_cmd = platform::build_std_command_os(&os_spec);
        platform::prepare_process_group(&mut std_cmd);
        let non_interactive = matches!(auth_mode, AuthMode::BackgroundNonInteractive);
        for (key, value) in &self.extra_envs {
            if is_protected_runner_env_key(key) {
                continue;
            }
            if non_interactive && is_runner_non_interactive_blocked_key(key) {
                continue;
            }
            std_cmd.env(key, value);
        }
        std_cmd.env("PATH", self.env_state.merged_path_env());
        std_cmd
    }

    /// 将 `CommandSpec` 组装为绑定合并 `PATH` 与独立进程组的 `tokio::process::Command`
    pub fn build_tokio_command(&self, spec: &CommandSpec) -> tokio::process::Command {
        let os_spec = platform::OsCommandSpec {
            program: OsString::from(&spec.program),
            args: spec.args.iter().map(OsString::from).collect(),
            cwd: spec.cwd.as_deref().map(PathBuf::from),
            policy: spec.policy.clone(),
        };
        let mut std_cmd = platform::build_std_command_os(&os_spec);
        platform::prepare_process_group(&mut std_cmd);
        std_cmd.env("PATH", self.env_state.merged_path_env());

        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// 直接执行已构建的 `std::process::Command`（强制经过继承 `GIT_*` 清理与进程树监管边界）
    pub async fn run_command(
        &self,
        cmd: std::process::Command,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<CommandOutput, AppError> {
        self.run_command_raw(cmd, cancel, timeout).await
    }

    /// 在真正启动子进程前紧邻执行同步守卫检查，并在子进程实际 `spawn` 成功后、等待退出前触发可选 `on_spawned` 回调（用于确定性测试屏障）：
    /// - 闭包可返回同步启动许可守卫 `P`（例如 `RepoSessionToken` 的 `SessionLaunchPermit`），该守卫严格跨越 `spawn_supervised_async` 完成后再释放，杜绝检查通过后被并发关仓穿透；
    /// - 可选 `spawned_flag` 在子进程实际 `spawn` 成功那一刻立即置为 `true`，供调用方在后续排流或进程树确认失败时精确区分“未启动”与“已启动但结果不确定”。
    pub async fn run_command_tracking_spawn_with_post_spawn<F, P, H>(
        &self,
        mut cmd: std::process::Command,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
        spawned_flag: Option<&std::sync::atomic::AtomicBool>,
        pre_spawn_check: F,
        on_spawned: H,
    ) -> Result<CommandOutput, AppError>
    where
        F: FnOnce() -> Result<P, AppError>,
        H: FnOnce(),
    {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Ok(CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            });
        }

        let program_label = cmd.get_program().to_string_lossy().into_owned();
        platform::strip_unconfigured_inherited_git_env(&mut cmd);
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let has_explicit_path = cmd.get_envs().any(|(k, _)| {
            if is_windows {
                k.as_encoded_bytes().eq_ignore_ascii_case(b"PATH")
            } else {
                k == OsStr::new("PATH")
            }
        });
        if !has_explicit_path {
            cmd.env("PATH", self.env_state.merged_path_env());
        }

        // 启动紧邻边界同步检查：持许可守卫跨越 spawn_supervised_async，消除检查与 spawn 间的并发空档
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Ok(CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            });
        }
        let launch_permit = pre_spawn_check()?;
        let spawn_result = platform::spawn_supervised_async(cmd);
        drop(launch_permit);

        let (mut child, mut tree) = spawn_result.map_err(|err| {
            AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
        })?;
        if let Some(flag) = spawned_flag {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        on_spawned();

        let stdout_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stderr_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pipe_monitor = platform::PipeEofMonitor::new(true, true);

        let stdout_task = child.spawn_stdout_reader(Arc::clone(&stdout_sink), pipe_monitor.clone());
        if stdout_task.is_none() {
            pipe_monitor.mark_stdout_eof();
        }
        let stderr_task = child.spawn_stderr_reader(Arc::clone(&stderr_sink), pipe_monitor.clone());
        if stderr_task.is_none() {
            pipe_monitor.mark_stderr_eof();
        }
        tree.set_pipe_eof_monitor(pipe_monitor.clone());

        Self::drive_supervised_command(
            SupervisedRunParts {
                program_label,
                child,
                tree,
                stdout_sink,
                stderr_sink,
                pipe_monitor,
                stdout_task,
                stderr_task,
            },
            cancel,
            timeout,
        )
        .await
    }

    /// 在真正启动子进程前紧邻执行同步守卫检查（中间零 `.await` 间隔，用于会话失效与目标文件归属启动边界拦截）：
    /// - 闭包可返回同步启动许可守卫 `P`（例如 `RepoSessionToken` 的 `SessionLaunchPermit`），该守卫严格跨越 `spawn_supervised_async` 完成后再释放，杜绝检查通过后被并发关仓穿透；
    /// - 可选 `spawned_flag` 在子进程实际 `spawn` 成功那一刻立即置为 `true`，供调用方在后续排流或进程树确认失败时精确区分“未启动”与“已启动但结果不确定”。
    pub async fn run_command_tracking_spawn<F, P>(
        &self,
        cmd: std::process::Command,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
        spawned_flag: Option<&std::sync::atomic::AtomicBool>,
        pre_spawn_check: F,
    ) -> Result<CommandOutput, AppError>
    where
        F: FnOnce() -> Result<P, AppError>,
    {
        self.run_command_tracking_spawn_with_post_spawn(
            cmd,
            cancel,
            timeout,
            spawned_flag,
            pre_spawn_check,
            || {},
        )
        .await
    }

    /// 在真正启动子进程前紧邻执行同步守卫检查（兼容原无状态跟踪签名）
    pub async fn run_command_with_pre_spawn_check<F, P>(
        &self,
        cmd: std::process::Command,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
        pre_spawn_check: F,
    ) -> Result<CommandOutput, AppError>
    where
        F: FnOnce() -> Result<P, AppError>,
    {
        self.run_command_tracking_spawn(cmd, cancel, timeout, None, pre_spawn_check)
            .await
    }

    /// 直接以无损 `std::process::Command` 执行子进程（支持整树终止、实时流保留、超时、Drop 清理与有界排流）
    pub async fn run_command_raw(
        &self,
        cmd: std::process::Command,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<CommandOutput, AppError> {
        self.run_command_with_pre_spawn_check(cmd, cancel, timeout, || Ok(()))
            .await
    }

    async fn drive_supervised_command(
        parts: SupervisedRunParts,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<CommandOutput, AppError> {
        let SupervisedRunParts {
            program_label,
            mut child,
            tree,
            stdout_sink,
            stderr_sink,
            pipe_monitor,
            mut stdout_task,
            mut stderr_task,
        } = parts;

        let mut guard = ProcessTreeGuard {
            tree: Some(tree),
            stdout_abort: stdout_task
                .as_ref()
                .map(tokio::task::JoinHandle::abort_handle),
            stderr_abort: stderr_task
                .as_ref()
                .map(tokio::task::JoinHandle::abort_handle),
            completed_cleanly: false,
        };

        let deadline = timeout.map(|dur| tokio::time::Instant::now() + dur);
        let mut cancelled = false;
        let mut timed_out = false;
        let mut stream_drain_timed_out = false;
        let mut status_opt: Option<std::process::ExitStatus> = None;
        let mut pending_err: Option<AppError> = None;

        let wait_outcome = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(dl).await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut wait_fut = std::pin::pin!(child.wait());

            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    cancelled = true;
                    return std::task::Poll::Ready(None);
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    timed_out = true;
                    return std::task::Poll::Ready(None);
                }
                if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                    return std::task::Poll::Ready(Some(res));
                }
                std::task::Poll::Pending
            })
            .await
        };

        if let Some(res) = wait_outcome {
            match res {
                Ok(status) => {
                    status_opt = Some(status);

                    let drain_res = {
                        let mut cancel_fut = std::pin::pin!(async {
                            match cancel {
                                Some(token) => token.cancelled().await,
                                None => std::future::pending::<()>().await,
                            }
                        });
                        let mut timeout_fut = std::pin::pin!(async {
                            match deadline {
                                Some(dl) => tokio::time::sleep_until(dl).await,
                                None => std::future::pending::<()>().await,
                            }
                        });
                        let mut drain_fut = std::pin::pin!(drain_streams_bounded(
                            &mut stdout_task,
                            &mut stderr_task,
                            &pipe_monitor,
                            PIPE_DRAIN_TIMEOUT,
                            false,
                        ));

                        std::future::poll_fn(|cx| {
                            if cancel_fut.as_mut().poll(cx).is_ready() {
                                cancelled = true;
                                return std::task::Poll::Ready(Ok(DrainOutcome {
                                    timed_out: false,
                                }));
                            }
                            if timeout_fut.as_mut().poll(cx).is_ready() {
                                timed_out = true;
                                return std::task::Poll::Ready(Ok(DrainOutcome {
                                    timed_out: false,
                                }));
                            }
                            drain_fut.as_mut().poll(cx)
                        })
                        .await
                    };
                    // 排流失败严禁直接 `?` 跳过整树清理，必须记录错误并进入下方显式整树终止确认流程
                    match drain_res {
                        Ok(drain_outcome) => {
                            if drain_outcome.timed_out {
                                stream_drain_timed_out = true;
                                timed_out = true;
                            }
                        }
                        Err(err) => {
                            pending_err = Some(err);
                        }
                    }
                }
                Err(err) => {
                    pending_err = Some(AppError::io_error(format!(
                        "Failed waiting for process '{program_label}': {err}"
                    )));
                }
            }
        }

        if cancelled
            || timed_out
            || stream_drain_timed_out
            || pending_err.is_some()
            || pipe_monitor.has_read_failure()
        {
            if status_opt.is_none() {
                if let Ok(Some(exit_status)) = child.try_wait() {
                    status_opt = Some(exit_status);
                }
            }
            let root_exited_early = status_opt.is_some();
            let term_outcome = if let Some(tree) = guard.tree.as_mut() {
                tree.terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(exit_status)) = child.try_wait() {
                                status_opt = Some(exit_status);
                            }
                        }
                    },
                )
                .await
            } else {
                platform::TerminationOutcome::ConfirmedExited
            };

            match term_outcome {
                platform::TerminationOutcome::ConfirmedExited => {}
                platform::TerminationOutcome::TerminationFailed(detail)
                | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                    let _ = child.start_kill();
                    if status_opt.is_none() {
                        let reap_timeout = Duration::from_millis(100);
                        let _ = tokio::time::timeout(reap_timeout, child.wait()).await;
                    }
                    if let Some(handle) = stdout_task.take() {
                        handle.abort();
                        if !pipe_monitor.is_stdout_eof() {
                            pipe_monitor.mark_stdout_failed();
                        }
                    }
                    if let Some(handle) = stderr_task.take() {
                        handle.abort();
                        if !pipe_monitor.is_stderr_eof() {
                            pipe_monitor.mark_stderr_failed();
                        }
                    }
                    guard.completed_cleanly = true;
                    let err_message = match pending_err {
                        Some(err) => format!(
                            "{} (process tree termination for '{program_label}': {detail})",
                            err.message
                        ),
                        None => {
                            format!(
                                "Failed to terminate process tree for '{program_label}': {detail}"
                            )
                        }
                    };
                    return Err(AppError::io_error(err_message));
                }
            }

            if status_opt.is_none() {
                if let Ok(Ok(status)) =
                    tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, child.wait()).await
                {
                    status_opt = Some(status);
                }
            }
            match drain_streams_bounded(
                &mut stdout_task,
                &mut stderr_task,
                &pipe_monitor,
                PIPE_DRAIN_TIMEOUT,
                true,
            )
            .await
            {
                Ok(post_drain) => {
                    if post_drain.timed_out {
                        stream_drain_timed_out = true;
                        timed_out = true;
                    }
                }
                Err(err) => {
                    if pending_err.is_none() {
                        pending_err = Some(err);
                    }
                }
            }

            if let Some(err) = pending_err {
                if let Some(handle) = stdout_task.take() {
                    handle.abort();
                }
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                }
                guard.completed_cleanly = true;
                return Err(err);
            }
        }

        if pipe_monitor.has_read_failure() {
            guard.completed_cleanly = true;
            return Err(AppError::io_error(format!(
                "Pipe read failure prevented verifying EOF for '{program_label}' (stdout_failed={}, stderr_failed={})",
                pipe_monitor.is_stdout_failed(),
                pipe_monitor.is_stderr_failed()
            )));
        }

        guard.completed_cleanly = true;

        let stdout_bytes = take_sink_bytes(&stdout_sink);
        let stderr_bytes = take_sink_bytes(&stderr_sink);
        let success = !cancelled
            && !timed_out
            && !stream_drain_timed_out
            && status_opt.is_some_and(|s| s.success());

        Ok(CommandOutput {
            status_code: status_opt.and_then(|s| s.code()),
            success,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            cancelled,
            timed_out,
            stream_drain_timed_out,
        })
    }

    /// 执行子进程并收集原始流输出（支持整树 SIGTERM -> 200ms -> SIGKILL 取消与超时收敛）
    pub async fn run_raw(
        &self,
        spec: &CommandSpec,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<CommandOutput, AppError> {
        let os_spec = platform::OsCommandSpec {
            program: OsString::from(&spec.program),
            args: spec.args.iter().map(OsString::from).collect(),
            cwd: spec.cwd.as_deref().map(PathBuf::from),
            policy: spec.policy.clone(),
        };
        let mut std_cmd = platform::build_std_command_os(&os_spec);
        std_cmd.env("PATH", self.env_state.merged_path_env());
        self.run_command_raw(std_cmd, cancel, timeout).await
    }

    /// 执行子进程；若触发取消则统一返回 `AppErrorCode::Cancelled`
    pub async fn run(
        &self,
        spec: &CommandSpec,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<CommandOutput, AppError> {
        let output = self.run_raw(spec, cancel, timeout).await?;
        if output.cancelled {
            return Err(AppError::cancelled(
                None,
                format!("Command '{}' was cancelled", spec.program),
                None,
                None,
            ));
        }
        Ok(output)
    }
}

fn current_process_paths() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|raw| {
            std::env::split_paths(&raw)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn builtin_system_paths(target: PlatformTarget) -> Vec<PathBuf> {
    match target {
        PlatformTarget::MacOs => [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/local/sbin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/Library/Developer/CommandLineTools/usr/bin",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect(),
        PlatformTarget::Linux => {
            let mut paths: Vec<PathBuf> = [
                "/usr/local/bin",
                "/usr/local/sbin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
                "/home/linuxbrew/.linuxbrew/bin",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect();
            if let Some(home) = std::env::var_os("HOME") {
                if !home.is_empty() {
                    paths.push(PathBuf::from(home).join(".local").join("bin"));
                }
            }
            paths
        }
        PlatformTarget::Windows => {
            let mut paths = Vec::new();
            for var_name in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
                if let Some(base) = std::env::var_os(var_name) {
                    if !base.is_empty() {
                        let base_path = PathBuf::from(base);
                        paths.push(base_path.join("Git").join("cmd"));
                        paths.push(base_path.join("Git").join("bin"));
                        paths.push(base_path.join("Programs").join("Git").join("cmd"));
                    }
                }
            }
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                if !system_root.is_empty() {
                    paths.push(PathBuf::from(system_root).join("System32"));
                }
            }
            paths.push(PathBuf::from(r"C:\Program Files\Git\cmd"));
            paths.push(PathBuf::from(r"C:\Program Files\Git\bin"));
            paths
        }
    }
}

fn merge_paths<I>(primary: I, secondary: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    let mut merged = Vec::new();
    for path in primary.into_iter().chain(secondary) {
        if path.as_os_str().is_empty() {
            continue;
        }
        if !merged.contains(&path) {
            merged.push(path);
        }
    }
    merged
}

fn join_paths_lossy(paths: &[PathBuf]) -> OsString {
    if let Ok(joined) = std::env::join_paths(paths) {
        return joined;
    }
    let valid: Vec<&PathBuf> = paths
        .iter()
        .filter(|path| std::env::join_paths(std::iter::once(*path)).is_ok())
        .collect();
    std::env::join_paths(valid).unwrap_or_default()
}

async fn extract_login_shell_paths_with_runner(
    runner: &ProcessRunner,
    shell_override: Option<PathBuf>,
    timeout: Duration,
) -> RefreshExtractOutcome {
    match platform::current_platform() {
        PlatformTarget::Windows if shell_override.is_none() => {
            RefreshExtractOutcome::Paths(current_process_paths())
        }
        PlatformTarget::Windows | PlatformTarget::MacOs | PlatformTarget::Linux => {
            let shell = shell_override
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| {
                    std::env::var_os("SHELL")
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
                });
            let probe_script =
                format!("printf '{LOGIN_PATH_START_MARKER}%s{LOGIN_PATH_END_MARKER}' \"$PATH\"");

            let policy_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::AsyncLoginShell,
            );
            let os_spec = platform::OsCommandSpec {
                program: shell.as_os_str().to_os_string(),
                args: vec![OsString::from("-lc"), OsString::from(&probe_script)],
                cwd: None,
                policy: policy_spec.policy,
            };
            let mut std_cmd = platform::build_std_command_os(&os_spec);
            std_cmd.env("PATH", &runner.env_state.initial_system_path);

            let output = match runner.run_command_raw(std_cmd, None, Some(timeout)).await {
                Ok(out) => out,
                Err(err) => return RefreshExtractOutcome::Failed(err.message),
            };

            if output.timed_out {
                return RefreshExtractOutcome::TimedOut;
            }

            if !output.success {
                let stderr_text = output.stderr_lossy();
                return RefreshExtractOutcome::Failed(format!(
                    "Login shell '{}' exited with {:?}: {}",
                    shell.display(),
                    output.status_code,
                    stderr_text.trim()
                ));
            }

            let start_marker = LOGIN_PATH_START_MARKER.as_bytes();
            let end_marker = LOGIN_PATH_END_MARKER.as_bytes();
            let Some(start_idx) = output
                .stdout
                .windows(start_marker.len())
                .rposition(|w| w == start_marker)
            else {
                return RefreshExtractOutcome::Failed(
                    "Login shell output missing PATH start marker".to_string(),
                );
            };
            let after_start = &output.stdout[start_idx + start_marker.len()..];
            let Some(end_idx) = after_start
                .windows(end_marker.len())
                .position(|w| w == end_marker)
            else {
                return RefreshExtractOutcome::Failed(
                    "Login shell output missing PATH end marker".to_string(),
                );
            };
            let raw_path_bytes = &after_start[..end_idx];
            let paths: Vec<PathBuf> = platform::split_os_path_bytes(raw_path_bytes)
                .into_iter()
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            if paths.is_empty() {
                return RefreshExtractOutcome::Failed(
                    "Login shell returned empty PATH".to_string(),
                );
            }
            RefreshExtractOutcome::Paths(paths)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crate::ipc::AppErrorCode;
    use crate::platform::{
        apply_posix_os_policy, apply_windows_os_policy_to, build_git_command_spec,
        build_std_command, configure_command_with_adapter, default_git_program, CancellationPolicy,
        ExclusiveTempDir, PlatformOsAdapter, ProcessCommandAdapter, ProcessPolicy,
        RecordingCommandAdapter, CREATE_NO_WINDOW,
    };

    use super::*;

    struct TestWindowsAdapter;
    impl PlatformOsAdapter for TestWindowsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::Windows
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_windows_os_policy_to(cmd, policy);
        }
    }

    struct TestMacOsAdapter;
    impl PlatformOsAdapter for TestMacOsAdapter {
        fn target() -> PlatformTarget {
            PlatformTarget::MacOs
        }

        fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
            apply_posix_os_policy(cmd, policy);
        }
    }

    #[test]
    fn slow_login_shell_keeps_initial_frame_nonblocking_and_updates_in_background() {
        let started = Instant::now();
        let state = EnvFixState::new();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(500));

        let initial = state.snapshot();
        assert_eq!(initial.status, EnvPathStatus::Fallback);
        assert!(!initial.paths.is_empty());
        assert_eq!(initial.diagnostic, None);
        let fallback_paths = initial.paths.clone();

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 1. 慢登录 Shell 超时：保留回退路径，状态仍为 Fallback，记录脱敏诊断
            let slow_timeout = Duration::from_millis(25);
            let slow_handle = state.spawn_background_refresh_with(slow_timeout, || async {
                tokio::time::sleep(Duration::from_millis(250)).await;
                Ok(vec![PathBuf::from("/never/applied/bin")])
            });
            let slow_status = slow_handle.await.expect("slow refresh task joined");
            assert_eq!(slow_status, EnvPathStatus::Fallback);
            let after_timeout = state.snapshot();
            assert_eq!(after_timeout.status, EnvPathStatus::Fallback);
            assert_eq!(after_timeout.paths, fallback_paths);
            let timeout_diag = after_timeout.diagnostic.as_deref().unwrap_or("");
            assert!(timeout_diag.contains("timed out"));

            // 2. 登录 Shell 失败：保留回退路径，状态标记为 Failed，并剥离凭据敏感信息
            let fail_timeout = Duration::from_millis(100);
            let fail_handle = state.spawn_background_refresh_with(fail_timeout, || async {
                Err(
                    "shell failed: Bearer secret_shell_tok_999 https://alice:pass_999@host/repo"
                        .to_string(),
                )
            });
            let fail_status = fail_handle.await.expect("failed refresh task joined");
            assert_eq!(fail_status, EnvPathStatus::Failed);
            let after_fail = state.snapshot();
            assert_eq!(after_fail.status, EnvPathStatus::Failed);
            assert_eq!(after_fail.paths, fallback_paths);
            let diag = after_fail.diagnostic.as_deref().unwrap_or("");
            assert!(!diag.contains("secret_shell_tok_999"));
            assert!(!diag.contains("pass_999"));

            // 3. 登录 Shell 成功：融合前置新路径并转换状态为 Ready
            let ready_timeout = Duration::from_millis(100);
            let ready_handle = state.spawn_background_refresh_with(ready_timeout, || async {
                Ok(vec![PathBuf::from("/opt/turret-login/bin")])
            });
            let ready_status = ready_handle.await.expect("ready refresh task joined");
            assert_eq!(ready_status, EnvPathStatus::Ready);
            let after_ready = state.snapshot();
            assert_eq!(after_ready.status, EnvPathStatus::Ready);
            assert_eq!(after_ready.diagnostic, None);
            assert_eq!(
                after_ready.paths.first().map(PathBuf::as_path),
                Some(Path::new("/opt/turret-login/bin"))
            );
            let joined = state.merged_path_env();
            let has_login_bin =
                std::env::split_paths(&joined).any(|p| p == Path::new("/opt/turret-login/bin"));
            assert!(has_login_bin);
        });
    }

    #[test]
    fn spaced_executable_path_and_spaced_arguments_execute_properly() {
        let dir_guard = ExclusiveTempDir::new_or_panic("turret-spaced-dir");
        let spaced_subdir = dir_guard.path().join("bin with spaces");
        std::fs::create_dir_all(&spaced_subdir).expect("spaced subdir created");

        let state = EnvFixState::new();
        assert_eq!(
            state.resolve_git_program(Some("/path/with spaces/git")),
            "/path/with spaces/git"
        );
        let default_prog = default_git_program(platform::current_platform());
        assert!(!state.resolve_git_program(Some("")).is_empty());
        assert!(!state.resolve_git_program(Some("   ")).is_empty());
        assert!(!state.resolve_git_program(None).is_empty());

        let fake_git_path = spaced_subdir.join(default_prog);
        std::fs::write(&fake_git_path, "stub").expect("write stub git");
        platform::set_executable_permissions(&fake_git_path)
            .expect("set executable permission on stub git");
        let custom_state = EnvFixState {
            inner: Arc::new(RwLock::new(EnvFixInner {
                status: EnvPathStatus::Ready,
                paths: vec![spaced_subdir.clone()],
                initial_fallback_paths: vec![spaced_subdir.clone()],
                applied_generation: 0,
                diagnostic: None,
            })),
            initial_system_path: OsString::new(),
            generation: Arc::new(AtomicU64::new(0)),
            refresh_started: Arc::new(AtomicBool::new(false)),
        };
        assert_eq!(
            custom_state.resolve_git_program(None),
            fake_git_path.to_string_lossy()
        );
        assert_eq!(
            custom_state.resolve_git_program(Some("  ")),
            fake_git_path.to_string_lossy()
        );

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let runner = ProcessRunner::new(custom_state);
            let (program_path, args) = match platform::current_platform() {
                PlatformTarget::MacOs | PlatformTarget::Linux => {
                    let script_path = spaced_subdir.join("echo args tool.sh");
                    std::fs::write(
                        &script_path,
                        "#!/bin/sh\nprintf 'A=%s|B=%s\\n' \"$1\" \"$2\"\n",
                    )
                    .expect("write spaced script");
                    platform::set_executable_permissions(&script_path)
                        .expect("set executable permission");
                    (
                        script_path.to_string_lossy().into_owned(),
                        vec!["hello world".to_string(), "two  spaces".to_string()],
                    )
                }
                PlatformTarget::Windows => {
                    let script_path = spaced_subdir.join("echo args tool.cmd");
                    std::fs::write(&script_path, "@echo off\r\necho A=%~1^|B=%~2\r\n")
                        .expect("write spaced cmd");
                    (
                        "cmd.exe".to_string(),
                        vec![
                            "/C".to_string(),
                            script_path.to_string_lossy().into_owned(),
                            "hello world".to_string(),
                            "two  spaces".to_string(),
                        ],
                    )
                }
            };

            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let spec = build_git_command_spec(
                platform::current_platform(),
                Some(&program_path),
                &arg_refs,
                Some(&spaced_subdir.to_string_lossy()),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let output = runner
                .run(&spec, None, Some(Duration::from_secs(5)))
                .await
                .expect("spaced executable should run cleanly");
            assert!(output.success);
            assert_eq!(output.stdout_lossy().trim(), "A=hello world|B=two  spaces");
        });
    }

    #[test]
    fn stdout_and_stderr_are_strictly_separated_and_sanitized() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let runner = ProcessRunner::new(EnvFixState::new());
            let (program, args): (&str, Vec<&str>) = match platform::current_platform() {
                PlatformTarget::MacOs | PlatformTarget::Linux => (
                    "/bin/sh",
                    vec![
                        "-c",
                        "printf 'stdout-only-line\\n'; \
                         printf 'stderr-Bearer sk-test-1234567890abcdef\\n' >&2; exit 2",
                    ],
                ),
                PlatformTarget::Windows => (
                    "cmd.exe",
                    vec![
                        "/C",
                        "echo stdout-only-line& \
                         echo stderr-Bearer sk-test-1234567890abcdef 1>&2& exit /b 2",
                    ],
                ),
            };

            let spec = build_git_command_spec(
                platform::current_platform(),
                Some(program),
                &args,
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let output = runner
                .run_raw(&spec, None, Some(Duration::from_secs(5)))
                .await
                .expect("run_raw should return non-zero exit output");
            assert!(!output.success);
            assert_eq!(output.status_code, Some(2));
            assert!(!output.cancelled);
            assert!(!output.timed_out);

            let stdout_text = output.stdout_lossy();
            let stderr_text = output.stderr_lossy();
            assert!(stdout_text.contains("stdout-only-line"));
            assert!(!stdout_text.contains("stderr-Bearer"));
            assert!(stderr_text.contains("stderr-Bearer"));
            assert!(!stderr_text.contains("stdout-only-line"));

            let sanitized = output.sanitized_stderr();
            assert!(!sanitized.contains("sk-test-1234567890abcdef"));
            let git_err = output.to_git_error("git probe", Some("op-sep-1".to_string()));
            assert_eq!(git_err.code, AppErrorCode::GitCliFailed);
            assert!(!git_err.message.contains("sk-test-1234567890abcdef"));
        });
    }

    #[test]
    fn auth_modes_and_windows_macos_command_pipeline_preserve_create_no_window() {
        let runner = ProcessRunner::new(EnvFixState::new());
        let bg_spec = runner.build_git_spec(
            Some("git"),
            &["fetch", "--prune"],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        assert!(bg_spec.policy.suppress_terminal_prompt);
        assert_eq!(bg_spec.policy.cancellation, CancellationPolicy::ProcessTree);
        for (expected_k, expected_v) in [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GCM_INTERACTIVE", "never"),
            ("GIT_ASKPASS", ""),
            ("SSH_ASKPASS", ""),
            ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
        ] {
            let has_override = bg_spec
                .policy
                .env_overrides
                .iter()
                .any(|(k, v)| k == expected_k && v == expected_v);
            assert!(has_override);
        }

        let fg_spec = runner.build_git_spec(
            Some("git"),
            &["push", "origin", "main"],
            None,
            AuthMode::ForegroundInteractive,
            PathResolutionMode::AsyncLoginShell,
        );
        assert!(!fg_spec.policy.suppress_terminal_prompt);
        assert!(fg_spec.policy.env_overrides.is_empty());

        type Rec = RecordingCommandAdapter;

        let win_spec = build_git_command_spec(
            PlatformTarget::Windows,
            None,
            &["status"],
            Some(r"C:\repo"),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let win_rec: Rec = configure_command_with_adapter::<TestWindowsAdapter, Rec>(&win_spec);
        assert_eq!(win_rec.program, "git.exe");
        assert_eq!(win_rec.creation_flags, Some(CREATE_NO_WINDOW));
        let win_has_prompt = win_rec
            .env
            .iter()
            .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == "0");
        assert!(win_has_prompt);

        let mut std_win_cmd = std::process::Command::new("git.exe");
        apply_windows_os_policy_to(&mut std_win_cmd, &win_spec.policy);

        let mac_spec = build_git_command_spec(
            PlatformTarget::MacOs,
            None,
            &["status"],
            Some("/tmp/repo"),
            AuthMode::ForegroundInteractive,
            PathResolutionMode::AsyncLoginShell,
        );
        let mac_rec: Rec = configure_command_with_adapter::<TestMacOsAdapter, Rec>(&mac_spec);
        assert_eq!(mac_rec.program, "git");
        assert_eq!(mac_rec.creation_flags, None);
        assert!(mac_rec.env.is_empty());

        let host_std_cmd = build_std_command(&bg_spec);
        let host_has_prompt = host_std_cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
        });
        assert!(host_has_prompt);

        let tokio_cmd = runner.build_tokio_command(&bg_spec);
        let tokio_has_path = tokio_cmd.as_std().get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("PATH") && v.is_some_and(|val| !val.is_empty())
        });
        assert!(tokio_has_path);
    }

    #[test]
    fn cancellation_terminates_process_tree_and_closes_pipes() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let runner = ProcessRunner::new(EnvFixState::new());

            // 1. 已触发的 CancellationToken 立即返回取消状态
            let pre_cancelled = CancellationToken::new();
            pre_cancelled.cancel();
            pre_cancelled.cancel();
            assert!(pre_cancelled.is_cancelled());
            let spec_quick = build_git_command_spec(
                platform::current_platform(),
                Some(default_git_program(platform::current_platform())),
                &["--version"],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let pre_err = runner
                .run(&spec_quick, Some(&pre_cancelled), None)
                .await
                .expect_err("pre-cancelled token must return Cancelled");
            assert_eq!(pre_err.code, AppErrorCode::Cancelled);

            // 2. 真实子进程 + 孙进程整树取消校验（含 stdout/stderr 管道干净关闭）
            if matches!(
                platform::current_platform(),
                PlatformTarget::MacOs | PlatformTarget::Linux
            ) {
                let dir_guard = ExclusiveTempDir::new_or_panic("turret-cancel-tree");
                let pid_file = dir_guard.path().join("grandchild.pid");
                let pid_file_str = pid_file.to_string_lossy().into_owned();

                let spec = build_git_command_spec(
                    platform::current_platform(),
                    Some("/bin/sh"),
                    &[
                        "-c",
                        "sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; \
                         printf 'ready\\n'; printf 'err-ready\\n' >&2; wait",
                        "_",
                        &pid_file_str,
                    ],
                    None,
                    AuthMode::BackgroundNonInteractive,
                    PathResolutionMode::BuiltinFastPaths,
                );

                let token = CancellationToken::new();
                let runner_clone = runner.clone();
                let token_clone = token.clone();
                let task = tokio::spawn(async move {
                    runner_clone
                        .run_raw(&spec, Some(&token_clone), Some(Duration::from_secs(10)))
                        .await
                });

                let mut grandchild_pid: Option<u32> = None;
                for _ in 0..150 {
                    if let Ok(content) = std::fs::read_to_string(&pid_file) {
                        if let Ok(parsed) = content.trim().parse::<u32>() {
                            if parsed > 0 {
                                grandchild_pid = Some(parsed);
                                break;
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
                assert!(
                    platform::is_process_alive(grandchild_pid),
                    "grandchild {grandchild_pid} should be alive before cancellation"
                );

                token.cancel();

                let output = tokio::time::timeout(Duration::from_secs(5), task)
                    .await
                    .expect("cancelled process should exit promptly")
                    .expect("runner task joined")
                    .expect("run_raw returns Ok with cancelled=true");
                assert!(output.cancelled);
                assert!(!output.success);
                assert!(!output.timed_out);
                assert!(output.stdout_lossy().contains("ready"));
                assert!(output.stderr_lossy().contains("err-ready"));

                for _ in 0..25 {
                    if !platform::is_process_alive(grandchild_pid) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert!(
                    !platform::is_process_alive(grandchild_pid),
                    "grandchild {grandchild_pid} must be terminated after process-tree cancel"
                );

                // 3. 验证 run() 在取消时返回 AppErrorCode::Cancelled
                let token_run = CancellationToken::new();
                let spec_run = build_git_command_spec(
                    platform::current_platform(),
                    Some("/bin/sh"),
                    &["-c", "sleep 30"],
                    None,
                    AuthMode::BackgroundNonInteractive,
                    PathResolutionMode::BuiltinFastPaths,
                );
                let token_trigger = token_run.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    token_trigger.cancel();
                });
                let run_err = runner
                    .run(&spec_run, Some(&token_run), Some(Duration::from_secs(5)))
                    .await
                    .expect_err("run() must return Err(Cancelled)");
                assert_eq!(run_err.code, AppErrorCode::Cancelled);
            }
        });
    }

    #[test]
    fn cancellation_sigkills_term_trapping_detached_stdio_grandchild_without_race() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let runner = ProcessRunner::new(EnvFixState::new());
            let dir_guard = ExclusiveTempDir::new_or_panic("turret-trap-term-race");
            let pid_file = dir_guard.path().join("grandchild.pid");
            let pid_file_str = pid_file.to_string_lossy().into_owned();

            // 孙进程先安装 trap '' TERM 再原子写入自身 PID 并重定向 >/dev/null 2>&1；父进程收到 TERM 时立刻退出使 child.wait() 和管道 EOF 立即返回
            let mut std_cmd = std::process::Command::new("/bin/sh");
            std_cmd.args([
                "-c",
                "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\" > \"$1.tmp\"; \
                 mv \"$1.tmp\" \"$1\"; exec sleep 30' _ \"$1\" >/dev/null 2>&1 & \
                 trap 'exit 0' TERM; while :; do sleep 1; done",
                "_",
                &pid_file_str,
            ]);

            let token = CancellationToken::new();
            let runner_clone = runner.clone();
            let token_clone = token.clone();
            let task = tokio::spawn(async move {
                runner_clone
                    .run_command_raw(std_cmd, Some(&token_clone), Some(Duration::from_secs(10)))
                    .await
            });

            let mut grandchild_pid: Option<u32> = None;
            for _ in 0..150 {
                if let Ok(content) = std::fs::read_to_string(&pid_file) {
                    if let Ok(parsed) = content.trim().parse::<u32>() {
                        if parsed > 0 {
                            grandchild_pid = Some(parsed);
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
            assert!(
                platform::is_process_alive(grandchild_pid),
                "grandchild {grandchild_pid} should be alive before cancel"
            );

            token.cancel();

            let output = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("run_command_raw must converge after SIGKILL")
                .expect("task joined")
                .expect("run_command_raw returns Ok");
            assert!(output.cancelled);
            assert!(!output.success);

            assert!(
                !platform::is_process_alive(grandchild_pid),
                "trap '' TERM grandchild {grandchild_pid} with >/dev/null 2>&1 must be SIGKILLed"
            );
        });
    }

    #[test]
    fn dropping_run_command_raw_future_cleans_up_entire_process_tree() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let runner = ProcessRunner::new(EnvFixState::new());
            let dir_guard = ExclusiveTempDir::new_or_panic("turret-drop-guard");
            let pid_file = dir_guard.path().join("grandchild.pid");
            let pid_file_str = pid_file.to_string_lossy().into_owned();

            let mut std_cmd = std::process::Command::new("/bin/sh");
            std_cmd.args([
                "-c",
                "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\" > \"$1.tmp\"; \
                 mv \"$1.tmp\" \"$1\"; exec sleep 30' _ \"$1\" >/dev/null 2>&1 & wait",
                "_",
                &pid_file_str,
            ]);

            let run_fut = runner.run_command_raw(std_cmd, None, Some(Duration::from_secs(30)));
            let mut boxed_fut = Box::pin(run_fut);

            // 轮询推进 Future 直到孙进程 PID 落盘，然后模拟 select!/timeout 提前 Drop Future
            let mut grandchild_pid: Option<u32> = None;
            for _ in 0..150 {
                if tokio::time::timeout(Duration::from_millis(20), &mut boxed_fut)
                    .await
                    .is_ok()
                {
                    panic!("sleep 30 command should not finish early");
                }
                if let Ok(content) = std::fs::read_to_string(&pid_file) {
                    if let Ok(parsed) = content.trim().parse::<u32>() {
                        if parsed > 0 {
                            grandchild_pid = Some(parsed);
                            break;
                        }
                    }
                }
            }
            let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
            assert!(
                platform::is_process_alive(grandchild_pid),
                "grandchild {grandchild_pid} should be alive before future drop"
            );

            drop(boxed_fut);

            for _ in 0..60 {
                if !platform::is_process_alive(grandchild_pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !platform::is_process_alive(grandchild_pid),
                "Drop guard must terminate trap '' TERM grandchild {grandchild_pid}"
            );
        });
    }

    #[test]
    fn resolve_git_program_skips_non_executable_files_and_picks_later_executable() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let dir_guard = ExclusiveTempDir::new_or_panic("turret-exec-perm");
        let dir_first = dir_guard.path().join("first");
        let dir_second = dir_guard.path().join("second");
        std::fs::create_dir_all(&dir_first).expect("first dir created");
        std::fs::create_dir_all(&dir_second).expect("second dir created");

        let default_prog = default_git_program(platform::current_platform());
        let non_exec_git = dir_first.join(default_prog);
        std::fs::write(&non_exec_git, "#!/bin/sh\necho fake\n").expect("write non-exec file");

        let exec_git = dir_second.join(default_prog);
        std::fs::write(&exec_git, "#!/bin/sh\necho real\n").expect("write exec file");
        platform::set_executable_permissions(&exec_git).expect("chmod +x second git");

        let state = EnvFixState {
            inner: Arc::new(RwLock::new(EnvFixInner {
                status: EnvPathStatus::Ready,
                paths: vec![dir_first.clone(), dir_second.clone()],
                initial_fallback_paths: vec![dir_first, dir_second],
                applied_generation: 0,
                diagnostic: None,
            })),
            initial_system_path: OsString::new(),
            generation: Arc::new(AtomicU64::new(0)),
            refresh_started: Arc::new(AtomicBool::new(false)),
        };

        assert_eq!(state.resolve_git_program(None), exec_git.to_string_lossy());
        assert_eq!(state.resolve_git_program_os(None), exec_git.as_os_str());
    }

    #[test]
    fn concurrent_late_refresh_does_not_overwrite_newer_ready_or_accumulate_old_paths() {
        let state = EnvFixState::new();
        let initial_paths = state.snapshot().paths;

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 1. 较旧慢刷新（会失败且返回旧路径）与较新快刷新（成功 Ready）并发
            let late_fail_handle =
                state.spawn_background_refresh_with(Duration::from_millis(300), || async {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    Err("late stale failure".to_string())
                });

            let fast_ready_handle =
                state.spawn_background_refresh_with(Duration::from_millis(300), || async {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    Ok(vec![PathBuf::from("/opt/turret-fresh-v1/bin")])
                });

            let fast_status = fast_ready_handle.await.expect("fast refresh joined");
            assert_eq!(fast_status, EnvPathStatus::Ready);

            let late_status = late_fail_handle.await.expect("late refresh joined");
            assert_eq!(late_status, EnvPathStatus::Ready);

            let snap_after_race = state.snapshot();
            assert_eq!(snap_after_race.status, EnvPathStatus::Ready);
            assert_eq!(snap_after_race.diagnostic, None);
            assert_eq!(
                snap_after_race.paths.first().map(PathBuf::as_path),
                Some(Path::new("/opt/turret-fresh-v1/bin"))
            );

            // 2. 再次刷新成功时，基于 initial_fallback_paths + 新路径重建，绝不叠加旧 login_paths
            let second_ready = state
                .spawn_background_refresh_with(Duration::from_millis(300), || async {
                    Ok(vec![PathBuf::from("/opt/turret-fresh-v2/bin")])
                });
            assert_eq!(
                second_ready.await.expect("second refresh joined"),
                EnvPathStatus::Ready
            );
            let snap_v2 = state.snapshot();
            assert_eq!(
                snap_v2.paths.first().map(PathBuf::as_path),
                Some(Path::new("/opt/turret-fresh-v2/bin"))
            );
            let v1_path = Path::new("/opt/turret-fresh-v1/bin");
            let has_v1 = snap_v2.paths.iter().any(|p| p == v1_path);
            assert!(
                !has_v1,
                "old login_paths must not accumulate across refreshes"
            );
            for base_path in &initial_paths {
                assert!(snap_v2.paths.contains(base_path));
            }
        });
    }

    #[test]
    fn triple_concurrent_refresh_preserves_gen2_ready_against_late_gen1_and_gen3_fail_timeout() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 场景 A：gen 1 慢失败 + gen 2 快成功 Ready（此时已有 gen 3 在途）+ gen 3 慢超时
            let state = EnvFixState::new();
            let h1 = state.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Err("gen1 late failure".to_string())
            });
            let h2 = state.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(15)).await;
                Ok(vec![PathBuf::from("/opt/turret-gen2-ready/bin")])
            });
            let h3 = state.spawn_background_refresh_with(Duration::from_millis(80), || async {
                tokio::time::sleep(Duration::from_millis(250)).await;
                Ok(vec![PathBuf::from("/opt/turret-gen3-never/bin")])
            });

            assert_eq!(h2.await.expect("gen2 joined"), EnvPathStatus::Ready);
            assert_eq!(h3.await.expect("gen3 joined"), EnvPathStatus::Ready);
            assert_eq!(h1.await.expect("gen1 joined"), EnvPathStatus::Ready);

            let snap = state.snapshot();
            assert_eq!(snap.status, EnvPathStatus::Ready);
            assert_eq!(snap.diagnostic, None);
            assert_eq!(
                snap.paths.first().map(PathBuf::as_path),
                Some(Path::new("/opt/turret-gen2-ready/bin"))
            );

            // 场景 B：gen 1 慢成功（迟到）+ gen 2 快成功 Ready + gen 3 慢失败，仍保留 gen 2 Ready 路径
            let state_b = EnvFixState::new();
            let b1 = state_b.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Ok(vec![PathBuf::from("/opt/turret-gen1-stale/bin")])
            });
            let b2 = state_b.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(15)).await;
                Ok(vec![PathBuf::from("/opt/turret-gen2-winner/bin")])
            });
            let b3 = state_b.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                Err("gen3 late failure".to_string())
            });

            assert_eq!(b2.await.expect("b2 joined"), EnvPathStatus::Ready);
            assert_eq!(b1.await.expect("b1 joined"), EnvPathStatus::Ready);
            assert_eq!(b3.await.expect("b3 joined"), EnvPathStatus::Ready);

            let snap_b = state_b.snapshot();
            assert_eq!(snap_b.status, EnvPathStatus::Ready);
            assert_eq!(snap_b.diagnostic, None);
            assert_eq!(
                snap_b.paths.first().map(PathBuf::as_path),
                Some(Path::new("/opt/turret-gen2-winner/bin"))
            );
            let stale_path = Path::new("/opt/turret-gen1-stale/bin");
            assert!(!snap_b.paths.iter().any(|p| p == stale_path));
        });
    }

    #[test]
    fn async_process_group_signal_and_bounded_pipe_drain_behave_deterministically() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 1. 已退出 PID 的进程组信号与探活明确返回 AlreadyExited / false
            let mut quick = tokio::process::Command::new("/bin/sh");
            quick.args(["-c", "exit 0"]);
            let mut child = quick.spawn().expect("spawn quick child");
            let dead_pid = child.id().expect("child pid");
            let _ = child.wait().await;

            let alive = platform::is_process_group_alive_async(dead_pid)
                .await
                .expect("probe dead pgid should return Ok(false)");
            assert!(!alive);
            let outcome = platform::terminate_process_tree_step_async(dead_pid, false)
                .await
                .expect("signaling dead pgid should return Ok(AlreadyExited)");
            assert_eq!(outcome, platform::ProcessSignalOutcome::AlreadyExited);

            // 2. 子进程退出但派生后台孙进程持住 stdout 不关时，有界排流在 ~1.5s 超时 abort 读流任务、保留已读字节并自动终止持管后代
            let dir_guard = ExclusiveTempDir::new_or_panic("turret-drain-timeout");
            let pid_file = dir_guard.path().join("holder.pid");
            let pid_file_str = pid_file.to_string_lossy().into_owned();
            let runner = ProcessRunner::new(EnvFixState::new());
            let mut holder_cmd = std::process::Command::new("/bin/sh");
            holder_cmd.args([
                "-c",
                "printf 'partial-stdout\\n'; sleep 10 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; exit 0",
                "_",
                &pid_file_str,
            ]);

            let started = Instant::now();
            let output = runner
                .run_command_raw(holder_cmd, None, None)
                .await
                .expect("bounded drain must return Ok instead of hanging");
            let elapsed = started.elapsed();
            assert!(output.stream_drain_timed_out);
            assert!(output.timed_out);
            assert!(!output.success);
            assert!(
                output.stdout_lossy().contains("partial-stdout"),
                "expected partial stdout to be preserved on drain timeout, got {:?}",
                output.stdout_lossy()
            );
            assert!(
                elapsed >= Duration::from_millis(1_300) && elapsed < Duration::from_secs(5),
                "expected bounded ~1.5s pipe drain timeout, got {elapsed:?}"
            );

            let holder_pid: u32 = std::fs::read_to_string(&pid_file)
                .expect("holder pid file should be written")
                .trim()
                .parse()
                .expect("holder pid should be valid u32");
            assert!(
                !platform::is_process_alive(holder_pid),
                "pipe-holding descendant {holder_pid} must be terminated automatically on drain timeout"
            );

            // 3. spawn_background_refresh_with_shell 无损提取非 UTF-8 PATH 与超时进程清理
            let shell_script = dir_guard.path().join("mock_shell.sh");
            std::fs::write(
                &shell_script,
                format!(
                    "#!/bin/sh\nprintf '{LOGIN_PATH_START_MARKER}/opt/mock-shell-bin:/opt/nonutf8-\\377-dir{LOGIN_PATH_END_MARKER}'\n"
                ),
            )
            .expect("write mock shell");
            platform::set_executable_permissions(&shell_script).expect("chmod +x mock shell");

            let state = EnvFixState::new();
            let status = state
                .spawn_background_refresh_with_shell(Duration::from_secs(3), Some(shell_script))
                .await
                .expect("shell refresh joined");
            assert_eq!(status, EnvPathStatus::Ready);
            let snap = state.snapshot();
            let mock_bin = Path::new("/opt/mock-shell-bin");
            assert!(snap.paths.iter().any(|p| p == mock_bin));
            let paths = &snap.paths;
            let has_non_utf8 = paths
                .iter()
                .any(|p| p.as_os_str().as_encoded_bytes() == b"/opt/nonutf8-\xff-dir");
            assert!(has_non_utf8);
        });
    }

    #[test]
    fn login_shell_refresh_isolates_initial_system_path_across_consecutive_runs() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let dir_guard = ExclusiveTempDir::new_or_panic("turret-shell-isolation");
        let shell_script = dir_guard.path().join("mock_login_shell.sh");
        let shell_tmp = dir_guard.path().join("mock_login_shell.sh.tmp");

        let write_mock_shell = |prefix_dir: &str| {
            let script = format!(
                "#!/bin/sh\nPATH=\"{prefix_dir}:$PATH\"\nexport PATH\nexec /bin/sh -c \"$2\"\n"
            );
            std::fs::write(&shell_tmp, script).expect("write mock shell tmp");
            platform::set_executable_permissions(&shell_tmp).expect("chmod mock shell tmp");
            std::fs::rename(&shell_tmp, &shell_script).expect("rename mock shell");
        };

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let state = EnvFixState::new_with_initial_system_path(OsString::from("/usr/bin:/bin"));

            write_mock_shell("/pass1-dir");
            let status1 = state
                .spawn_background_refresh_with_shell(
                    Duration::from_secs(3),
                    Some(shell_script.clone()),
                )
                .await
                .expect("pass 1 refresh joined");
            assert_eq!(status1, EnvPathStatus::Ready);
            let snap1 = state.snapshot();
            assert!(snap1.paths.iter().any(|p| p == Path::new("/pass1-dir")));

            write_mock_shell("/pass2-dir");
            let status2 = state
                .spawn_background_refresh_with_shell(
                    Duration::from_secs(3),
                    Some(shell_script.clone()),
                )
                .await
                .expect("pass 2 refresh joined");
            assert_eq!(status2, EnvPathStatus::Ready);
            let snap2 = state.snapshot();
            assert!(snap2.paths.iter().any(|p| p == Path::new("/pass2-dir")));
            assert!(
                !snap2.paths.iter().any(|p| p == Path::new("/pass1-dir")),
                "pass 1 /pass1-dir must not leak into pass 2 PATH refresh: {:?}",
                snap2.paths
            );
        });
    }

    #[test]
    fn resolve_git_program_os_rejects_0641_owned_non_executable_and_picks_0755() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }
        if !platform::os_adapter::is_non_root_user() {
            return;
        }

        let dir_guard = ExclusiveTempDir::new_or_panic("turret-exec-0641");
        let dir_first = dir_guard.path().join("first");
        let dir_second = dir_guard.path().join("second");
        std::fs::create_dir_all(&dir_first).expect("first dir created");
        std::fs::create_dir_all(&dir_second).expect("second dir created");

        let default_prog = default_git_program(platform::current_platform());
        let git_0641 = dir_first.join(default_prog);
        std::fs::write(&git_0641, "#!/bin/sh\necho nope\n").expect("write 0641 file");
        platform::os_adapter::set_file_mode(&git_0641, 0o641).expect("set 0641 permissions");

        let git_0755 = dir_second.join(default_prog);
        std::fs::write(&git_0755, "#!/bin/sh\necho ok\n").expect("write 0755 file");
        platform::set_executable_permissions(&git_0755).expect("set 0755 permissions");

        let state = EnvFixState {
            inner: Arc::new(RwLock::new(EnvFixInner {
                status: EnvPathStatus::Ready,
                paths: vec![dir_first.clone(), dir_second.clone()],
                initial_fallback_paths: vec![dir_first, dir_second],
                applied_generation: 0,
                diagnostic: None,
            })),
            initial_system_path: OsString::new(),
            generation: Arc::new(AtomicU64::new(0)),
            refresh_started: Arc::new(AtomicBool::new(false)),
        };

        assert_eq!(state.resolve_git_program_os(None), git_0755.as_os_str());
    }

    #[test]
    fn cancellation_kills_detached_pgid_descendant_after_root_exits() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let runner = ProcessRunner::new(EnvFixState::new());
            let dir_guard = ExclusiveTempDir::new_or_panic("turret-detached-pgid");
            let pid_file = dir_guard.path().join("detached.pid");
            let root_done_file = dir_guard.path().join("root.done");
            let pid_file_str = pid_file.to_string_lossy().into_owned();
            let root_done_str = root_done_file.to_string_lossy().into_owned();

            let mut std_cmd = std::process::Command::new("/bin/sh");
            std_cmd.args([
                "-c",
                "if command -v python3 >/dev/null 2>&1; then \
                   python3 -c 'import os, sys, time; os.setsid(); p = sys.argv[1]; \
                   open(p + \".tmp\", \"w\").write(str(os.getpid()) + \"\\n\"); \
                   os.replace(p + \".tmp\", p); \
                   sys.stdout.write(\"detached-ready\\n\"); sys.stdout.flush(); \
                   time.sleep(30)' \"$1\" & \
                 elif command -v perl >/dev/null 2>&1; then \
                   perl -MPOSIX -e 'POSIX::setsid(); my $p=$ARGV[0]; \
                   open my $fh, \">\", \"$p.tmp\"; print $fh \"$$\\n\"; close $fh; \
                   rename \"$p.tmp\", $p; $|=1; print \"detached-ready\\n\"; sleep 30' \"$1\" & \
                 else \
                   set -m; \
                   sh -c 'printf \"%s\\n\" \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                   printf \"detached-ready\\n\"; exec sleep 30' _ \"$1\" & \
                 fi; \
                 printf 'done\\n' > \"$2\"; exit 0",
                "_",
                &pid_file_str,
                &root_done_str,
            ]);

            let token = CancellationToken::new();
            let runner_clone = runner.clone();
            let token_clone = token.clone();
            let task = tokio::spawn(async move {
                runner_clone
                    .run_command_raw(std_cmd, Some(&token_clone), Some(Duration::from_secs(10)))
                    .await
            });

            let mut desc_pid: Option<u32> = None;
            for _ in 0..150 {
                if root_done_file.exists() {
                    if let Ok(content) = std::fs::read_to_string(&pid_file) {
                        if let Ok(parsed) = content.trim().parse::<u32>() {
                            if parsed > 0 {
                                desc_pid = Some(parsed);
                                break;
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let desc_pid = desc_pid.expect("detached-PGID descendant pid should be recorded");
            assert!(
                platform::is_process_alive(desc_pid),
                "detached descendant {desc_pid} should be alive before cancel"
            );

            // 等待短暂片刻确认根进程已退出后再触发取消
            tokio::time::sleep(Duration::from_millis(40)).await;
            token.cancel();

            let output = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("run_command_raw must converge after killing detached descendant")
                .expect("task joined")
                .expect("run_command_raw returns Ok on cancellation");
            assert!(output.cancelled);
            assert!(!output.success);

            assert!(
                !platform::is_process_alive(desc_pid),
                "detached-PGID descendant {desc_pid} must be killed after cancel"
            );
        });
    }

    #[test]
    fn single_threaded_runtime_early_drop_synchronously_kills_descendant() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let dir_guard = ExclusiveTempDir::new_or_panic("turret-single-rt-drop");
        let pid_file = dir_guard.path().join("grandchild.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("single-threaded tokio runtime");

        let grandchild_pid = rt.block_on(async {
            let runner = ProcessRunner::new(EnvFixState::new());
            let mut std_cmd = std::process::Command::new("/bin/sh");
            std_cmd.args([
                "-c",
                "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\" > \"$1.tmp\"; \
                 mv \"$1.tmp\" \"$1\"; exec sleep 30' _ \"$1\" >/dev/null 2>&1 & wait",
                "_",
                &pid_file_str,
            ]);

            let mut boxed_fut =
                Box::pin(runner.run_command_raw(std_cmd, None, Some(Duration::from_secs(30))));
            let mut found_pid: Option<u32> = None;
            for _ in 0..150 {
                if tokio::time::timeout(Duration::from_millis(20), &mut boxed_fut)
                    .await
                    .is_ok()
                {
                    panic!("sleep 30 command should not finish early");
                }
                if let Ok(content) = std::fs::read_to_string(&pid_file) {
                    if let Ok(parsed) = content.trim().parse::<u32>() {
                        if parsed > 0 {
                            found_pid = Some(parsed);
                            break;
                        }
                    }
                }
            }
            let pid = found_pid.expect("grandchild pid should be recorded");
            assert!(
                platform::is_process_alive(pid),
                "grandchild {pid} must be alive before dropping future"
            );

            drop(boxed_fut);
            pid
        });

        drop(rt);

        for _ in 0..50 {
            if !platform::is_process_alive(grandchild_pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !platform::is_process_alive(grandchild_pid),
            "ProcessTreeGuard::drop must synchronously kill descendant {grandchild_pid} even when single-threaded runtime is immediately dropped"
        );
    }

    #[test]
    fn poll_stream_task_marks_failure_never_eof_on_error_cancel_or_missing_eof() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            // 1. 读取错误：标记失败且绝不置 EOF
            let err_monitor = platform::PipeEofMonitor::new(true, false);
            let mut err_task = Some(tokio::spawn(async {
                Err::<(), std::io::Error>(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "injected async stream read error",
                ))
            }));
            let err = poll_stream_task(
                &mut err_task,
                tokio::time::Instant::now() + Duration::from_secs(2),
                false,
                || err_monitor.is_stdout_eof(),
                || err_monitor.mark_stdout_failed(),
            )
            .await
            .expect_err("stream read error must return IoError");
            assert_eq!(err.code, AppErrorCode::IoError);
            assert!(!err_monitor.is_stdout_eof());
            assert!(err_monitor.is_stdout_failed());
            assert!(err_monitor.has_read_failure());
            assert!(!err_monitor.all_pipes_eof());

            // 2. 未达真实 EOF 却提前返回 Ok(())：标记失败且报错
            let premature_monitor = platform::PipeEofMonitor::new(true, false);
            let mut premature_task = Some(tokio::spawn(async { Ok::<(), std::io::Error>(()) }));
            let premature_err = poll_stream_task(
                &mut premature_task,
                tokio::time::Instant::now() + Duration::from_secs(2),
                false,
                || premature_monitor.is_stdout_eof(),
                || premature_monitor.mark_stdout_failed(),
            )
            .await
            .expect_err("reader finishing without EOF must fail");
            assert_eq!(premature_err.code, AppErrorCode::IoError);
            assert!(!premature_monitor.is_stdout_eof());
            assert!(premature_monitor.is_stdout_failed());
            assert!(!premature_monitor.all_pipes_eof());

            // 3. 任务被意外取消（abort_on_timeout=false）：标记失败且报错
            let cancel_monitor = platform::PipeEofMonitor::new(false, true);
            let handle = tokio::spawn(async {
                std::future::pending::<()>().await;
                Ok::<(), std::io::Error>(())
            });
            handle.abort();
            let mut cancel_task = Some(handle);
            let cancel_err = poll_stream_task(
                &mut cancel_task,
                tokio::time::Instant::now() + Duration::from_secs(2),
                false,
                || cancel_monitor.is_stderr_eof(),
                || cancel_monitor.mark_stderr_failed(),
            )
            .await
            .expect_err("unexpected task cancellation must return IoError");
            assert_eq!(cancel_err.code, AppErrorCode::IoError);
            assert!(!cancel_monitor.is_stderr_eof());
            assert!(cancel_monitor.is_stderr_failed());
            assert!(!cancel_monitor.all_pipes_eof());

            // 4. 超时并主动 abort（abort_on_timeout=true）：标记失败而非 EOF
            let timeout_monitor = platform::PipeEofMonitor::new(true, false);
            let mut hanging_task = Some(tokio::spawn(async {
                std::future::pending::<()>().await;
                Ok::<(), std::io::Error>(())
            }));
            let timed_out = poll_stream_task(
                &mut hanging_task,
                tokio::time::Instant::now() + Duration::from_millis(20),
                true,
                || timeout_monitor.is_stdout_eof(),
                || timeout_monitor.mark_stdout_failed(),
            )
            .await
            .expect("abort_on_timeout returns Ok(true)");
            assert!(timed_out);
            assert!(!timeout_monitor.is_stdout_eof());
            assert!(timeout_monitor.is_stdout_failed());
            assert!(!timeout_monitor.all_pipes_eof());

            // 5. 真正观测到 EOF 后返回 Ok(())：保持 EOF 且无失败
            let ok_monitor = platform::PipeEofMonitor::new(true, false);
            let ok_monitor_clone = ok_monitor.clone();
            let mut ok_task = Some(tokio::spawn(async move {
                ok_monitor_clone.mark_stdout_eof();
                Ok::<(), std::io::Error>(())
            }));
            let ok_timed_out = poll_stream_task(
                &mut ok_task,
                tokio::time::Instant::now() + Duration::from_secs(2),
                false,
                || ok_monitor.is_stdout_eof(),
                || ok_monitor.mark_stdout_failed(),
            )
            .await
            .expect("true EOF must succeed");
            assert!(!ok_timed_out);
            assert!(ok_monitor.is_stdout_eof());
            assert!(!ok_monitor.is_stdout_failed());
            assert!(ok_monitor.all_pipes_eof());
        });
    }

    #[test]
    fn drain_failure_after_normal_exit_triggers_explicit_tree_termination_and_propagates_error() {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let dir_guard = ExclusiveTempDir::new_or_panic("turret-drain-fail-cleanup");
            let pid_file = dir_guard.path().join("desc.pid");
            let pid_file_str = pid_file.to_string_lossy().into_owned();

            // 根进程派生长期存活的孙进程后原子落盘 PID 并立刻正常 exit 0
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args([
                "-c",
                "sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exit 0",
                "_",
                &pid_file_str,
            ]);
            let (mut child, mut tree) =
                platform::spawn_supervised_async(cmd).expect("spawn supervised child");

            let mut desc_pid: Option<u32> = None;
            for _ in 0..150 {
                if let Ok(content) = std::fs::read_to_string(&pid_file) {
                    if let Ok(parsed) = content.trim().parse::<u32>() {
                        if parsed > 0 {
                            desc_pid = Some(parsed);
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let desc_pid = desc_pid.expect("descendant pid should be recorded");
            assert!(
                platform::is_process_alive(desc_pid),
                "descendant {desc_pid} should be alive before drain failure"
            );

            let stdout_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
            let stderr_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
            let pipe_monitor = platform::PipeEofMonitor::new(true, true);

            // 剥离真实 stdout 读取句柄交由隔离哑监控器持有，用故障任务注入排流读取错误
            let dummy_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
            let dummy_monitor = platform::PipeEofMonitor::new(true, false);
            let dummy_stdout_task = child.spawn_stdout_reader(dummy_sink, dummy_monitor);

            let failing_stdout_task = Some(tokio::spawn(async {
                Err::<(), std::io::Error>(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "injected drain read failure",
                ))
            }));
            let stderr_task =
                child.spawn_stderr_reader(Arc::clone(&stderr_sink), pipe_monitor.clone());
            if stderr_task.is_none() {
                pipe_monitor.mark_stderr_eof();
            }
            tree.set_pipe_eof_monitor(pipe_monitor.clone());

            let err = ProcessRunner::drive_supervised_command(
                SupervisedRunParts {
                    program_label: "/bin/sh".to_string(),
                    child,
                    tree,
                    stdout_sink,
                    stderr_sink,
                    pipe_monitor,
                    stdout_task: failing_stdout_task,
                    stderr_task,
                },
                None,
                Some(Duration::from_secs(5)),
            )
            .await
            .expect_err("drain failure must propagate IoError after explicit tree termination");

            if let Some(handle) = dummy_stdout_task {
                handle.abort();
                let _ = handle.await;
            }

            assert_eq!(err.code, AppErrorCode::IoError);
            assert!(
                err.message.contains("injected drain read failure"),
                "expected original drain error to be propagated, got: {}",
                err.message
            );
            assert!(
                err.message.contains("process tree termination"),
                "expected explicit process tree termination diagnostic, got: {}",
                err.message
            );
            assert!(
                !platform::is_process_alive(desc_pid),
                "descendant {desc_pid} must be killed by explicit tree termination after drain failure"
            );
        });
    }
}
