use super::*;

/// 子进程终止流程的首次触发原因（W3A-R3-P1-02：明确区分受控限流与其他中止来源）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminationInitiator {
    /// 进程自然完成且无异常中止触发
    None,
    /// 外部调用方主动取消
    ExternalCancel,
    /// 触达 stdout 内存上限后的受控提前终止
    EarlyStopStdoutLimit,
    /// 命令执行超时
    Timeout,
    /// 进程退出后管道排空超时
    StreamDrainTimeout,
    /// 等待子进程或管道读取发生系统异常
    WaitOrPipeError,
}

/// 在发送任何终止信号前首次观测到的子进程自然退出状态（W3A-R3-P1-02）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstObservedExit {
    /// 在发送终止信号前子进程尚未退出
    NotExitedBeforeSignal,
    /// 在发送终止信号前子进程已正常以退出码 0 结束
    NaturalSuccess,
    /// 在发送终止信号前子进程已自行以非零退出码失败
    NaturalNonZeroExit(i32),
    /// 在发送终止信号前子进程已自行异常退出（如 POSIX 信号终止，`code()` 为 `None`）
    NaturalAbnormalOrSignalExit,
}

impl FirstObservedExit {
    /// 根据退出状态归类发信号前的自然退出类别（不丢失信号异常退出）
    fn from_status(status: std::process::ExitStatus) -> Self {
        if status.success() {
            Self::NaturalSuccess
        } else if let Some(code) = status.code() {
            Self::NaturalNonZeroExit(code)
        } else {
            Self::NaturalAbnormalOrSignalExit
        }
    }

    /// 是否在发信号前已观测到自然异常退出（非零退出码或信号异常终止）
    pub fn is_natural_failure(self) -> bool {
        matches!(
            self,
            Self::NaturalNonZeroExit(_) | Self::NaturalAbnormalOrSignalExit
        )
    }
}

/// 有界 stdout 采集执行结果（W3A-R2-P1-04 / W3A-R3-P1-02）：
/// 独立表达“因触达 stdout 预算而主动受控终止”与子进程自身真实退出状态，严禁把命令真实非零失败或信号异常退出覆盖为受控截断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedStdoutCommandOutput {
    pub output: CommandOutput,
    /// stdout 是否实际达到并截断了采集上限
    pub stdout_limit_reached: bool,
    /// 本次进程结束是否由达到 stdout 上限后的受控提前终止引起（未发生外部取消、未超时，且子进程未在发信号前自然异常退出）
    pub controlled_truncation: bool,
    /// 首次触发终止流程的原因
    pub termination_initiator: TerminationInitiator,
    /// 在发送终止信号前首次观测到的子进程自然退出状态
    pub first_observed_exit: FirstObservedExit,
}

/// 仅测试用：进程已启动后（`spawn_supervised_async` 成功之后）的确定性异常注入（W3A-R3-P1-08 / W3A-R4-P1-01）
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) enum ProcessRunnerPostSpawnFault {
    /// 进程树退出未确认（先真实终止测试进程树防泄漏，再注入 `ExitUnconfirmed`）
    ExitUnconfirmed(String),
    /// 输出管道读取失败（先真实终止测试进程树防泄漏，再注入管道读错）
    PipeReadFailed(String),
    /// 已启动写进程执行超时并返回 `Ok(CommandOutput { timed_out: true, success: false, .. })`
    TimedOut,
    /// 已启动写进程流排空超时并返回 `Ok(CommandOutput { stream_drain_timed_out: true, success: false, .. })`
    StreamDrainTimedOut,
    /// 已启动写进程被信号终止并返回 `Ok(CommandOutput { status_code: None, success: false, .. })`
    TerminatedBySignal,
}

#[cfg(test)]
static POST_SPAWN_FAULTS_BY_CWD: OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, ProcessRunnerPostSpawnFault>>,
> = OnceLock::new();

#[cfg(test)]
fn post_spawn_fault_registry(
) -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, ProcessRunnerPostSpawnFault>> {
    POST_SPAWN_FAULTS_BY_CWD.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
fn normalize_fault_cwd_key(cwd: &Path) -> PathBuf {
    std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

/// 仅测试用：按目标仓库规范工作目录登记下一次受追踪写主进程（`spawned_flag.is_some()`）已启动后的一次性故障注入，彻底杜绝并发测试线程与只读子进程串扰
#[cfg(test)]
pub(crate) fn set_next_post_spawn_fault_for_test(
    repo_cwd: &Path,
    fault: Option<ProcessRunnerPostSpawnFault>,
) {
    let key = normalize_fault_cwd_key(repo_cwd);
    let mut guard = post_spawn_fault_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match fault {
        Some(f) => {
            guard.insert(key, f);
        }
        None => {
            guard.remove(&key);
        }
    }
}

#[cfg(test)]
fn take_post_spawn_fault_for_cwd_for_test(cwd: Option<&Path>) -> Option<ProcessRunnerPostSpawnFault> {
    let cwd = cwd?;
    let key = normalize_fault_cwd_key(cwd);
    let mut guard = post_spawn_fault_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.remove(&key)
}

/// 为已启动子进程后的执行器异常统一合并“已启动、结果未知、禁止自动重试”元数据（W3A-R3-P1-08）
fn mark_error_after_process_spawn(mut err: AppError) -> AppError {
    err.retryable = false;
    let mut map = match err.details.take() {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(other) => {
            let mut m = serde_json::Map::new();
            m.insert("previousDetails".to_string(), other);
            m
        }
        None => serde_json::Map::new(),
    };
    map.insert("processSpawned".to_string(), serde_json::Value::Bool(true));
    map.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(true),
    );
    map.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    err.with_sanitized_details(serde_json::Value::Object(map))
}

/// 内部单次监管执行详尽状态
pub(super) struct SupervisedRunOutcome {
    output: CommandOutput,
    termination_initiator: TerminationInitiator,
    first_observed_exit: FirstObservedExit,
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

    /// 判断当前执行器是否处于 D0 隔离模式
    pub fn is_d0_isolated(&self) -> bool {
        self.env_state.is_d0_isolated()
    }

    /// 核验当前执行器在构造或执行 Git 子进程前隔离环境已完整建立（P0-R8-05，fail-closed）
    pub fn ensure_git_isolation_ready(&self) -> Result<(), AppError> {
        self.env_state.ensure_git_isolation_ready(&self.extra_envs)
    }

    /// 核验当前执行器结合单次附加环境变量覆盖后隔离环境已完整建立（P0-R8-05，fail-closed）
    pub fn ensure_git_isolation_ready_with_extra(
        &self,
        extra_envs: &[(OsString, OsString)],
    ) -> Result<(), AppError> {
        if extra_envs.is_empty() {
            return self.ensure_git_isolation_ready();
        }
        let mut combined = self.extra_envs.clone();
        combined.extend(extra_envs.iter().cloned());
        self.env_state.ensure_git_isolation_ready(&combined)
    }

    /// 测试专用：对已有 `std::process::Command` 执行与 `run_command` 同源的隔离环境补齐与继承 `GIT_*` 剥离，便于精确断言 `git --version` 探针环境
    #[cfg(test)]
    pub(crate) fn prepare_command_envs_for_test(
        &self,
        cmd: &mut std::process::Command,
    ) -> Result<(), AppError> {
        self.apply_missing_isolation_envs(cmd, false)?;
        platform::strip_unconfigured_inherited_git_env(cmd);
        Ok(())
    }

    /// 按跨平台环境变量名匹配规则将缺失的受控隔离变量补齐到命令（保留命令上已显式设置的非移除键值，并强制执行 P0-R8-05 隔离完整性闸门）
    fn apply_missing_isolation_envs(
        &self,
        cmd: &mut std::process::Command,
        non_interactive: bool,
    ) -> Result<(), AppError> {
        if let Some(reason) = self.env_state.isolation_init_error() {
            return Err(AppError::io_error(format!(
                "独立隔离实例的 Git 隔离环境初始化失败，已按 fail-closed 拒绝执行 Git 操作: {reason}"
            )));
        }
        let mut default_iso_envs = self.env_state.default_git_env_overrides();
        if default_iso_envs.is_empty() && crate::desktop::is_isolated_data_dir_env_set() {
            // 进程设置了隔离环境变量但隔离运行时尚未初始化时 fail-closed 拒绝，绝不放行未隔离 Git 子进程
            if let Some(iso) = crate::desktop::get_initialized_isolated_runtime()? {
                default_iso_envs = iso.git_env_overrides();
            }
        }
        if self.extra_envs.is_empty() && default_iso_envs.is_empty() {
            // D0 隔离模式下绝不允许凭空覆盖放行，必须核验命令上本身已完整覆盖隔离变量
            self.env_state.ensure_git_isolation_ready_for_command(cmd)?;
            return Ok(());
        }

        let target = platform::current_platform();
        let mut explicit_keys: Vec<OsString> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.map(|_| k.to_os_string()))
            .collect();
        let has_explicit_key = |keys: &[OsString], key: &OsStr| -> bool {
            keys.iter()
                .any(|existing| platform::env_keys_match_for_target(target, existing, key))
        };

        // 按实际生效优先级合并：默认隔离覆盖在前，附加 extra_envs 在后（后覆盖前，按当前平台大小写语义去重）
        let mut effective_overrides: Vec<(OsString, OsString)> = Vec::new();
        for (key, value) in default_iso_envs.iter().chain(self.extra_envs.iter()) {
            if is_protected_runner_env_key(key) {
                continue;
            }
            if non_interactive && is_runner_non_interactive_blocked_key(key) {
                continue;
            }
            if let Some(slot) = effective_overrides
                .iter_mut()
                .find(|(existing_k, _)| platform::env_keys_match_for_target(target, existing_k, key))
            {
                slot.0 = key.clone();
                slot.1 = value.clone();
            } else {
                effective_overrides.push((key.clone(), value.clone()));
            }
        }

        for (key, value) in &effective_overrides {
            if has_explicit_key(&explicit_keys, key) {
                continue;
            }
            cmd.env(key, value);
            explicit_keys.push(key.clone());
        }
        self.env_state.ensure_git_isolation_ready_for_command(cmd)?;
        Ok(())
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
        let default_iso_envs = self.env_state.default_git_env_overrides();
        // P0-R9-01：先写入默认隔离覆盖，再按顺序叠加 extra_envs（附加覆盖优先且同列表内后覆盖前）
        for (key, value) in default_iso_envs.iter().chain(self.extra_envs.iter()) {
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

    /// 将 `CommandSpec` 组装为绑定合并 `PATH` 与独立进程组的 `tokio::process::Command`（严格传播隔离环境校验错误，绝不静默放行，P0-R8-05）
    pub fn build_tokio_command(
        &self,
        spec: &CommandSpec,
    ) -> Result<tokio::process::Command, AppError> {
        let os_spec = platform::OsCommandSpec {
            program: OsString::from(&spec.program),
            args: spec.args.iter().map(OsString::from).collect(),
            cwd: spec.cwd.as_deref().map(PathBuf::from),
            policy: spec.policy.clone(),
        };
        let mut std_cmd = platform::build_std_command_os(&os_spec);
        platform::prepare_process_group(&mut std_cmd);
        self.apply_missing_isolation_envs(
            &mut std_cmd,
            matches!(spec.policy.auth_mode, AuthMode::BackgroundNonInteractive),
        )?;
        std_cmd.env("PATH", self.env_state.merged_path_env());

        let mut cmd = tokio::process::Command::from(std_cmd);
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Ok(cmd)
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

    /// 以严格有界的 stdout 内存预算执行受监管只读/辅助子进程（防止超大 Diff 或二进制输出撑爆内存，W3A-R2-P1-04）：
    /// - stdout 累计超过 `max_stdout_bytes` 时立即停止追加并触发受控整树终止；
    /// - 独立返回 `stdout_limit_reached` 与 `controlled_truncation`，原样保留子进程真实退出码与 `success`，
    ///   若命令在限流前已以非零退出码真实失败，绝不将其伪装为 `success = true`。
    pub async fn run_command_with_stdout_limit(
        &self,
        mut cmd: std::process::Command,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
        max_stdout_bytes: usize,
    ) -> Result<BoundedStdoutCommandOutput, AppError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Ok(BoundedStdoutCommandOutput {
                output: CommandOutput {
                    status_code: None,
                    success: false,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    cancelled: true,
                    timed_out: false,
                    stream_drain_timed_out: false,
                },
                stdout_limit_reached: false,
                controlled_truncation: false,
                termination_initiator: TerminationInitiator::ExternalCancel,
                first_observed_exit: FirstObservedExit::NotExitedBeforeSignal,
            });
        }

        let program_label = cmd.get_program().to_string_lossy().into_owned();
        self.apply_missing_isolation_envs(&mut cmd, false)?;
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

        let cancel_permit = match cancel {
            Some(tok) => match tok.try_acquire_spawn_permit() {
                Some(p) => Some(p),
                None => {
                    return Ok(BoundedStdoutCommandOutput {
                        output: CommandOutput {
                            status_code: None,
                            success: false,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                            cancelled: true,
                            timed_out: false,
                            stream_drain_timed_out: false,
                        },
                        stdout_limit_reached: false,
                        controlled_truncation: false,
                        termination_initiator: TerminationInitiator::ExternalCancel,
                        first_observed_exit: FirstObservedExit::NotExitedBeforeSignal,
                    });
                }
            },
            None => None,
        };
        let spawn_result = platform::spawn_supervised_async(cmd);
        drop(cancel_permit);
        let (mut child, mut tree) = spawn_result.map_err(|err| {
            AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
        })?;

        let stdout_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stderr_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pipe_monitor = platform::PipeEofMonitor::new(true, true);
        let limit_exceeded = Arc::new(AtomicBool::new(false));
        let limit_cancel = CancellationToken::new();

        let sink_for_cb = Arc::clone(&stdout_sink);
        let exceeded_for_cb = Arc::clone(&limit_exceeded);
        let cancel_for_cb = limit_cancel.clone();
        let stdout_task = child.spawn_stdout_consumer(
            move |chunk| {
                if exceeded_for_cb.load(Ordering::Acquire) {
                    return;
                }
                let mut guard = match sink_for_cb.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                let remaining = max_stdout_bytes.saturating_sub(guard.len());
                if chunk.len() <= remaining {
                    guard.extend_from_slice(chunk);
                } else {
                    if remaining > 0 {
                        guard.extend_from_slice(&chunk[..remaining]);
                    }
                    exceeded_for_cb.store(true, Ordering::Release);
                    cancel_for_cb.cancel();
                }
            },
            pipe_monitor.clone(),
        );
        if stdout_task.is_none() {
            pipe_monitor.mark_stdout_eof();
        }
        let stderr_task = child.spawn_stderr_reader(Arc::clone(&stderr_sink), pipe_monitor.clone());
        if stderr_task.is_none() {
            pipe_monitor.mark_stderr_eof();
        }
        tree.set_pipe_eof_monitor(pipe_monitor.clone());

        let run_outcome = Self::drive_supervised_command_inner(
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
            Some(&limit_cancel),
            timeout,
            None,
        )
        .await?;

        let stdout_limit_reached = limit_exceeded.load(Ordering::Acquire);
        let controlled_truncation = stdout_limit_reached
            && run_outcome.termination_initiator == TerminationInitiator::EarlyStopStdoutLimit
            && !run_outcome.first_observed_exit.is_natural_failure()
            && !run_outcome.output.cancelled
            && !cancel.is_some_and(CancellationToken::is_cancelled)
            && !run_outcome.output.timed_out
            && !run_outcome.output.stream_drain_timed_out;
        Ok(BoundedStdoutCommandOutput {
            output: run_outcome.output,
            stdout_limit_reached,
            controlled_truncation,
            termination_initiator: run_outcome.termination_initiator,
            first_observed_exit: run_outcome.first_observed_exit,
        })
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
        // P1-01：在剥离未配置继承 `GIT_*` 之前，先补齐冻结 ipc.rs 版本探针等入口缺失的 D0 隔离环境变量
        self.apply_missing_isolation_envs(&mut cmd, false)?;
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

        // 启动紧邻边界同步检查：先执行同步 pre_spawn_check 获取会话启动许可，
        // 随后在仍持会话许可下原子获取取消启动许可并复核取消态（锁序严格为 SessionLaunchPermit -> CancelSpawnPermit），
        // 跨越 spawn_supervised_async 彻底消除 pre_spawn_check 耗时期间与实际 spawn 之间的取消空档（W3A-R2-P1-14）。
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
        let cancel_permit = match cancel {
            Some(tok) => match tok.try_acquire_spawn_permit() {
                Some(p) => Some(p),
                None => {
                    drop(launch_permit);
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
            },
            None => None,
        };
        #[cfg(test)]
        let cmd_cwd_for_fault = cmd.get_current_dir().map(Path::to_path_buf);
        let spawn_result = platform::spawn_supervised_async(cmd);
        drop(cancel_permit);
        drop(launch_permit);

        let (mut child, mut tree) = spawn_result.map_err(|err| {
            AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
        })?;
        if let Some(flag) = spawned_flag {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        on_spawned();

        #[cfg(test)]
        let injected_fault = if spawned_flag.is_some() {
            take_post_spawn_fault_for_cwd_for_test(cmd_cwd_for_fault.as_deref())
        } else {
            None
        };
        #[cfg(not(test))]
        let injected_fault: Option<()> = None;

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

        Self::drive_supervised_command_inner(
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
            None,
            timeout,
            injected_fault,
        )
        .await
        .map(|o| o.output)
        .map_err(mark_error_after_process_spawn)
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

    #[cfg(test)]
    pub(super) async fn drive_supervised_command(
        parts: SupervisedRunParts,
        cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
    ) -> Result<CommandOutput, AppError> {
        let outcome =
            Self::drive_supervised_command_inner(parts, cancel, None, timeout, None).await?;
        Ok(outcome.output)
    }

    pub(super) async fn drive_supervised_command_inner(
        parts: SupervisedRunParts,
        cancel: Option<&CancellationToken>,
        early_stop_cancel: Option<&CancellationToken>,
        timeout: Option<Duration>,
        #[cfg(test)] mut injected_fault: Option<ProcessRunnerPostSpawnFault>,
        #[cfg(not(test))] _injected_fault: Option<()>,
    ) -> Result<SupervisedRunOutcome, AppError> {
        let SupervisedRunParts {
            program_label,
            mut child,
            mut tree,
            stdout_sink,
            stderr_sink,
            pipe_monitor,
            mut stdout_task,
            mut stderr_task,
        } = parts;

        let signal_sent = Arc::new(AtomicBool::new(false));
        tree.set_signal_sent_flag(Arc::clone(&signal_sent));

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
        let mut early_stopped = false;
        let mut timed_out = false;
        let mut stream_drain_timed_out = false;
        let mut status_opt: Option<std::process::ExitStatus> = None;
        let mut termination_initiator = TerminationInitiator::None;
        let mut first_observed_exit = FirstObservedExit::NotExitedBeforeSignal;
        let mut pending_err: Option<AppError> = None;
        #[cfg(test)]
        let mut injected_output_fault: Option<ProcessRunnerPostSpawnFault> = None;

        let record_initiator =
            |slot: &mut TerminationInitiator, candidate: TerminationInitiator| {
                if *slot == TerminationInitiator::None {
                    *slot = candidate;
                }
            };
        let record_pre_signal_exit = |slot: &mut FirstObservedExit,
                                      status: std::process::ExitStatus,
                                      already_signaled: bool| {
            if !already_signaled && *slot == FirstObservedExit::NotExitedBeforeSignal {
                *slot = FirstObservedExit::from_status(status);
            }
        };

        let wait_outcome = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut early_stop_fut = std::pin::pin!(async {
                match early_stop_cancel {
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

            // W3A-R3-P1-02：优先轮询 cancel / timeout / child.wait，再轮询 early_stop，避免子进程自然非零或信号异常退出被早停抢占掩盖
            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    cancelled = true;
                    record_initiator(&mut termination_initiator, TerminationInitiator::ExternalCancel);
                    return std::task::Poll::Ready(None);
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    timed_out = true;
                    record_initiator(&mut termination_initiator, TerminationInitiator::Timeout);
                    return std::task::Poll::Ready(None);
                }
                if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                    return std::task::Poll::Ready(Some(res));
                }
                if early_stop_fut.as_mut().poll(cx).is_ready() {
                    early_stopped = true;
                    record_initiator(
                        &mut termination_initiator,
                        TerminationInitiator::EarlyStopStdoutLimit,
                    );
                    return std::task::Poll::Ready(None);
                }
                std::task::Poll::Pending
            })
            .await
        };

        if let Some(res) = wait_outcome {
            match res {
                Ok(status) => {
                    status_opt = Some(status);
                    record_pre_signal_exit(&mut first_observed_exit, status, false);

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

                        // W3A-R3-P1-02：根进程已自然退出，不再让 early_stop_fut 打断已关闭写端的短排流（避免 stdout_task 尚未读到 Ok(0) EOF 被误判为未知持管者）
                        std::future::poll_fn(|cx| {
                            if cancel_fut.as_mut().poll(cx).is_ready() {
                                cancelled = true;
                                record_initiator(
                                    &mut termination_initiator,
                                    TerminationInitiator::ExternalCancel,
                                );
                                return std::task::Poll::Ready(Ok(DrainOutcome {
                                    timed_out: false,
                                }));
                            }
                            if timeout_fut.as_mut().poll(cx).is_ready() {
                                timed_out = true;
                                record_initiator(
                                    &mut termination_initiator,
                                    TerminationInitiator::Timeout,
                                );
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
                                record_initiator(
                                    &mut termination_initiator,
                                    TerminationInitiator::StreamDrainTimeout,
                                );
                            }
                        }
                        Err(err) => {
                            record_initiator(
                                &mut termination_initiator,
                                TerminationInitiator::WaitOrPipeError,
                            );
                            pending_err = Some(err.with_sanitized_details(serde_json::json!({
                                "processFailureKind": "wait_or_drain_failed",
                                "exitUnconfirmed": false,
                            })));
                        }
                    }
                }
                Err(err) => {
                    record_initiator(
                        &mut termination_initiator,
                        TerminationInitiator::WaitOrPipeError,
                    );
                    pending_err = Some(
                        AppError::io_error(format!(
                            "Failed waiting for process '{program_label}': {err}"
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "processFailureKind": "wait_or_drain_failed",
                            "exitUnconfirmed": false,
                        })),
                    );
                }
            }
        }

        #[cfg(test)]
        let needs_fault_termination = matches!(
            injected_fault,
            Some(
                ProcessRunnerPostSpawnFault::ExitUnconfirmed(_)
                    | ProcessRunnerPostSpawnFault::PipeReadFailed(_)
            )
        );
        #[cfg(not(test))]
        let needs_fault_termination = false;

        if cancelled
            || early_stopped
            || timed_out
            || stream_drain_timed_out
            || pending_err.is_some()
            || pipe_monitor.has_read_failure()
            || needs_fault_termination
        {
            if pipe_monitor.has_read_failure() {
                record_initiator(
                    &mut termination_initiator,
                    TerminationInitiator::WaitOrPipeError,
                );
            }
            if status_opt.is_none() {
                if let Ok(Some(exit_status)) = child.try_wait() {
                    status_opt = Some(exit_status);
                    // W3A-R3-P1-02：在发送任何终止信号前子进程已退出（无论非零退出码还是 POSIX 信号异常 `code() == None`），一律保留为真实自然退出
                    record_pre_signal_exit(
                        &mut first_observed_exit,
                        exit_status,
                        signal_sent.load(Ordering::Acquire),
                    );
                }
            }
            // W3A-R3-P1-02：若仅因 stdout 超限触发 early_stop 且尚无外部取消/超时，在发送终止信号前给予极短（25ms）收敛窗口：
            // 1) 让输出刚超限随即自然非零退出或信号崩溃的短命进程得以自然落定真实退出码，不被 SIGTERM 抢杀掩盖；
            // 2) 若在窗口内自然退出则立刻排空已关闭写端的剩余管道至真实 EOF，避免单线程/忙时 stdout_task 尚未调度读到 Ok(0) 被误锁为未知持管者；
            // 3) 期间 `stdout_task` 继续丢弃超限字节，内存保持严格有界，且外部取消/总超时可 0ms 立即打断。
            if status_opt.is_none()
                && early_stopped
                && !cancelled
                && !timed_out
                && !stream_drain_timed_out
                && pending_err.is_none()
                && !pipe_monitor.has_read_failure()
                && !needs_fault_termination
            {
                let grace_deadline = tokio::time::Instant::now() + Duration::from_millis(25);
                let effective_deadline = match deadline {
                    Some(dl) => dl.min(grace_deadline),
                    None => grace_deadline,
                };
                let mut cancel_fut = std::pin::pin!(async {
                    match cancel {
                        Some(token) => token.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                });
                let mut grace_fut = std::pin::pin!(tokio::time::sleep_until(effective_deadline));
                let mut wait_fut = std::pin::pin!(child.wait());
                let early_grace_res = std::future::poll_fn(|cx| {
                    if cancel_fut.as_mut().poll(cx).is_ready() {
                        cancelled = true;
                        record_initiator(
                            &mut termination_initiator,
                            TerminationInitiator::ExternalCancel,
                        );
                        return std::task::Poll::Ready(None);
                    }
                    if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                        return std::task::Poll::Ready(Some(res));
                    }
                    if grace_fut.as_mut().poll(cx).is_ready() {
                        if deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl) {
                            timed_out = true;
                            record_initiator(
                                &mut termination_initiator,
                                TerminationInitiator::Timeout,
                            );
                        }
                        return std::task::Poll::Ready(None);
                    }
                    std::task::Poll::Pending
                })
                .await;
                if let Some(Ok(exit_status)) = early_grace_res {
                    status_opt = Some(exit_status);
                    record_pre_signal_exit(
                        &mut first_observed_exit,
                        exit_status,
                        signal_sent.load(Ordering::Acquire),
                    );
                }
            }
            let root_exited_early = status_opt.is_some();
            // W3A-R3-P1-02：若早停触发时根进程已自然退出，先短时排空已关闭写端的剩余缓冲至真实 EOF，
            // 避免 stdout_task 尚未调度读到 Ok(0) 就被 terminate_tree_async 误锁为未知持管者（真有孤儿持管时仍不 EOF 并正常拦截）
            if root_exited_early
                && early_stopped
                && !cancelled
                && !timed_out
                && !stream_drain_timed_out
                && pending_err.is_none()
                && !pipe_monitor.all_pipes_eof()
                && !pipe_monitor.has_read_failure()
            {
                let _ = drain_streams_bounded(
                    &mut stdout_task,
                    &mut stderr_task,
                    &pipe_monitor,
                    Duration::from_millis(100),
                    false,
                )
                .await;
            }
            let signal_sent_for_reap = Arc::clone(&signal_sent);
            let term_outcome = if let Some(tree) = guard.tree.as_mut() {
                tree.terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(exit_status)) = child.try_wait() {
                                status_opt = Some(exit_status);
                                record_pre_signal_exit(
                                    &mut first_observed_exit,
                                    exit_status,
                                    signal_sent_for_reap.load(Ordering::Acquire),
                                );
                            }
                        }
                    },
                )
                .await
            } else {
                platform::TerminationOutcome::ConfirmedExited
            };

            #[cfg(test)]
            let term_outcome = if let Some(fault) = injected_fault.take() {
                match fault {
                    ProcessRunnerPostSpawnFault::ExitUnconfirmed(detail) => {
                        platform::TerminationOutcome::ExitUnconfirmed(detail)
                    }
                    ProcessRunnerPostSpawnFault::PipeReadFailed(detail) => {
                        pipe_monitor.mark_stdout_failed();
                        if pending_err.is_none() {
                            pending_err = Some(
                                AppError::io_error(format!(
                                    "Pipe read failure prevented verifying EOF for '{program_label}': {detail}"
                                ))
                                .with_sanitized_details(serde_json::json!({
                                    "processFailureKind": "pipe_read_failed",
                                    "exitUnconfirmed": false,
                                })),
                            );
                        }
                        term_outcome
                    }
                    other => {
                        injected_output_fault = Some(other);
                        term_outcome
                    }
                }
            } else {
                term_outcome
            };

            match term_outcome {
                platform::TerminationOutcome::ConfirmedExited => {}
                platform::TerminationOutcome::TerminationFailed(detail) => {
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
                    return Err(
                        AppError::io_error(err_message).with_sanitized_details(serde_json::json!({
                            "processFailureKind": "termination_failed",
                            "exitUnconfirmed": true,
                        })),
                    );
                }
                platform::TerminationOutcome::ExitUnconfirmed(detail) => {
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
                            "{} (process tree exit unconfirmed for '{program_label}': {detail})",
                            err.message
                        ),
                        None => {
                            format!(
                                "Failed to confirm process tree exit for '{program_label}': {detail}"
                            )
                        }
                    };
                    return Err(
                        AppError::io_error(err_message).with_sanitized_details(serde_json::json!({
                            "processFailureKind": "exit_unconfirmed",
                            "exitUnconfirmed": true,
                        })),
                    );
                }
            }

            if status_opt.is_none() {
                if let Ok(Ok(status)) =
                    tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, child.wait()).await
                {
                    status_opt = Some(status);
                    record_pre_signal_exit(
                        &mut first_observed_exit,
                        status,
                        signal_sent.load(Ordering::Acquire),
                    );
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
                        record_initiator(
                            &mut termination_initiator,
                            TerminationInitiator::StreamDrainTimeout,
                        );
                    }
                }
                Err(err) => {
                    if pending_err.is_none() {
                        pending_err = Some(err.with_sanitized_details(serde_json::json!({
                            "processFailureKind": "wait_or_drain_failed",
                            "exitUnconfirmed": false,
                        })));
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
            ))
            .with_sanitized_details(serde_json::json!({
                "processFailureKind": "pipe_read_failed",
                "exitUnconfirmed": false,
            })));
        }

        guard.completed_cleanly = true;

        let stdout_bytes = take_sink_bytes(&stdout_sink);
        let stderr_bytes = take_sink_bytes(&stderr_sink);
        #[allow(unused_mut)]
        let mut status_code = status_opt.and_then(|s| s.code());
        #[allow(unused_mut)]
        let mut success = !cancelled
            && !timed_out
            && !stream_drain_timed_out
            && status_opt.is_some_and(|s| s.success());

        #[cfg(test)]
        if let Some(output_fault) = injected_output_fault.take().or_else(|| injected_fault.take()) {
            match output_fault {
                ProcessRunnerPostSpawnFault::TimedOut => {
                    timed_out = true;
                    stream_drain_timed_out = false;
                    status_code = None;
                    success = false;
                }
                ProcessRunnerPostSpawnFault::StreamDrainTimedOut => {
                    timed_out = false;
                    stream_drain_timed_out = true;
                    success = false;
                }
                ProcessRunnerPostSpawnFault::TerminatedBySignal => {
                    timed_out = false;
                    stream_drain_timed_out = false;
                    status_code = None;
                    success = false;
                }
                ProcessRunnerPostSpawnFault::ExitUnconfirmed(_)
                | ProcessRunnerPostSpawnFault::PipeReadFailed(_) => {}
            }
        }

        Ok(SupervisedRunOutcome {
            output: CommandOutput {
                status_code,
                success,
                stdout: stdout_bytes,
                stderr: stderr_bytes,
                cancelled,
                timed_out,
                stream_drain_timed_out,
            },
            termination_initiator,
            first_observed_exit,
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
