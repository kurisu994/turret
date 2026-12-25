use super::*;

/// 生产入口应用状态使用的仓库监听器注册表类型别名（与 `WatcherManager` 同源）
pub type RepoWatcherRegistry = WatcherManager;

/// 多仓库定向监听器管理器：按规范 `repo_id` 唯一管理 `RepoWatcher` 生命周期与焦点校验分发
#[derive(Debug, Default)]
pub struct WatcherManager {
    watchers: StdMutex<HashMap<String, Arc<RepoWatcher>>>,
}

impl WatcherManager {
    /// 获取进程级全局共享 `WatcherManager` 实例
    pub fn shared() -> &'static Arc<WatcherManager> {
        static SHARED: OnceLock<Arc<WatcherManager>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(WatcherManager::new()))
    }

    /// 创建独立的多仓库监听器管理器实例
    pub fn new() -> Self {
        Self {
            watchers: StdMutex::new(HashMap::new()),
        }
    }

    /// 创建 `Arc<WatcherManager>` 实例
    pub fn new_shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// 为指定仓库原子启动（或幂等复用同句柄同会话代次活跃中的）定向防抖监听器：
    /// - 若句柄所属打开会话已关闭，立即拒绝启动并返回 `StaleState`；
    /// - 锁内执行二次检查与非阻塞任务派生，消除并发注册返回已停止旧实例的竞态（P2-05 / P1-05）。
    pub fn watch_repo(
        &self,
        handle: Arc<RepoHandle>,
        config: WatchConfig,
    ) -> Result<Arc<RepoWatcher>, AppError> {
        if handle.is_closed() {
            let (state_ver, index_ver) = handle.current_versions();
            return Err(AppError::stale_state(
                format!(
                    "Refusing to start watcher for closed repository session '{}' (gen={})",
                    handle.repo_id(),
                    handle.session_generation()
                ),
                None,
                Some(state_ver),
                Some(index_ver),
            ));
        }

        let rt_handle = tokio::runtime::Handle::try_current().map_err(|_| {
            AppError::internal_error(
                "Active Tokio runtime is required to start RepoWatcher background task",
            )
        })?;
        let repo_id = handle.repo_id().to_string();
        let target_generation = handle.session_generation();
        let identity = WatcherIdentity::capture(&handle);

        let (watcher, displaced) = {
            let mut guard = lock_mutex(&self.watchers);
            if handle.is_closed() {
                let (state_ver, index_ver) = handle.current_versions();
                return Err(AppError::stale_state(
                    format!(
                        "Repository session '{}' (gen={target_generation}) closed before watcher registration",
                        handle.repo_id()
                    ),
                    None,
                    Some(state_ver),
                    Some(index_ver),
                ));
            }
            if let Some(existing) = guard.get(&repo_id) {
                if Arc::ptr_eq(existing.handle(), &handle)
                    && existing.session_generation() == target_generation
                    && existing.is_running()
                    && existing.config() == &config
                {
                    return Ok(Arc::clone(existing));
                }
            }

            let created = Arc::new(RepoWatcher::start_with_prepared(
                &rt_handle,
                handle,
                config,
                identity,
                ProbeLimits::default(),
            ));
            let old = guard.insert(repo_id, Arc::clone(&created));
            (created, old)
        };

        if let Some(old_watcher) = displaced {
            old_watcher.stop();
        }
        Ok(watcher)
    }

    /// 按 `repo_id` 获取已注册的监听器句柄
    pub fn get_watcher(&self, repo_id: &str) -> Option<Arc<RepoWatcher>> {
        let trimmed = repo_id.trim();
        let guard = lock_mutex(&self.watchers);
        guard.get(trimmed).cloned()
    }

    /// 仅当当前注册的监听器绑定的是指定 `session_generation` 时原子摘除并返回具体实例（不触发停止）；
    /// 若注册表中已是关闭后立即重开产生的新代次监听器，绝不触碰并返回 `None`，彻底消除错代停机竞态（P1-05）。
    pub fn take_watcher_for_session(
        &self,
        repo_id: &str,
        session_generation: u64,
    ) -> Option<Arc<RepoWatcher>> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() || session_generation == 0 {
            return None;
        }
        let mut guard = lock_mutex(&self.watchers);
        let matches_generation = guard
            .get(trimmed)
            .is_some_and(|watcher| watcher.session_generation() == session_generation);
        if matches_generation {
            guard.remove(trimmed)
        } else {
            None
        }
    }

    /// 仅当当前注册的监听器绑定的是指定 `session_generation` 时原子摘除并在锁外非阻塞触发 `stop()`，
    /// 返回被摘除的具体实例供调用方在锁外执行 `stop_and_wait().await`。
    pub fn unwatch_session(
        &self,
        repo_id: &str,
        session_generation: u64,
    ) -> Option<Arc<RepoWatcher>> {
        let removed = self.take_watcher_for_session(repo_id, session_generation);
        if let Some(ref watcher) = removed {
            watcher.stop();
        }
        removed
    }

    /// 仅当当前注册的监听器绑定的是指定 `session_generation` 时原子摘除并在锁外等待该具体实例彻底退出，
    /// 绝不误伤重开后的新代次监听器。
    pub async fn unwatch_session_and_wait(&self, repo_id: &str, session_generation: u64) -> bool {
        let removed = self.take_watcher_for_session(repo_id, session_generation);
        if let Some(watcher) = removed {
            watcher.stop_and_wait().await;
            true
        } else {
            false
        }
    }

    /// 停止并移除指定仓库的监听器（同步非阻塞入口，返回是否实际移除了条目）
    pub fn unwatch_repo(&self, repo_id: &str) -> bool {
        let trimmed = repo_id.trim();
        let removed = {
            let mut guard = lock_mutex(&self.watchers);
            guard.remove(trimmed)
        };
        if let Some(watcher) = removed {
            watcher.stop();
            true
        } else {
            false
        }
    }

    /// 移除指定仓库的监听器并异步等待其后台循环与在途阻塞探测彻底退出（供 `repo_close` 生产关闭路径调用）
    pub async fn unwatch_repo_and_wait(&self, repo_id: &str) -> bool {
        let trimmed = repo_id.trim();
        let removed = {
            let mut guard = lock_mutex(&self.watchers);
            guard.remove(trimmed)
        };
        if let Some(watcher) = removed {
            watcher.stop_and_wait().await;
            true
        } else {
            false
        }
    }

    /// 列出当前已注册监听的全部 `repo_id`（按字典序稳定排列）
    pub fn watched_repo_ids(&self) -> Vec<String> {
        let guard = lock_mutex(&self.watchers);
        let mut ids: Vec<String> = guard.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// 对指定受监听仓库执行窗口焦点切回校验刷新
    pub async fn on_window_focus(&self, repo_id: &str) -> Result<RepoSnapshot, AppError> {
        let watcher = self.get_watcher(repo_id).ok_or_else(|| {
            AppError::invalid_input(format!("Repository watcher is not registered: {repo_id}"))
        })?;
        watcher.on_window_focus().await
    }

    /// 对当前全部受监听仓库执行窗口焦点切回校验刷新
    pub async fn on_window_focus_all(&self) -> Vec<(String, Result<RepoSnapshot, AppError>)> {
        let targets: Vec<(String, Arc<RepoWatcher>)> = {
            let guard = lock_mutex(&self.watchers);
            let mut list: Vec<(String, Arc<RepoWatcher>)> = guard
                .iter()
                .map(|(id, watcher)| (id.clone(), Arc::clone(watcher)))
                .collect();
            list.sort_by(|a, b| a.0.cmp(&b.0));
            list
        };

        let mut results = Vec::with_capacity(targets.len());
        for (repo_id, watcher) in targets {
            let outcome = watcher.on_window_focus().await;
            results.push((repo_id, outcome));
        }
        results
    }

    /// 对指定受监听仓库触发手动刷新
    pub async fn trigger_manual_refresh(&self, repo_id: &str) -> Result<RepoSnapshot, AppError> {
        let watcher = self.get_watcher(repo_id).ok_or_else(|| {
            AppError::invalid_input(format!("Repository watcher is not registered: {repo_id}"))
        })?;
        watcher.trigger_manual_refresh().await
    }

    /// 安全停止并清空全部受管仓库监听器（非阻塞，安全用于 `Drop` 与应用退出钩子）
    pub fn stop_all(&self) {
        let drained: Vec<Arc<RepoWatcher>> = {
            let mut guard = lock_mutex(&self.watchers);
            guard.drain().map(|(_, watcher)| watcher).collect()
        };
        for watcher in drained {
            watcher.stop();
        }
    }

    /// 安全停止并异步等待全部受管仓库监听器彻底退出
    pub async fn stop_all_and_wait(&self) {
        let drained: Vec<Arc<RepoWatcher>> = {
            let mut guard = lock_mutex(&self.watchers);
            guard.drain().map(|(_, watcher)| watcher).collect()
        };
        for watcher in drained {
            watcher.stop_and_wait().await;
        }
    }
}

impl Drop for WatcherManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}
