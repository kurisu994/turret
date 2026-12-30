use super::*;

/// `AppState` 构造期冻结的废纸篓投递策略（P0-07：杜绝运行期重复解析 env 与隔离态误进真实系统废纸篓）
#[derive(Debug, Clone)]
enum AppTrashPolicy {
    /// 遵循进程启动阶段单次冻结的隔离运行态；若未启用隔离模式且未配置独立数据目录则走系统废纸篓
    ProcessDefault,
    /// 显式隔离 `AppState`（经 `with_data_dir` / `with_env_and_data_dir` 冻结，绝不回落真实系统废纸篓）
    Isolated(Result<PathBuf, ipc::AppError>),
}

/// 校验并冻结显式隔离 `data_dir` 对应的隔离废纸篓目录（保留合法尾空格路径，仅拦截空串/纯空白/控制字符与符号链接/非目录，P0-07）
pub(crate) fn freeze_isolated_trash_dir(
    data_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    if data_dir.as_os_str().is_empty() {
        return Err(ipc::AppError::invalid_input(
            "隔离应用数据目录为空，拒绝解析废纸篓目标",
        ));
    }
    if let Some(text) = data_dir.to_str() {
        if text.trim().is_empty() {
            return Err(ipc::AppError::invalid_input(
                "隔离应用数据目录不能为纯空白字符串，拒绝解析废纸篓目标",
            ));
        }
        if text.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "隔离应用数据目录包含控制字符，拒绝解析废纸篓目标",
            ));
        }
    } else if data_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ipc::AppError::invalid_input(
            "隔离应用数据目录包含 NUL 字节，拒绝解析废纸篓目标",
        ));
    }
    // 若目录已存在则立即校验不是符号链接/重解析点或普通文件
    match std::fs::symlink_metadata(data_dir) {
        Ok(meta) => {
            let is_reparse = crate::platform::is_symlink_or_reparse_point(data_dir).map_err(|err| {
                ipc::AppError::io_error(format!(
                    "校验隔离应用数据目录 '{}' 属性失败，已拒绝执行: {err}",
                    data_dir.display()
                ))
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离应用数据目录 '{}' 不是合法常规目录，已拒绝执行并禁止回落真实废纸篓",
                    data_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离应用数据目录 '{}' 失败，已拒绝执行: {err}",
                data_dir.display()
            )));
        }
    }
    Ok(data_dir.join("trash"))
}

/// 校验并冻结显式传入的隔离废纸篓目录路径（如 `IsolatedRuntimeConfig.trash_dir`，保留目录本身而非再拼 `/trash`，P0-R7-06）
pub(crate) fn freeze_explicit_isolated_trash_dir(
    trash_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    if trash_dir.as_os_str().is_empty() {
        return Err(ipc::AppError::invalid_input(
            "隔离废纸篓目录为空，拒绝绑定废纸篓目标",
        ));
    }
    if let Some(text) = trash_dir.to_str() {
        if text.trim().is_empty() {
            return Err(ipc::AppError::invalid_input(
                "隔离废纸篓目录不能为纯空白字符串，拒绝绑定废纸篓目标",
            ));
        }
        if text.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "隔离废纸篓目录包含控制字符，拒绝绑定废纸篓目标",
            ));
        }
    } else if trash_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ipc::AppError::invalid_input(
            "隔离废纸篓目录包含 NUL 字节，拒绝绑定废纸篓目标",
        ));
    }
    if let Some(parent) = trash_dir.parent() {
        if !parent.as_os_str().is_empty() {
            match std::fs::symlink_metadata(parent) {
                Ok(meta) => {
                    let is_reparse = crate::platform::is_symlink_or_reparse_point(parent)
                        .map_err(|err| {
                            ipc::AppError::io_error(format!(
                                "校验隔离废纸篓父目录 '{}' 属性失败，已拒绝绑定: {err}",
                                parent.display()
                            ))
                        })?;
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                        return Err(ipc::AppError::invalid_input(format!(
                            "隔离废纸篓父目录 '{}' 不是合法常规目录，已拒绝绑定并禁止回落真实废纸篓",
                            parent.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(ipc::AppError::io_error(format!(
                        "检查隔离废纸篓父目录 '{}' 失败，已拒绝绑定: {err}",
                        parent.display()
                    )));
                }
            }
        }
    }
    match std::fs::symlink_metadata(trash_dir) {
        Ok(meta) => {
            let is_reparse =
                crate::platform::is_symlink_or_reparse_point(trash_dir).map_err(|err| {
                    ipc::AppError::io_error(format!(
                        "校验隔离废纸篓目录 '{}' 属性失败，已拒绝绑定: {err}",
                        trash_dir.display()
                    ))
                })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离废纸篓目录 '{}' 不是合法常规目录，已拒绝绑定并禁止回落真实废纸篓",
                    trash_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离废纸篓目录 '{}' 失败，已拒绝绑定: {err}",
                trash_dir.display()
            )));
        }
    }
    Ok(trash_dir.to_path_buf())
}

/// 核验并安全准备隔离废纸篓目录（非符号链接常规目录；父目录非法或目标被替换为文件/符号链接时 fail-closed 拒绝）
pub(crate) fn ensure_isolated_trash_dir_ready(
    trash_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    let parent = trash_dir.parent().ok_or_else(|| {
        ipc::AppError::invalid_input("隔离废纸篓目录缺少父目录，拒绝执行")
    })?;
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            let is_reparse =
                crate::platform::is_symlink_or_reparse_point(parent).map_err(|err| {
                    ipc::AppError::io_error(format!(
                        "校验隔离数据父目录 '{}' 属性失败: {err}",
                        parent.display()
                    ))
                })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离数据父目录 '{}' 不是合法常规目录，已拒绝废纸篓操作",
                    parent.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(parent).map_err(|create_err| {
                ipc::AppError::io_error(format!(
                    "创建隔离数据目录 '{}' 失败: {create_err}",
                    parent.display()
                ))
            })?;
        }
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离数据父目录 '{}' 失败: {err}",
                parent.display()
            )));
        }
    }

    match std::fs::symlink_metadata(trash_dir) {
        Ok(meta) => {
            let is_reparse =
                crate::platform::is_symlink_or_reparse_point(trash_dir).map_err(|err| {
                    ipc::AppError::io_error(format!(
                        "校验隔离废纸篓目录 '{}' 属性失败: {err}",
                        trash_dir.display()
                    ))
                })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() || is_reparse {
                return Err(ipc::AppError::invalid_input(format!(
                    "隔离废纸篓目录 '{}' 不是合法常规目录，已拒绝执行并保留原文件",
                    trash_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(trash_dir).map_err(|create_err| {
                ipc::AppError::io_error(format!(
                    "创建隔离废纸篓目录 '{}' 失败: {create_err}",
                    trash_dir.display()
                ))
            })?;
        }
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "检查隔离废纸篓目录 '{}' 失败: {err}",
                trash_dir.display()
            )));
        }
    }

    Ok(trash_dir.to_path_buf())
}

/// 应用级共享后端状态（聚合环境修复、`RepoManager`、`RepoWatcherRegistry` 与冻结的废纸篓投递策略）
///
/// 注：原生文件系统监听（`notify` crate）因本波次 `src-tauri/Cargo.toml` 冻结暂不新增，
/// 留待冻结变更审批后再平滑接入；当前生产路径已通过 `RepoWatcherRegistry` 完成
/// `repo_open` 自动启动监听、窗口回焦校验与 `repo_close` 停机回收接线。
#[derive(Debug, Clone)]
pub struct AppState {
    pub env_fix: crate::env_fix::EnvFixState,
    pub repo_manager: Arc<crate::repo_manager::RepoManager>,
    pub watcher_registry: Arc<crate::watcher::RepoWatcherRegistry>,
    trash_policy: AppTrashPolicy,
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
            trash_policy: AppTrashPolicy::ProcessDefault,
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
            trash_policy: AppTrashPolicy::ProcessDefault,
        }
    }

    /// 构造绑定指定应用数据目录的独立隔离 `AppState` 实例（供书签持久化与多仓窗口生命周期集成测试使用）
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_env_and_data_dir(crate::env_fix::EnvFixState::new(), data_dir)
    }

    /// 构造绑定指定环境状态与独立应用数据目录的隔离 `AppState` 实例（统一挂载独立 `RepoWatcherRegistry` 并冻结隔离废纸篓目录）
    pub fn with_env_and_data_dir(
        env_fix: crate::env_fix::EnvFixState,
        data_dir: impl Into<PathBuf>,
    ) -> Self {
        let data_dir_buf: PathBuf = data_dir.into();
        let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
        let repo_manager = crate::repo_manager::RepoManager::with_env_data_dir_and_watcher_shared(
            env_fix.clone(),
            data_dir_buf,
            Arc::clone(&watcher_registry),
        );
        // 与 RepoManager 共享构造期单次冻结结果（P0-07：确保冻结失败状态在 AppState 与独立 RepoHandle 入口 100% 同源传递）
        let frozen_trash = match repo_manager.isolated_trash_policy() {
            crate::repo_manager::IsolatedTrashPolicy::IsolatedDir(dir) => Ok(dir.clone()),
            crate::repo_manager::IsolatedTrashPolicy::FreezeFailed(err) => Err(err.clone()),
            crate::repo_manager::IsolatedTrashPolicy::NotExplicitlyIsolated => Err(
                ipc::AppError::internal_error("隔离 AppState 缺少冻结的废纸篓策略，已拒绝执行"),
            ),
        };
        Self {
            env_fix,
            repo_manager,
            watcher_registry,
            trash_policy: AppTrashPolicy::Isolated(frozen_trash),
        }
    }

    /// 按当前冻结的 `AppState`、`RepoManager` 挂载策略与进程隔离运行态解析显式废纸篓投递目标（P0-07 / P1-N01 / P0-R7-06 / P1-R8-02）：
    /// - 显式隔离 `AppState`（`with_data_dir` / `with_env_and_data_dir`）强制投递至冻结隔离目录，若后续通过 `mount_isolated_runtime_to_services` 更新了 `RepoManager` 隔离策略，则严格以 `RepoManager` 最新冻结策略为准（失败一律 fail-closed）；
    /// - 经 `mount_isolated_runtime_to_services` / `mount_isolated_runtime_to_shared_services` 挂载的隔离实例同步冻结在 `repo_manager.isolated_trash_policy()`，严格路由至该实例隔离废纸篓；
    /// - `ProcessDefault` 若进程启用了显式隔离运行时（`TURRET_ISOLATED_DATA_DIR`）走进程隔离目录；
    /// - 若当前 `env_fix` 已启用 D0 隔离模式却未绑定任何可信隔离废纸篓目录，按 fail-closed 拒绝，绝不回落真实系统废纸篓；
    /// - 正式桌面非隔离启动（即使设置了常规应用数据目录 `set_data_dir`）才返回真实系统废纸篓 `TrashTarget::System`。
    pub fn resolve_trash_target(&self) -> Result<crate::platform::TrashTarget, ipc::AppError> {
        let process_iso = crate::get_initialized_isolated_runtime()?;
        let repo_policy = self.repo_manager.isolated_trash_policy();
        match &self.trash_policy {
            AppTrashPolicy::Isolated(Err(err)) => Err(err.clone()),
            AppTrashPolicy::Isolated(Ok(cached_trash_dir)) => match repo_policy {
                crate::repo_manager::IsolatedTrashPolicy::FreezeFailed(err) => Err(err),
                crate::repo_manager::IsolatedTrashPolicy::IsolatedDir(mgr_trash_dir) => {
                    let ready = ensure_isolated_trash_dir_ready(&mgr_trash_dir)?;
                    Ok(crate::platform::TrashTarget::IsolatedDir(ready))
                }
                crate::repo_manager::IsolatedTrashPolicy::NotExplicitlyIsolated => {
                    let ready = ensure_isolated_trash_dir_ready(cached_trash_dir)?;
                    Ok(crate::platform::TrashTarget::IsolatedDir(ready))
                }
            },
            AppTrashPolicy::ProcessDefault => match repo_policy {
                crate::repo_manager::IsolatedTrashPolicy::IsolatedDir(trash_dir) => {
                    let ready = ensure_isolated_trash_dir_ready(&trash_dir)?;
                    Ok(crate::platform::TrashTarget::IsolatedDir(ready))
                }
                crate::repo_manager::IsolatedTrashPolicy::FreezeFailed(err) => Err(err),
                crate::repo_manager::IsolatedTrashPolicy::NotExplicitlyIsolated => {
                    if let Some(iso) = process_iso {
                        let ready = ensure_isolated_trash_dir_ready(&iso.trash_dir)?;
                        return Ok(crate::platform::TrashTarget::IsolatedDir(ready));
                    }
                    if self.env_fix.is_d0_isolated() {
                        return Err(ipc::AppError::invalid_input(
                            "当前隔离实例已启用 D0 隔离模式，但未绑定可信隔离废纸篓目录，已按 fail-closed 拒绝回落真实系统废纸篓",
                        ));
                    }
                    Ok(crate::platform::TrashTarget::System)
                }
            },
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
