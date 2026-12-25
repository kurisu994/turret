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
        SHARED.get_or_init(|| Arc::new(RepoManager::new(EnvFixState::shared().clone())))
    }
}
impl RepoManager {
    /// 为隔离应用数据目录实例建立独立于 `data_dir` 之外的默认 Git 隔离环境，阻断首次扫描前的宿主 `HOME`/`~/.gitconfig` 继承（RES-R1-P1-04）
    fn build_default_isolated_git_env() -> (
        Option<Arc<crate::platform::ExclusiveTempDir>>,
        Vec<(OsString, OsString)>,
    ) {
        let Ok(iso_dir) = crate::platform::ExclusiveTempDir::new("turret-state-git-iso") else {
            return (None, Vec::new());
        };
        let home_dir = iso_dir.path().join("home");
        let xdg_dir = iso_dir.path().join("xdg");
        let global_cfg = iso_dir.path().join("global.gitconfig");
        let system_cfg = iso_dir.path().join("system.gitconfig");
        let _ = fs::create_dir_all(&home_dir);
        let _ = fs::create_dir_all(&xdg_dir);
        let _ = fs::write(&global_cfg, b"");
        let _ = fs::write(&system_cfg, b"");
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
        (Some(Arc::new(iso_dir)), envs)
    }
}
impl RepoManager {
    /// 使用指定 `EnvFixState` 构造独立的仓库管理器实例（未显式配置书签数据目录，`record_recent_repo` 不写入宿主目录）
    pub fn new(env_state: EnvFixState) -> Self {
        Self {
            env_state,
            git_env_overrides: Arc::new(StdMutex::new(Vec::new())),
            _default_isolated_git_env_dir: None,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
            data_dir: StdMutex::new(None),
            fallback_data_dir: StdMutex::new(None),
            watcher_registry: StdMutex::new(None),
            bookmark_lock: Arc::new(StdMutex::new(())),
            last_bookmark_error: Arc::new(StdMutex::new(None)),
            bookmark_summary_timeout: StdMutex::new(BOOKMARK_SUMMARY_GIT_TIMEOUT),
            window_bindings: StdMutex::new(WindowBindingState::default()),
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
    /// 使用指定 `EnvFixState` 与独占应用数据目录构造隔离的仓库管理器实例（P0-06 & RES-R1-P1-04：默认预注入隔离 Git 环境变量）
    pub fn with_env_and_data_dir(env_state: EnvFixState, data_dir: impl Into<PathBuf>) -> Self {
        let (iso_dir, default_envs) = Self::build_default_isolated_git_env();
        Self {
            env_state,
            git_env_overrides: Arc::new(StdMutex::new(default_envs)),
            _default_isolated_git_env_dir: iso_dir,
            registry: StdMutex::new(HashMap::new()),
            coordinators: StdMutex::new(HashMap::new()),
            version_listeners: Arc::new(VersionListenerHub::default()),
            data_dir: StdMutex::new(Some(data_dir.into())),
            fallback_data_dir: StdMutex::new(None),
            watcher_registry: StdMutex::new(None),
            bookmark_lock: Arc::new(StdMutex::new(())),
            last_bookmark_error: Arc::new(StdMutex::new(None)),
            bookmark_summary_timeout: StdMutex::new(BOOKMARK_SUMMARY_GIT_TIMEOUT),
            window_bindings: StdMutex::new(WindowBindingState::default()),
        }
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
        if let Some(configured) = lock_mutex(&self.data_dir).clone() {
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

    /// 按 fail-closed 语义解析书签读写使用的应用数据目录：
    /// 隔离环境变量已设置但尚未配置目录且隔离运行时尚未初始化时直接返回错误，杜绝回退默认宿主书签目录（P1-06）。
    pub(super) fn resolve_bookmark_data_dir(&self) -> Result<PathBuf, AppError> {
        if let Some(configured) = lock_mutex(&self.data_dir).clone() {
            return Ok(configured);
        }
        if let Some(iso) = crate::desktop::get_initialized_isolated_runtime()? {
            return Ok(iso.app_data_dir.clone());
        }
        Ok(self.data_dir())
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
