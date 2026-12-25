use super::*;

/// 应用级共享后端状态（聚合环境修复、`RepoManager` 与 `RepoWatcherRegistry`）
///
/// 注：原生文件系统监听（`notify` crate）因本波次 `src-tauri/Cargo.toml` 冻结暂不新增，
/// 留待冻结变更审批后再平滑接入；当前生产路径已通过 `RepoWatcherRegistry` 完成
/// `repo_open` 自动启动监听、窗口回焦校验与 `repo_close` 停机回收接线。
#[derive(Debug, Clone)]
pub struct AppState {
    pub env_fix: crate::env_fix::EnvFixState,
    pub repo_manager: Arc<crate::repo_manager::RepoManager>,
    pub watcher_registry: Arc<crate::watcher::RepoWatcherRegistry>,
}

impl AppState {
    /// 获取进程级全局共享 `AppState`（与各子模块 `shared()` 单例同源，兼容无 Tauri 运行时的单测与冒烟入口）
    pub fn shared() -> Self {
        let repo_manager = Arc::clone(crate::repo_manager::RepoManager::shared());
        let watcher_registry = Arc::clone(crate::watcher::RepoWatcherRegistry::shared());
        repo_manager.set_watcher_registry(Arc::clone(&watcher_registry));
        Self {
            env_fix: crate::env_fix::EnvFixState::shared().clone(),
            repo_manager,
            watcher_registry,
        }
    }

    /// 构造独立隔离的 `AppState` 实例（供测试验证打开/监听/关闭完整生命周期）
    pub fn new(env_fix: crate::env_fix::EnvFixState) -> Self {
        let repo_manager = crate::repo_manager::RepoManager::new_shared(env_fix.clone());
        let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
        repo_manager.set_watcher_registry(Arc::clone(&watcher_registry));
        Self {
            env_fix,
            repo_manager,
            watcher_registry,
        }
    }

    /// 构造绑定指定应用数据目录的独立隔离 `AppState` 实例（供书签持久化与多仓窗口生命周期集成测试使用）
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(crate::env_fix::EnvFixState::new(), data_dir)
    }

    /// 构造绑定指定环境状态与独立应用数据目录的隔离 `AppState` 实例（统一挂载独立 `RepoWatcherRegistry`）
    pub fn with_env_and_data_dir(
        env_fix: crate::env_fix::EnvFixState,
        data_dir: impl Into<PathBuf>,
    ) -> Self {
        let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
        let repo_manager = crate::repo_manager::RepoManager::with_env_data_dir_and_watcher_shared(
            env_fix.clone(),
            data_dir,
            Arc::clone(&watcher_registry),
        );
        Self {
            env_fix,
            repo_manager,
            watcher_registry,
        }
    }

    /// 注入隔离 Git 子进程环境变量覆盖（如独立 `HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_NOSYSTEM=1`，P1-10）
    pub fn set_git_env_overrides(&self, envs: Vec<(std::ffi::OsString, std::ffi::OsString)>) {
        self.repo_manager.set_git_env_overrides(envs);
    }

    /// 打开本地仓库并在活跃 Tokio runtime 内自动注册并启动对应 `RepoWatcher`，
    /// 同时异步记录最近仓库与窗口绑定；若启动监听失败则回收未引用资源。
    pub async fn open_repo(
        &self,
        path: &std::path::Path,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        self.open_repo_for_window(path, None).await
    }

    /// 在指定窗口标签下打开本地仓库（P1-03：支持同仓聚焦已有窗口与窗口切仓释放旧仓资源）
    pub async fn open_repo_for_window(
        &self,
        path: &std::path::Path,
        window_label: Option<&str>,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        self.open_repo_for_window_with_app(path, window_label, None)
            .await
    }

    /// 在调用方真实窗口标签与可选 Tauri `AppHandle` 上下文中打开本地仓库（P1-03 / P1-05 / P2-07）：
    /// - 存在调用方窗口标签或 Tauri 运行时：先在 `.await` 前同步确定调用方窗口标签；
    ///   若目标仓已被其他窗口打开则聚焦该已有窗口且不破坏调用方既有绑定；
    ///   否则绑定到调用方窗口、原子摘除并释放调用方旧仓的未引用 watcher/句柄/预览/在途任务；
    /// - 无窗口标签且无 Tauri 运行时（兼容历史无头 M1.0 并发测试）：复用两阶段 `focus_or_open_repo_in_state`
    ///   优先绑定 `"main"` 并在已占用时自动分配不冲突窗口标签，避免并发测试互相关闭彼此仓库。
    pub async fn open_repo_for_window_with_app(
        &self,
        path: &std::path::Path,
        window_label: Option<&str>,
        app: Option<&tauri::AppHandle>,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        let explicit_window = window_label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(ToString::to_string);

        // 在首次 .await 前同步捕获调用方窗口标签，避免异步等待期间焦点漂移
        let caller_window = match explicit_window {
            Some(label) => Some(label),
            None => app.map(resolve_active_window_label_from_app),
        };

        let Some(caller_label) = caller_window else {
            let response = focus_or_open_repo_in_state(
                self,
                ipc::WindowFocusRequest {
                    path: path.to_string_lossy().into_owned(),
                    preferred_window_label: Some(DEFAULT_MAIN_WINDOW_LABEL.to_string()),
                    request_id: format!("repo-open-{}", uuid::Uuid::new_v4()),
                },
                None,
            )
            .await?;
            if let Some(snapshot) = response.snapshot {
                return Ok(snapshot);
            }
            let (_handle, snapshot) = self.repo_manager.open_repo_handle(path, None).await?;
            return Ok(snapshot);
        };

        let (handle, snapshot) = self.repo_manager.open_repo_handle(path, None).await?;
        let repo_id = handle.repo_id().to_string();

        // 同仓已被其他窗口打开时，统一执行聚焦已有窗口并保留调用方窗口自身绑定
        if let Some(existing_label) = self.repo_manager.window_label_for_repo(&repo_id) {
            if existing_label != caller_label {
                ensure_watcher_started_for_handle(self, &handle)?;
                if let Some(app_handle) = app {
                    focus_existing_tauri_window(app_handle, &existing_label)?;
                }
                let _ = self.repo_manager.record_recent_repo_async(&handle).await;
                return Ok(snapshot);
            }
        }

        // 仅在活跃 Tokio runtime 下自动启动后台监听；若监听启动失败且无既有窗口引用则原子回收会话
        if let Err(err) = ensure_watcher_started_for_handle(self, &handle) {
            if self.repo_manager.window_label_for_repo(&repo_id).is_none() {
                if let Some(closed) = self.repo_manager.close_repo_session(&repo_id) {
                    finalize_closed_repo_session(&closed).await;
                }
            }
            return Err(err);
        }

        // 原子切换调用方窗口绑定，并在旧仓无其他窗口引用时摘除其会话/句柄/watcher 并在锁外释放
        if let Some(prev_closed) = self
            .repo_manager
            .bind_window_repo_and_release_previous(&caller_label, &repo_id)
        {
            finalize_closed_repo_session(&prev_closed).await;
        }

        // P2-07：异步非阻塞写入最近打开记录，避免阻塞 Tokio 工作线程
        let _ = self.repo_manager.record_recent_repo_async(&handle).await;
        Ok(snapshot)
    }

    /// 关闭指定已打开仓库（P1-05）：原子一次性摘除当前代次会话、句柄、窗口映射与对应 `RepoWatcher` 实例，
    /// 随后取消该仓所有在途 AI 与写操作、清理图片预览，并在锁外等待被摘除的具体 watcher 实例彻底停机。
    pub async fn close_repo(&self, repo_id: &str) -> Result<bool, ipc::AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(ipc::AppError::invalid_input(
                "Repository id must not be empty",
            ));
        }
        if let Some(closed_session) = self.repo_manager.close_repo_session(trimmed) {
            let had_handle = closed_session.handle.is_some();
            finalize_closed_repo_session(&closed_session).await;
            return Ok(had_handle);
        }
        let _ = cancel_ai_generations_for_repo(trimmed);
        let _ = cancel_operations_for_repo(trimmed);
        let _ = crate::git::reader::release_image_previews_for_repo(trimmed);
        Ok(false)
    }
}
