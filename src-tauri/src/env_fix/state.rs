use super::*;

pub(super) const LOGIN_PATH_START_MARKER: &str = "__TURRET_PATH_START__";
pub(super) const LOGIN_PATH_END_MARKER: &str = "__TURRET_PATH_END__";
pub(super) const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);
pub(super) const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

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
pub(super) struct EnvFixInner {
    pub(super) status: EnvPathStatus,
    pub(super) paths: Vec<PathBuf>,
    pub(super) initial_fallback_paths: Vec<PathBuf>,
    pub(super) applied_generation: u64,
    pub(super) diagnostic: Option<String>,
}

/// 非阻塞环境 PATH 管理状态（首帧立即使用内置系统路径，后台异步融合登录 Shell 环境；D0 隔离模式下禁用真实登录 Shell 并注入受控 Git 隔离变量）
#[derive(Debug, Clone)]
pub struct EnvFixState {
    pub(super) inner: Arc<RwLock<EnvFixInner>>,
    pub(super) initial_system_path: OsString,
    pub(super) generation: Arc<AtomicU64>,
    pub(super) refresh_started: Arc<AtomicBool>,
    pub(super) isolated_mode: Arc<AtomicBool>,
    pub(super) isolated_git_env_overrides: Arc<RwLock<Vec<(OsString, OsString)>>>,
    /// 独立隔离实例的 Git 隔离环境创建失败诊断（P0-R8-05：持久化保存，未修复前一切 Git 子进程按 fail-closed 直接拒绝）
    pub(super) isolation_init_error: Arc<RwLock<Option<String>>>,
}

pub(super) enum RefreshExtractOutcome {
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
            isolated_mode: Arc::new(AtomicBool::new(false)),
            isolated_git_env_overrides: Arc::new(RwLock::new(Vec::new())),
            isolation_init_error: Arc::new(RwLock::new(None)),
        }
    }

    /// 按指定目标平台的环境变量键名语义与“后覆盖前”最终生效顺序校验隔离覆盖是否完整（P0-R8-05 / P0-R9-01）：
    /// - macOS / Linux 严格区分大小写（拒绝小写 `home`、`git_config_global` 等）；Windows 按大小写不敏感匹配；
    /// - 同一键多次出现时仅以最后一次生效值为准（先有合法值后被置空必须判定不完整）；
    /// - `HOME`、`USERPROFILE`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_SYSTEM`、`GIT_CONFIG_NOSYSTEM` 的最终生效值均须存在且非空。
    pub fn has_complete_git_isolation_envs_for_target(
        target: PlatformTarget,
        envs: &[(OsString, OsString)],
    ) -> bool {
        const REQUIRED_KEYS: &[&str] = &[
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ];
        REQUIRED_KEYS.iter().all(|req| {
            let req_os = OsStr::new(req);
            envs.iter()
                .rev()
                .find(|(k, _)| platform::env_keys_match_for_target(target, k, req_os))
                .is_some_and(|(_, v)| !v.is_empty())
        })
    }

    /// 校验给定环境变量覆盖集合在当前宿主平台下的最终生效值是否完整包含独立隔离 Git 所需的全部核心键（P0-R8-05 / P0-R9-01）
    pub fn has_complete_git_isolation_envs(envs: &[(OsString, OsString)]) -> bool {
        Self::has_complete_git_isolation_envs_for_target(platform::current_platform(), envs)
    }

    /// 持久记录独立隔离实例的 Git 隔离环境创建失败状态（P0-R8-05，fail-closed）：
    /// 同时启用 D0 隔离标志并禁止后续任何 Git 探测/子进程在缺失隔离覆盖的情况下继续放行。
    pub fn mark_isolation_init_failed(&self, reason: impl Into<String>) {
        self.isolated_mode.store(true, Ordering::Release);
        self.refresh_started.store(true, Ordering::SeqCst);
        let mut guard = self
            .isolation_init_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(reason.into());
        }
    }

    /// 读取当前持久记录的 Git 隔离环境初始化失败原因（正常时为 `None`）
    pub fn isolation_init_error(&self) -> Option<String> {
        self.isolation_init_error
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 启用 D0 显式隔离模式：禁用真实登录 Shell（`$SHELL -lc`）后台刷新并绑定进程级默认 Git 隔离环境变量（P1-01 / P1-02 / P0-R8-05）
    pub fn configure_isolation(&self, git_env_overrides: Vec<(OsString, OsString)>) {
        self.isolated_mode.store(true, Ordering::Release);
        self.refresh_started.store(true, Ordering::SeqCst);
        let complete = Self::has_complete_git_isolation_envs(&git_env_overrides);
        let mut guard = self
            .isolated_git_env_overrides
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = git_env_overrides;
        drop(guard);
        // 仅当新注入了完整有效的隔离覆盖（如后续显式挂载了合法隔离运行时）时才清除历史初始化失败标记；空/不完整覆盖绝不抹除失败状态
        if complete {
            let mut err_guard = self
                .isolation_init_error
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *err_guard = None;
        }
    }

    /// 判断当前环境状态是否处于 D0 隔离模式（本实例显式启用或进程设置了 `TURRET_ISOLATED_DATA_DIR`）
    pub fn is_d0_isolated(&self) -> bool {
        self.isolated_mode.load(Ordering::Acquire) || crate::desktop::is_isolated_data_dir_env_set()
    }

    /// 核验当前实例在启动 Git 子进程前的隔离环境完整性（P0-R8-05，fail-closed）：
    /// - 存在持久初始化失败诊断时立即返回错误；
    /// - 处于 D0 隔离模式时，绝不只凭 `is_d0_isolated()` 放行，必须核验进程隔离运行时或合并后的有效覆盖已完整包含 `HOME`/`USERPROFILE`/`XDG_CONFIG_HOME`/`GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM`/`GIT_CONFIG_NOSYSTEM`；
    /// - 非隔离生产实例直接放行。
    pub fn ensure_git_isolation_ready(
        &self,
        extra_envs: &[(OsString, OsString)],
    ) -> Result<(), AppError> {
        if let Some(reason) = self.isolation_init_error() {
            return Err(AppError::io_error(format!(
                "独立隔离实例的 Git 隔离环境初始化失败，已按 fail-closed 拒绝执行 Git 操作: {reason}"
            )));
        }
        if !self.is_d0_isolated() {
            return Ok(());
        }
        let mut merged = self.default_git_env_overrides();
        if merged.is_empty() && crate::desktop::is_isolated_data_dir_env_set() {
            if let Some(iso) = crate::desktop::get_initialized_isolated_runtime()? {
                merged = iso.git_env_overrides();
            }
        }
        merged.extend(extra_envs.iter().cloned());
        if !Self::has_complete_git_isolation_envs(&merged) {
            return Err(AppError::io_error(
                "当前 D0 隔离实例缺少完整的隔离 Git 环境变量覆盖（HOME/USERPROFILE/XDG_CONFIG_HOME/GIT_CONFIG_GLOBAL/GIT_CONFIG_SYSTEM/GIT_CONFIG_NOSYSTEM），已按 fail-closed 拒绝启动 Git 子进程",
            ));
        }
        Ok(())
    }

    /// 在直接执行已构造 `std::process::Command` 前复核命令自身实际携带的隔离环境变量完整性（P0-R8-05 / P0-R9-01）：
    /// 绝不借实例 `default_git_env_overrides` 代替命令实际环境放行，确保即将 `spawn` 的子进程真正持有完整且非空的隔离覆盖。
    pub fn ensure_git_isolation_ready_for_command(
        &self,
        cmd: &std::process::Command,
    ) -> Result<(), AppError> {
        if let Some(reason) = self.isolation_init_error() {
            return Err(AppError::io_error(format!(
                "独立隔离实例的 Git 隔离环境初始化失败，已按 fail-closed 拒绝执行 Git 操作: {reason}"
            )));
        }
        if !self.is_d0_isolated() {
            return Ok(());
        }
        let has_local_defaults = !self
            .isolated_git_env_overrides
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
        if !has_local_defaults && crate::desktop::is_isolated_data_dir_env_set() {
            let _ = crate::desktop::get_initialized_isolated_runtime()?;
        }
        let cmd_envs: Vec<(OsString, OsString)> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.map(|val| (k.to_os_string(), val.to_os_string())))
            .collect();
        if !Self::has_complete_git_isolation_envs(&cmd_envs) {
            return Err(AppError::io_error(
                "当前 D0 隔离实例的 Git 子进程命令缺少完整的隔离环境变量覆盖（HOME/USERPROFILE/XDG_CONFIG_HOME/GIT_CONFIG_GLOBAL/GIT_CONFIG_SYSTEM/GIT_CONFIG_NOSYSTEM），已按 fail-closed 拒绝启动 Git 子进程",
            ));
        }
        Ok(())
    }

    /// 读取当前环境状态生效的默认 Git 隔离环境变量覆盖（非隔离模式为空；进程隔离启动时覆盖 `git --version` 等全部子进程）
    pub fn default_git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        let local = self
            .isolated_git_env_overrides
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !local.is_empty() {
            return local;
        }
        if crate::desktop::is_isolated_data_dir_env_set() {
            if let Ok(Some(iso)) = crate::desktop::get_initialized_isolated_runtime() {
                return iso.git_env_overrides();
            }
        }
        Vec::new()
    }

    /// 幂等零阻塞触发后台登录 Shell PATH 刷新（全局仅触发一次，兼容非 Tokio 线程调用；D0 隔离模式下严格禁用登录 Shell 刷新）
    pub fn ensure_background_refresh(&self, timeout: Duration) {
        if self.is_d0_isolated() {
            // P1-02：隔离模式严禁派生宿主 `$SHELL -lc` 执行用户登录脚本，继续使用受控初始 PATH
            self.refresh_started.store(true, Ordering::SeqCst);
            return;
        }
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

    /// 使用可选自定义 Shell 路径执行后台 PATH 刷新（复用统一 `ProcessRunner` 监管与超时整树终止；D0 隔离模式禁用真实登录 Shell）
    pub fn spawn_background_refresh_with_shell(
        &self,
        timeout: Duration,
        shell_override: Option<PathBuf>,
    ) -> tokio::task::JoinHandle<EnvPathStatus> {
        if self.is_d0_isolated() {
            let status = self.snapshot().status;
            return tokio::spawn(async move { status });
        }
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
