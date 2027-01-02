use super::*;

/// 全局仓库注册与并发调度管理器（按规范 `canonical_git_dir` 原子收敛同一物理仓库句柄、窗口映射、书签存储与持久写队列）
#[derive(Debug)]
pub struct RepoManager {
    pub(super) env_state: EnvFixState,
    /// 可选受控 Git 子进程环境变量覆盖（生产默认为空；由本管理器打开的全部句柄共享，P1-10）
    pub(super) git_env_overrides: Arc<StdMutex<Vec<(OsString, OsString)>>>,
    /// 隔离数据目录实例自带的默认 Git 环境隔离根目录（仅 `with_env_and_data_dir` 构造时创建，生产 `new`/`shared` 为 `None`，RES-R1-P1-04）
    _default_isolated_git_env_dir: Option<Arc<crate::platform::ExclusiveTempDir>>,
    pub(super) registry: StdMutex<HashMap<String, Arc<OnceCell<Arc<RepoHandle>>>>>,
    /// 独立于 `close_repo()` 生命周期的持久协调表：保存每仓唯一写队列、活动写计数、单调版本水位与存活句柄弱引用
    coordinators: StdMutex<HashMap<String, Arc<RepoCoordinatorEntry>>>,
    pub(super) version_listeners: Arc<VersionListenerHub>,
    /// 显式配置的书签持久化目录（`None` 表示未显式配置；独立测试与 Tauri 生产入口通过构造或 `set_data_dir` 注入）
    data_dir: StdMutex<Option<PathBuf>>,
    /// 由显式隔离构造（`with_env_and_data_dir` / `with_data_dir`）或 `mount_isolated_runtime_to_services` 单次冻结的隔离废纸篓策略；
    /// 正式桌面启动通过 `new`/`shared` + `set_data_dir` 配置应用数据目录时此项保持 `NotExplicitlyIsolated`，
    /// 冻结结果通过 `Arc<StdMutex<_>>` 与全部 `RepoHandle` 同源共享，冻结失败错误持久保留且不可降级（P0-07 / P1-N01 / P0-R7-06）。
    pub(super) isolated_trash_policy: Arc<StdMutex<IsolatedTrashPolicy>>,
    /// 未显式配置时按需缓存的默认数据目录（与 `data_dir` 分离，确保 `has_configured_data_dir()` 语义精确）
    fallback_data_dir: StdMutex<Option<PathBuf>>,
    /// 可选绑定的专属 `WatcherManager`（独立 `AppState` 注入自身实例以彻底隔离，未绑定时按精确代次回退 `shared()`）
    watcher_registry: StdMutex<Option<Arc<crate::watcher::WatcherManager>>>,
    /// 书签文件读改写串行互斥锁（使用 `Arc` 包装以支持 `spawn_blocking` 安全持有，绝不跨 `.await` 或子进程探针持有）
    pub(super) bookmark_lock: Arc<StdMutex<()>>,
    /// 最近一次书签存储读写错误记录（P0-05：损坏/未知版本保护期间向调用方保留明确诊断）
    pub(super) last_bookmark_error: Arc<StdMutex<Option<AppError>>>,
    /// 书签摘要受监管只读 Git 探测单命令超时（生产默认 5 秒，测试可配置更短超时验证超时边界）
    bookmark_summary_timeout: StdMutex<Duration>,
    /// 多仓窗口绑定表、并发打开保留位表与 Clone 待交付核验表（单一锁，严守 `window_bindings -> registry` 锁序）
    pub(super) window_bindings: StdMutex<WindowBindingState>,
    /// 按规范化仓库路径独立维护的进程内存撤销栈（不跨应用重启落盘，与同源 `AppState` 与 `RepoHandle` 共享）
    pub(super) undo_stack: Arc<crate::undo_stack::UndoStackStore>,
    /// 仅测试用：与所属 `AppState` 共享的持久化应用数据目录访问审计日志（W3A-R3-P1-12）
    #[cfg(test)]
    data_dir_access_log: Arc<StdMutex<Vec<(String, PathBuf)>>>,
}

#[cfg(test)]
impl Drop for RepoManager {
    fn drop(&mut self) {
        crate::desktop::AppState::unregister_test_bookmark_lock_log(
            Arc::as_ptr(&self.bookmark_lock) as usize,
        );
    }
}

impl Default for RepoManager {
    fn default() -> Self {
        Self::new(EnvFixState::shared().clone())
    }
}
impl RepoManager {
    /// 获取进程级全局共享 `RepoManager` 实例
    pub fn shared() -> &'static Arc<RepoManager> {
        static SHARED: OnceLock<Arc<RepoManager>> = OnceLock::new();
        SHARED.get_or_init(|| {
            let mut mgr = RepoManager::new(EnvFixState::shared().clone());
            mgr.undo_stack = Arc::clone(crate::undo_stack::UndoStackStore::shared());
            Arc::new(mgr)
        })
    }
}
/// 默认隔离 Git 环境的临时目录句柄与环境变量集合
type IsolatedGitEnvSetup = (
    Arc<crate::platform::ExclusiveTempDir>,
    Vec<(OsString, OsString)>,
);

impl RepoManager {
    /// 为隔离应用数据目录实例建立独立于 `data_dir` 之外的默认 Git 隔离环境，阻断首次扫描前的宿主 `HOME`/`~/.gitconfig` 继承（RES-R1-P1-04 / P0-R8-05）：
    /// 临时目录、home/xdg 子目录与 global/system 配置文件中任一步骤创建失败均返回错误，绝不静默忽略或以空覆盖继续放行。
    fn build_default_isolated_git_env_with_factory<F>(
        create_temp_dir: F,
    ) -> Result<IsolatedGitEnvSetup, String>
    where
        F: FnOnce(&str) -> std::io::Result<crate::platform::ExclusiveTempDir>,
    {
        let iso_dir = create_temp_dir("turret-state-git-iso")
            .map_err(|err| format!("创建隔离 Git 环境根目录失败: {err}"))?;
        let home_dir = iso_dir.path().join("home");
        let xdg_dir = iso_dir.path().join("xdg");
        let global_cfg = iso_dir.path().join("global.gitconfig");
        let system_cfg = iso_dir.path().join("system.gitconfig");
        fs::create_dir_all(&home_dir)
            .map_err(|err| format!("创建隔离 HOME 目录 '{}' 失败: {err}", home_dir.display()))?;
        fs::create_dir_all(&xdg_dir).map_err(|err| {
            format!(
                "创建隔离 XDG_CONFIG_HOME 目录 '{}' 失败: {err}",
                xdg_dir.display()
            )
        })?;
        fs::write(&global_cfg, b"").map_err(|err| {
            format!(
                "创建隔离 GIT_CONFIG_GLOBAL 文件 '{}' 失败: {err}",
                global_cfg.display()
            )
        })?;
        fs::write(&system_cfg, b"").map_err(|err| {
            format!(
                "创建隔离 GIT_CONFIG_SYSTEM 文件 '{}' 失败: {err}",
                system_cfg.display()
            )
        })?;
        let envs = vec![
            (OsString::from("HOME"), home_dir.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                system_cfg.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
            (OsString::from("GCM_INTERACTIVE"), OsString::from("never")),
        ];
        Ok((Arc::new(iso_dir), envs))
    }
}
impl RepoManager {
    /// 使用指定 `EnvFixState` 构造独立的仓库管理器实例（未显式配置书签数据目录，`record_recent_repo` 不写入宿主目录）
    pub fn new(env_state: EnvFixState) -> Self {
        let bookmark_lock = Arc::new(StdMutex::new(()));
        #[cfg(test)]
        let data_dir_access_log = {
            let log = Arc::new(StdMutex::new(Vec::new()));
            crate::desktop::AppState::register_test_bookmark_lock_log(
                Arc::as_ptr(&bookmark_lock) as usize,
                Arc::downgrade(&log),
            );
            log
        };
        Self {
            env_state,
            git_env_overrides: Arc::new(StdMutex::new(Vec::new())),
            _default_isolated_git_env_dir: None,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
            data_dir: StdMutex::new(None),
            isolated_trash_policy: Arc::new(StdMutex::new(
                IsolatedTrashPolicy::NotExplicitlyIsolated,
            )),
            fallback_data_dir: StdMutex::new(None),
            watcher_registry: StdMutex::new(None),
            bookmark_lock,
            last_bookmark_error: Arc::new(StdMutex::new(None)),
            bookmark_summary_timeout: StdMutex::new(BOOKMARK_SUMMARY_GIT_TIMEOUT),
            window_bindings: StdMutex::new(WindowBindingState::default()),
            undo_stack: crate::undo_stack::UndoStackStore::new_shared(),
            #[cfg(test)]
            data_dir_access_log,
        }
    }
}
impl RepoManager {
    /// 使用指定应用数据目录与独立 `EnvFixState` 构造隔离的仓库管理器实例（供集成测试与单元测试隔离 `bookmarks.json`）
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(EnvFixState::new(), data_dir)
    }
}
impl RepoManager {
    /// 使用指定应用数据目录构造 `Arc<RepoManager>` 隔离实例
    pub fn with_data_dir_shared(data_dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self::with_data_dir(data_dir))
    }
}
impl RepoManager {
    /// 使用指定 `EnvFixState` 与独占应用数据目录构造隔离的仓库管理器实例（P0-06 & RES-R1-P1-04 & P0-07 & P0-R7-05 & P0-R8-05）：
    /// 默认预注入完整隔离 Git 环境变量、启用 D0 隔离并单次冻结隔离废纸篓策略；
    /// 若传入的 `env_state` 尚未具备完整隔离覆盖且新建隔离环境失败，持久标记初始化失败并 fail-closed 拒绝后续一切 Git 操作。
    pub fn with_env_and_data_dir(env_state: EnvFixState, data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir_with_iso_factory(
            env_state,
            data_dir,
            crate::platform::ExclusiveTempDir::new,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_env_and_data_dir_with_iso_factory_for_test<F>(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
        create_temp_dir: F,
    ) -> Self
    where
        F: FnOnce(&str) -> std::io::Result<crate::platform::ExclusiveTempDir>,
    {
        Self::with_env_and_data_dir_with_iso_factory(env_state, data_dir, create_temp_dir)
    }

    fn with_env_and_data_dir_with_iso_factory<F>(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
        create_temp_dir: F,
    ) -> Self
    where
        F: FnOnce(&str) -> std::io::Result<crate::platform::ExclusiveTempDir>,
    {
        let data_dir = data_dir.into();
        let isolated_trash_policy = match crate::desktop::freeze_isolated_trash_dir(&data_dir) {
            Ok(trash_dir) => IsolatedTrashPolicy::IsolatedDir(trash_dir),
            Err(err) => IsolatedTrashPolicy::FreezeFailed(err),
        };

        // P0-R8-05：先检查传入 env_state 是否已完整具备隔离覆盖（例如进程级 TURRET_ISOLATED_DATA_DIR 已初始化或调用方已显式配置完整覆盖）；
        // 严禁仅凭 is_d0_isolated() 为真或以空覆盖放行。
        let existing_envs = env_state.default_git_env_overrides();
        let has_valid_existing = env_state.isolation_init_error().is_none()
            && env_state.is_d0_isolated()
            && EnvFixState::has_complete_git_isolation_envs(&existing_envs);

        let (iso_dir, effective_envs) = if env_state.isolation_init_error().is_some() {
            (None, Vec::new())
        } else if has_valid_existing {
            (None, existing_envs)
        } else {
            match Self::build_default_isolated_git_env_with_factory(create_temp_dir) {
                Ok((dir, default_envs)) => {
                    env_state.configure_isolation(default_envs.clone());
                    (Some(dir), default_envs)
                }
                Err(err_msg) => {
                    // 持久记录初始化失败状态，后续任何 Git 探测/子进程均按 fail-closed 直接报错，绝不以空覆盖冒充已隔离
                    env_state.mark_isolation_init_failed(err_msg);
                    (None, Vec::new())
                }
            }
        };

        let bookmark_lock = Arc::new(StdMutex::new(()));
        #[cfg(test)]
        let data_dir_access_log = {
            let log = Arc::new(StdMutex::new(Vec::new()));
            crate::desktop::AppState::register_test_bookmark_lock_log(
                Arc::as_ptr(&bookmark_lock) as usize,
                Arc::downgrade(&log),
            );
            log
        };

        Self {
            env_state,
            git_env_overrides: Arc::new(StdMutex::new(effective_envs)),
            _default_isolated_git_env_dir: iso_dir,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
            data_dir: StdMutex::new(Some(data_dir)),
            isolated_trash_policy: Arc::new(StdMutex::new(isolated_trash_policy)),
            fallback_data_dir: StdMutex::new(None),
            watcher_registry: StdMutex::new(None),
            bookmark_lock,
            last_bookmark_error: Arc::new(StdMutex::new(None)),
            bookmark_summary_timeout: StdMutex::new(BOOKMARK_SUMMARY_GIT_TIMEOUT),
            window_bindings: StdMutex::new(WindowBindingState::default()),
            undo_stack: crate::undo_stack::UndoStackStore::new_shared(),
            #[cfg(test)]
            data_dir_access_log,
        }
    }
}
impl RepoManager {
    /// 获取当前仓库管理器关联的进程内存撤销栈引用
    pub fn undo_stack(&self) -> &Arc<crate::undo_stack::UndoStackStore> {
        &self.undo_stack
    }
}
impl RepoManager {
    /// 使用指定 `EnvFixState` 与独占应用数据目录构造 `Arc<RepoManager>` 隔离实例
    pub fn with_env_and_data_dir_shared(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self::with_env_and_data_dir(env_state, data_dir))
    }
}
impl RepoManager {
    /// 使用指定 `EnvFixState`、独占应用数据目录与专属 `WatcherManager` 构造完全隔离的仓库管理器实例
    pub fn with_env_data_dir_and_watcher(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
        watcher_registry: Arc<crate::watcher::WatcherManager>,
    ) -> Self {
        let manager = Self::with_env_and_data_dir(env_state, data_dir);
        manager.set_watcher_registry(watcher_registry);
        manager
    }
}
impl RepoManager {
    /// 使用指定 `EnvFixState`、独占应用数据目录与专属 `WatcherManager` 构造完全隔离的 `Arc<RepoManager>` 实例
    pub fn with_env_data_dir_and_watcher_shared(
        env_state: EnvFixState,
        data_dir: impl Into<PathBuf>,
        watcher_registry: Arc<crate::watcher::WatcherManager>,
    ) -> Arc<Self> {
        Arc::new(Self::with_env_data_dir_and_watcher(
            env_state,
            data_dir,
            watcher_registry,
        ))
    }
}
impl RepoManager {
    /// 兼容别名：使用指定 `EnvFixState` 与自定义书签数据目录构造独立的仓库管理器实例
    pub fn new_with_data_dir(env_state: EnvFixState, data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(env_state, data_dir)
    }
}
impl RepoManager {
    /// 获取当前管理器持有的 `EnvFixState` 引用（供受控读写与克隆子进程复用统一环境解析状态）
    pub fn env_state(&self) -> &EnvFixState {
        &self.env_state
    }

    /// 返回当前管理器冻结的显式隔离废纸篓策略快照（P0-07 / P0-R7-06）
    pub(crate) fn isolated_trash_policy(&self) -> IsolatedTrashPolicy {
        lock_mutex(&self.isolated_trash_policy).clone()
    }

    /// 供隔离服务挂载（`mount_isolated_runtime_to_services` / `mount_isolated_runtime_to_shared_services`）
    /// 同步校验并冻结该实例专属的隔离废纸篓目录；冻结失败错误持久记录且绝不降级（P0-R7-06）
    pub(crate) fn mount_isolated_trash_dir(&self, trash_dir: &Path) -> Result<(), AppError> {
        let mut guard = lock_mutex(&self.isolated_trash_policy);
        if let IsolatedTrashPolicy::FreezeFailed(ref existing_err) = *guard {
            return Err(existing_err.clone());
        }
        match crate::desktop::freeze_explicit_isolated_trash_dir(trash_dir) {
            Ok(frozen) => {
                *guard = IsolatedTrashPolicy::IsolatedDir(frozen);
                Ok(())
            }
            Err(err) => {
                *guard = IsolatedTrashPolicy::FreezeFailed(err.clone());
                Err(err)
            }
        }
    }
}
impl RepoManager {
    /// 构造 `Arc<RepoManager>` 实例
    pub fn new_shared(env_state: EnvFixState) -> Arc<Self> {
        Arc::new(Self::new(env_state))
    }
}
impl RepoManager {
    /// 动态更新当前管理器显式配置的书签持久化应用数据目录
    pub fn set_data_dir(&self, data_dir: impl Into<PathBuf>) {
        let mut guard = lock_mutex(&self.data_dir);
        *guard = Some(data_dir.into());
    }
}
impl RepoManager {
    /// 配置当前管理器及所属句柄的受控 Git 子进程环境变量覆盖（生产默认为空；供隔离测试注入 HOME / GIT_CONFIG_GLOBAL 等，P1-10）
    pub fn set_git_env_overrides(&self, envs: Vec<(OsString, OsString)>) {
        let mut guard = lock_mutex(&self.git_env_overrides);
        *guard = envs;
    }
}
impl RepoManager {
    /// 读取当前管理器生效的受控 Git 子进程环境变量覆盖副本（P1-10）
    pub fn git_env_overrides(&self) -> Vec<(OsString, OsString)> {
        lock_mutex(&self.git_env_overrides).clone()
    }
}
impl RepoManager {
    /// 绑定当前管理器关联的专属 `WatcherManager`（关仓摘除 watcher 时严格只操作该注册表，绝不触碰 `shared()`）
    pub fn set_watcher_registry(&self, watcher_registry: Arc<crate::watcher::WatcherManager>) {
        let mut guard = lock_mutex(&self.watcher_registry);
        *guard = Some(watcher_registry);
    }
}
impl RepoManager {
    /// 查询当前管理器是否已显式配置书签持久化目录
    pub fn has_configured_data_dir(&self) -> bool {
        lock_mutex(&self.data_dir).is_some()
    }
}
impl RepoManager {
    /// 获取当前管理器显式配置的书签持久化目录（未显式配置时返回 `None`）
    pub fn configured_data_dir(&self) -> Option<PathBuf> {
        lock_mutex(&self.data_dir).clone()
    }
}
impl RepoManager {
    /// 获取最近一次书签存储读写错误记录（P0-05：用于观测损坏/未知版本文件保护诊断）
    pub fn last_bookmark_store_error(&self) -> Option<AppError> {
        lock_mutex(&self.last_bookmark_error).clone()
    }
}
impl RepoManager {
    #[cfg(test)]
    pub(super) fn set_bookmark_summary_timeout(&self, timeout: Duration) {
        let mut guard = lock_mutex(&self.bookmark_summary_timeout);
        *guard = timeout;
    }
}
impl RepoManager {
    pub(super) fn bookmark_summary_timeout(&self) -> Duration {
        *lock_mutex(&self.bookmark_summary_timeout)
    }
}
impl RepoManager {
    pub(super) fn effective_watcher_registry(&self) -> Arc<crate::watcher::WatcherManager> {
        lock_mutex(&self.watcher_registry)
            .clone()
            .unwrap_or_else(|| Arc::clone(crate::watcher::WatcherManager::shared()))
    }
}
impl RepoManager {
    /// 获取当前生效的书签持久化应用数据目录（优先返回显式配置目录；隔离模式下复用冻结的隔离目录，绝不回退宿主默认目录）
    pub fn data_dir(&self) -> PathBuf {
        let configured = self.configured_data_dir();
        if let Some(configured) = configured {
            return configured;
        }
        if let Ok(Some(iso)) = crate::desktop::get_initialized_isolated_runtime() {
            return iso.app_data_dir.clone();
        }
        let mut fallback = lock_mutex(&self.fallback_data_dir);
        if let Some(ref existing) = *fallback {
            return existing.clone();
        }
        let resolved = default_bookmark_data_dir();
        *fallback = Some(resolved.clone());
        resolved
    }

    /// 仅测试用：返回与所属 `AppState` 共享的持久化数据目录访问审计日志句柄（W3A-R3-P1-12）
    #[cfg(test)]
    pub(crate) fn test_data_dir_access_log_handle(&self) -> Arc<StdMutex<Vec<(String, PathBuf)>>> {
        Arc::clone(&self.data_dir_access_log)
    }

    /// 按 fail-closed 语义解析书签读写使用的应用数据目录：
    /// 隔离环境变量已设置但尚未配置目录且隔离运行时尚未初始化时直接返回错误，杜绝回退默认宿主书签目录（P1-06）。
    /// 注意（W3A-R6-P1-02）：先通过独立语句释放 `self.data_dir` 互斥锁守卫再执行回退逻辑，避免 Rust 2021 `if let` 临时守卫延续至 `else` 分支调用 `self.data_dir()` 引发自锁。
    pub(super) fn resolve_bookmark_data_dir(&self) -> Result<PathBuf, AppError> {
        let configured = self.configured_data_dir();
        let resolved = if let Some(configured) = configured {
            configured
        } else if let Some(iso) = crate::desktop::get_initialized_isolated_runtime()? {
            iso.app_data_dir.clone()
        } else {
            self.data_dir()
        };
        #[cfg(test)]
        crate::desktop::AppState::record_test_data_dir_access_for_log(
            &self.data_dir_access_log,
            "resolve_bookmark_data_dir",
            &resolved,
            false,
        );
        Ok(resolved)
    }
    #[cfg(test)]
    pub(crate) fn resolve_bookmark_data_dir_for_test(&self) -> Result<PathBuf, AppError> {
        self.resolve_bookmark_data_dir()
    }
}
impl RepoManager {
    pub(super) fn get_or_create_coordinator(&self, repo_id: &str) -> Arc<RepoCoordinatorEntry> {
        let mut map = lock_mutex(&self.coordinators);
        let entry = map
            .entry(repo_id.to_string())
            .or_insert_with(|| Arc::new(RepoCoordinatorEntry::new()));
        Arc::clone(entry)
    }
}
impl RepoManager {
    /// 注册仓库快照版本变更全局监听器（供 Tauri 运行时事件发射器或观察者使用），返回可用于注销的监听器 ID
    pub fn register_version_listener<F>(&self, listener: F) -> u64
    where
        F: Fn(RepoSnapshotUpdatedEvent) + Send + Sync + 'static,
    {
        self.version_listeners.register(listener)
    }
}
impl RepoManager {
    /// 注销已注册的仓库快照版本变更全局监听器
    pub fn unregister_version_listener(&self, listener_id: u64) -> bool {
        self.version_listeners.unregister(listener_id)
    }
}
impl RepoManager {
    /// 为指定已打开仓库启动轻量版本变更转发异步任务（按单调递增 `state_version` 消费 `watch` 通道，绝不持 borrow 锁回调）
    pub fn spawn_version_forwarder<F>(
        &self,
        repo_id: &str,
        mut forward: F,
    ) -> Result<tokio::task::JoinHandle<()>, AppError>
    where
        F: FnMut(RepoSnapshotUpdatedEvent) + Send + 'static,
    {
        let mut rx = self.subscribe(repo_id)?;
        let handle = tokio::spawn(async move {
            let mut last_forwarded_version = rx.borrow().state_version;
            while rx.changed().await.is_ok() {
                let snapshot = rx.borrow_and_update().clone();
                if snapshot.state_version > last_forwarded_version {
                    last_forwarded_version = snapshot.state_version;
                    forward(RepoSnapshotUpdatedEvent::from_snapshot(snapshot));
                }
            }
        });
        Ok(handle)
    }
}
