use super::*;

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

    pub(super) async fn drive_supervised_command(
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
