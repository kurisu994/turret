//! Turret Tauri v2 后端库入口与 IPC 命令注册中心

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

pub mod ai;
pub mod env_fix;
pub mod git;
pub mod ipc;
pub mod ipc_m11;
pub mod platform;
pub mod repo_manager;
pub mod thresholds;
pub mod watcher;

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

/// 若处于活跃 Tokio runtime 且尚未注册当前代次的活跃监听器，则为仓库句柄启动 `RepoWatcher`
fn ensure_watcher_started_for_handle(
    state: &AppState,
    handle: &Arc<crate::repo_manager::RepoHandle>,
) -> Result<(), ipc::AppError> {
    if tokio::runtime::Handle::try_current().is_ok() {
        let needs_start = match state.watcher_registry.get_watcher(handle.repo_id()) {
            Some(existing) => {
                existing.session_generation() != handle.session_generation()
                    || !existing.is_running()
            }
            None => true,
        };
        if needs_start {
            state
                .watcher_registry
                .watch_repo(Arc::clone(handle), crate::watcher::WatchConfig::default())?;
        }
    }
    Ok(())
}

/// 从 Tauri `AppHandle` 同步解析当前活动窗口标签（优先聚焦窗口 -> 主窗口 `main` -> 首个窗口 -> `"main"`）
fn resolve_active_window_label_from_app(app: &tauri::AppHandle) -> String {
    let targets = collect_sorted_action_targets(app);
    if let Some(focused) = targets.iter().find(|win| win.focused) {
        return focused.label.clone();
    }
    if let Some(main_win) = targets
        .iter()
        .find(|win| win.label == DEFAULT_MAIN_WINDOW_LABEL)
    {
        return main_win.label.clone();
    }
    if let Some(first) = targets.first() {
        return first.label.clone();
    }
    DEFAULT_MAIN_WINDOW_LABEL.to_string()
}

/// 在 Tauri 运行时中恢复并聚焦指定标签的已有窗口，严格传播原生窗口激活错误（RES-R1-P1-03）
fn focus_existing_tauri_window(
    app: &tauri::AppHandle,
    window_label: &str,
) -> Result<(), ipc::AppError> {
    let Some(existing_window) = app.get_webview_window(window_label) else {
        return Err(ipc::AppError::stale_state(
            format!("Native window '{window_label}' is no longer available to focus"),
            None,
            None,
            None,
        ));
    };
    existing_window.unminimize().map_err(|err| {
        ipc::AppError::internal_error(format!(
            "Failed to unminimize repository window '{window_label}': {err}"
        ))
    })?;
    existing_window.show().map_err(|err| {
        ipc::AppError::internal_error(format!(
            "Failed to show repository window '{window_label}': {err}"
        ))
    })?;
    existing_window.set_focus().map_err(|err| {
        ipc::AppError::internal_error(format!(
            "Failed to focus repository window '{window_label}': {err}"
        ))
    })?;
    Ok(())
}

/// 根据仓库规范工作区路径构造多仓窗口标题
fn derive_window_title_for_repo(worktree_path: &str) -> String {
    let trimmed = worktree_path.trim();
    if trimmed.is_empty() {
        return "Turret".to_string();
    }
    let dir_name = std::path::Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    match dir_name {
        Some(name) => format!("Turret — {name}"),
        None => "Turret".to_string(),
    }
}

/// 窗口关闭生命周期阶段（P1-06：严格区分可取消的 `CloseRequested` 与不可撤销的 `Destroyed`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCloseLifecyclePhase {
    /// 窗口收到关闭请求（前端仍可能调用 `preventDefault()` 取消关闭，此时绝不释放仓库资源）
    CloseRequested,
    /// 窗口已进入不可撤销销毁阶段，执行窗口及无引用仓库资源的原子摘除与异步停机
    Destroyed,
}

/// 同步取消已摘除仓库会话关联的在途 AI、写操作与图片预览句柄（R1-P1-11：按会话代次精准隔离，绝不误杀同仓重开后的新会话）
fn cancel_detached_repo_session_resources(closed: &crate::repo_manager::ClosedRepoSession) {
    if closed.session_generation > 0 {
        let _ = cancel_ai_generations_for_repo_session(&closed.repo_id, closed.session_generation);
        let _ = cancel_operations_for_repo_session(&closed.repo_id, closed.session_generation);
    } else {
        let _ = cancel_ai_generations_for_repo(&closed.repo_id);
        let _ = cancel_operations_for_repo(&closed.repo_id);
    }
    // 当关闭会话无不可变令牌时兜底按 repo_id 释放图片预览；带令牌的会话在 mark_session_closed 时已使旧预览永久失效，
    // 避免旧会话延迟回收误清同仓库新会话签发的图片预览句柄
    if closed.session_token.is_none() {
        let _ = crate::git::reader::release_image_previews_for_repo(&closed.repo_id);
    }
}

/// 异步完成已摘除仓库会话的完整回收：取消在途任务/预览并在锁外等待被摘除的具体 `RepoWatcher` 实例彻底停机（P1-05）
async fn finalize_closed_repo_session(closed: &crate::repo_manager::ClosedRepoSession) {
    cancel_detached_repo_session_resources(closed);
    closed.wait_for_watcher_stop().await;
}

/// 同步摘除窗口关联的在途 AI、菜单上下文缓存与无引用仓库会话/句柄/watcher 实例（P1-05 / P1-06）
fn begin_release_window_resources_session(
    state: &AppState,
    window_label: &str,
) -> Option<crate::repo_manager::ClosedRepoSession> {
    let trimmed = window_label.trim();
    if trimmed.is_empty() {
        return None;
    }
    let _ = cancel_ai_generations_for_window(trimmed);
    clear_window_menu_context(Some(trimmed));
    let closed_session = state.repo_manager.release_window_and_close_session(trimmed);
    if let Some(ref session) = closed_session {
        cancel_detached_repo_session_resources(session);
    }
    closed_session
}

/// 按窗口标签追踪在途 Clone 操作 ID（用于窗口异常销毁时强制取消并清理半成品，防止孤儿进程残留）
fn shared_window_clone_operations() -> &'static StdMutex<HashMap<String, HashSet<String>>> {
    static MAP: OnceLock<StdMutex<HashMap<String, HashSet<String>>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

struct WindowCloneOperationGuard {
    window_label: String,
    operation_id: String,
}

impl WindowCloneOperationGuard {
    fn register(window_label: Option<&str>, operation_id: &str) -> Option<Self> {
        let label = window_label?.trim();
        let op_id = operation_id.trim();
        if label.is_empty() || op_id.is_empty() {
            return None;
        }
        let mut map = lock_mutex(shared_window_clone_operations());
        map.entry(label.to_string())
            .or_default()
            .insert(op_id.to_string());
        Some(Self {
            window_label: label.to_string(),
            operation_id: op_id.to_string(),
        })
    }
}

impl Drop for WindowCloneOperationGuard {
    fn drop(&mut self) {
        let mut map = lock_mutex(shared_window_clone_operations());
        if let Some(ops) = map.get_mut(&self.window_label) {
            ops.remove(&self.operation_id);
            if ops.is_empty() {
                map.remove(&self.window_label);
            }
        }
    }
}

fn take_window_clone_operations(window_label: &str) -> Vec<String> {
    let trimmed = window_label.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut map = lock_mutex(shared_window_clone_operations());
    map.remove(trimmed)
        .map(|ops| ops.into_iter().collect())
        .unwrap_or_default()
}

/// 完整释放窗口资源：强制取消并等待该窗口归属的在途 Clone 清理完成，并等待被摘除的具体 `RepoWatcher` 实例彻底停机
pub async fn release_window_resources(state: &AppState, window_label: &str) -> Option<String> {
    let clone_ops = take_window_clone_operations(window_label);
    let closed_session = begin_release_window_resources_session(state, window_label);
    for op_id in clone_ops {
        let _ = git::cli_writer::cancel_clone(ipc::CloneCancelRequest {
            operation_id: op_id,
        })
        .await;
    }
    if let Some(session) = closed_session {
        session.wait_for_watcher_stop().await;
        return Some(session.repo_id);
    }
    None
}

/// 按窗口关闭生命周期阶段协调资源释放（P1-06）：
/// - `CloseRequested`：不释放仓库句柄、watcher 或图片预览，保障前端取消关闭后存活窗口状态完好；
/// - `Destroyed`：原子摘除窗口与无引用仓库会话并等待该具体代次 `RepoWatcher` 退出。
pub async fn handle_window_close_lifecycle(
    state: &AppState,
    window_label: &str,
    phase: WindowCloseLifecyclePhase,
) -> Option<String> {
    match phase {
        WindowCloseLifecyclePhase::CloseRequested => None,
        WindowCloseLifecyclePhase::Destroyed => release_window_resources(state, window_label).await,
    }
}

/// 两阶段开窗核心状态机（P1-01 / P2-07 / RES-R1-P1-03）：
/// 保留位覆盖 watcher 启动与窗口创建全流程；绑定提交与原生窗口显示/聚焦前均重新核对会话与绑定有效性；
/// 原生激活失败时自动销毁已建窗口、回滚绑定与无引用会话、不写最近记录并返回真实错误。
async fn focus_or_open_repo_core<W, OnFocused, CreateWindow, CreateFut, OnCommitted, OnCommitErr>(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    on_focused_existing: OnFocused,
    create_window: CreateWindow,
    on_committed: OnCommitted,
    on_commit_err: OnCommitErr,
) -> Result<ipc::WindowFocusResponse, ipc::AppError>
where
    OnFocused: FnOnce(&str) -> Result<(), ipc::AppError>,
    CreateWindow: FnOnce(String, String) -> CreateFut,
    CreateFut: std::future::Future<Output = Result<W, ipc::AppError>>,
    OnCommitted: FnOnce(&W, &ipc::WindowFocusResponse) -> Result<(), ipc::AppError>,
    OnCommitErr: FnOnce(W),
{
    let prep = match state
        .repo_manager
        .begin_focus_or_open_repo_with_cleanup(request)
        .await
    {
        Ok(prep) => prep,
        Err(failure) => {
            let repo_manager::FocusOrOpenFailure {
                error,
                closed_session,
            } = *failure;
            if let Some(closed) = closed_session {
                finalize_closed_repo_session(&closed).await;
            }
            return Err(error);
        }
    };

    match prep {
        crate::repo_manager::WindowFocusPreparation::ReservedConcurrent { response } => {
            Ok(response)
        }
        crate::repo_manager::WindowFocusPreparation::FocusedExisting { response, handle } => {
            ensure_watcher_started_for_handle(state, &handle)?;
            let gen = handle.session_generation();
            if !state.repo_manager.is_window_bound_to_active_session(
                &response.window_label,
                &response.repo_id,
                gen,
            ) {
                let (state_ver, index_ver) = handle.current_versions();
                return Err(ipc::AppError::stale_state(
                    format!(
                        "Repository session '{}' or window '{}' became inactive before focusing",
                        response.repo_id, response.window_label
                    ),
                    None,
                    Some(state_ver),
                    Some(index_ver),
                ));
            }
            on_focused_existing(&response.window_label)?;
            let _ = state.repo_manager.record_recent_repo_async(&handle).await;
            Ok(response)
        }
        crate::repo_manager::WindowFocusPreparation::ReservedNew(pending) => {
            if let Err(err) = ensure_watcher_started_for_handle(state, pending.handle()) {
                if let Some(closed) = pending.rollback() {
                    finalize_closed_repo_session(&closed).await;
                }
                return Err(err);
            }

            let window_label = pending.window_label().to_string();
            let title = derive_window_title_for_repo(pending.canonical_worktree_path());
            let created_window = match create_window(window_label, title).await {
                Ok(win) => win,
                Err(err) => {
                    if let Some(closed) = pending.rollback() {
                        finalize_closed_repo_session(&closed).await;
                    }
                    return Err(err);
                }
            };

            let committed_handle = Arc::clone(pending.handle());
            let committed_gen = committed_handle.session_generation();

            match pending.commit_binding_only_with_cleanup().await {
                Ok(response) => {
                    // RES-R1-P1-03：原生显示与聚焦前再次核对绑定与会话有效性，防止激活瞬间操作已失效会话
                    if !state.repo_manager.is_window_bound_to_active_session(
                        &response.window_label,
                        &response.repo_id,
                        committed_gen,
                    ) {
                        on_commit_err(created_window);
                        if response.outcome == ipc::WindowFocusOutcome::OpenedNew {
                            if let Some(closed) = state
                                .repo_manager
                                .rollback_window_after_native_activation_failure(
                                    &response.window_label,
                                    &response.repo_id,
                                    committed_gen,
                                )
                            {
                                finalize_closed_repo_session(&closed).await;
                            }
                        }
                        let (state_ver, index_ver) = committed_handle.current_versions();
                        return Err(ipc::AppError::stale_state(
                            format!(
                                "Repository session '{}' closed before native window '{}' activation",
                                response.repo_id, response.window_label
                            ),
                            None,
                            Some(state_ver),
                            Some(index_ver),
                        ));
                    }

                    if let Err(activate_err) = on_committed(&created_window, &response) {
                        on_commit_err(created_window);
                        if response.outcome == ipc::WindowFocusOutcome::OpenedNew {
                            if let Some(closed) = state
                                .repo_manager
                                .rollback_window_after_native_activation_failure(
                                    &response.window_label,
                                    &response.repo_id,
                                    committed_gen,
                                )
                            {
                                finalize_closed_repo_session(&closed).await;
                            }
                        }
                        return Err(activate_err);
                    }

                    // 仅在绑定提交与原生窗口显示/聚焦全部成功后才写入最近打开记录
                    let _ = state
                        .repo_manager
                        .record_recent_repo_async(&committed_handle)
                        .await;
                    Ok(response)
                }
                Err(failure) => {
                    on_commit_err(created_window);
                    let repo_manager::FocusOrOpenFailure {
                        error,
                        closed_session,
                    } = *failure;
                    if let Some(closed) = closed_session {
                        finalize_closed_repo_session(&closed).await;
                    }
                    Err(error)
                }
            }
        }
    }
}

/// 带可注入异步窗口创建器的两阶段开窗入口（供 P1-01 并发占位与失败回滚集成测试直接复现生产状态机）
pub async fn focus_or_open_repo_in_state_with_window_creator<F, Fut>(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    create_window: F,
) -> Result<ipc::WindowFocusResponse, ipc::AppError>
where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<(), ipc::AppError>>,
{
    focus_or_open_repo_core(
        state,
        request,
        |_| Ok(()),
        create_window,
        |&(), _| Ok(()),
        |()| {},
    )
    .await
}

/// 带可注入原生激活与销毁回滚钩子的两阶段开窗入口（供 RES-R1-P1-03 回归验证原生 show/set_focus 失败完整回滚）
#[cfg(test)]
async fn focus_or_open_repo_in_state_with_activation_hooks<W, F, Fut, OnAct, OnDestroy>(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    create_window: F,
    on_activate: OnAct,
    on_destroy: OnDestroy,
) -> Result<ipc::WindowFocusResponse, ipc::AppError>
where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<W, ipc::AppError>>,
    OnAct: FnOnce(&W, &ipc::WindowFocusResponse) -> Result<(), ipc::AppError>,
    OnDestroy: FnOnce(W),
{
    focus_or_open_repo_core(
        state,
        request,
        |_| Ok(()),
        create_window,
        on_activate,
        on_destroy,
    )
    .await
}

/// 按规范路径聚焦已有仓库窗口或创建新窗口的核心协调逻辑（P1-01 / P2-07 / RES-R1-P1-03）：
/// - 保留位全程覆盖 `RepoWatcher` 启动与 `WebviewWindowBuilder::build()`，完成后才一次性提交绑定；
/// - 存在 Tauri `AppHandle` 时先聚焦已有 `WebviewWindow`，不存在时按默认布局尺寸创建新窗口（初始隐藏并在 commit 后显示聚焦）；
/// - 任一步失败（含原生 `show`/`set_focus` 失败）时立即销毁已创建窗口、回滚绑定与未引用句柄/watcher、不写最近记录并返回真实错误。
pub async fn focus_or_open_repo_in_state(
    state: &AppState,
    request: ipc::WindowFocusRequest,
    app: Option<&tauri::AppHandle>,
) -> Result<ipc::WindowFocusResponse, ipc::AppError> {
    enum TauriOpenWindowHandle {
        None,
        Reused(tauri::WebviewWindow),
        Created(tauri::WebviewWindow),
    }

    let app_for_focus = app.cloned();
    let app_for_create = app.cloned();
    focus_or_open_repo_core(
        state,
        request,
        move |label| {
            if let Some(ref app_handle) = app_for_focus {
                focus_existing_tauri_window(app_handle, label)?;
            }
            Ok(())
        },
        move |window_label, title| async move {
            let Some(app_handle) = app_for_create else {
                return Ok(TauriOpenWindowHandle::None);
            };
            if let Some(existing) = app_handle.get_webview_window(&window_label) {
                return Ok(TauriOpenWindowHandle::Reused(existing));
            }
            let new_window = tauri::WebviewWindowBuilder::new(
                &app_handle,
                window_label.as_str(),
                tauri::WebviewUrl::App(PathBuf::from("index.html")),
            )
            .title(title)
            .visible(false)
            .inner_size(
                f64::from(ipc::DEFAULT_LAYOUT_WIDTH),
                f64::from(ipc::DEFAULT_LAYOUT_HEIGHT),
            )
            .min_inner_size(f64::from(ipc::MIN_WINDOW_WIDTH), 600.0)
            .resizable(true)
            .build()
            .map_err(|err| {
                ipc::AppError::internal_error(format!(
                    "Failed to create repository window '{window_label}': {err}"
                ))
            })?;
            Ok(TauriOpenWindowHandle::Created(new_window))
        },
        |win_handle, resp| match win_handle {
            TauriOpenWindowHandle::None => Ok(()),
            TauriOpenWindowHandle::Reused(win) => {
                win.unminimize().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to unminimize repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                win.show().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to show repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                win.set_focus().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to focus repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                Ok(())
            }
            TauriOpenWindowHandle::Created(win) => {
                win.show().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to show newly created repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                win.set_focus().map_err(|err| {
                    ipc::AppError::internal_error(format!(
                        "Failed to focus newly created repository window '{}': {err}",
                        resp.window_label
                    ))
                })?;
                Ok(())
            }
        },
        |win_handle| {
            if let TauriOpenWindowHandle::Created(win) = win_handle {
                let _ = win.destroy();
            }
        },
    )
    .await
}

/// 布局持久化文件名称、结构版本与 Working Copy 上下分割比例安全范围（与前端共享契约一致）
const LAYOUT_STORE_FILE_NAME: &str = "layout-store.json";
const LAYOUT_STORE_SCHEMA_VERSION: u32 = 1;
const MIN_WORKING_COPY_COMPOSER_RATIO: f64 = 0.15;
const MAX_WORKING_COPY_COMPOSER_RATIO: f64 = 0.75;

static NEXT_LAYOUT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_layout_store_schema_version() -> u32 {
    LAYOUT_STORE_SCHEMA_VERSION
}

/// 布局持久化文件根结构（条目按 `serde_json::Value` 存储，单仓损坏绝不连带破坏其余合法仓）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LayoutStoreFile {
    #[serde(default = "default_layout_store_schema_version")]
    version: u32,
    #[serde(default)]
    entries: HashMap<String, serde_json::Value>,
    /// 按存储键记录已落盘的最高单调写入序号（用于拦截乱序晚到的旧保存请求）
    #[serde(default)]
    write_sequences: HashMap<String, u64>,
    /// 按存储键记录已落盘的最高单调写入代次（用于跨窗口乐观并发接管）
    #[serde(default)]
    write_epochs: HashMap<String, u64>,
    /// 按存储键记录当前持有落盘权的窗口写入方标识
    #[serde(default)]
    writer_ids: HashMap<String, String>,
}

fn shared_layout_store_lock() -> &'static StdMutex<()> {
    static LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| StdMutex::new(()))
}

fn normalize_path_lexical_and_canonical(path: &std::path::Path) -> Result<PathBuf, ipc::AppError> {
    if path.as_os_str().is_empty() {
        return Err(ipc::AppError::invalid_input("应用数据目录路径不能为空"));
    }
    if !path.is_absolute() {
        return Err(ipc::AppError::invalid_input(format!(
            "应用数据目录必须为绝对路径: '{}'",
            path.display()
        )));
    }
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(ipc::AppError::invalid_input(format!(
                "应用数据目录不允许包含上级目录穿越段 '..': '{}'",
                path.display()
            )));
        }
    }

    // 沿最近已存在的祖先目录执行规范化并拼接未创建后缀，防止符号链接绕过 Git 仓库边界检查
    let mut existing = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Err(ipc::AppError::io_error(format!(
                "应用数据目录根路径不可访问: '{}'",
                path.display()
            )));
        };
        suffix.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return Err(ipc::AppError::io_error(format!(
                "应用数据目录缺少可规范化的祖先目录: '{}'",
                path.display()
            )));
        };
        existing = parent.to_path_buf();
    }

    let mut canonical = std::fs::canonicalize(&existing).map_err(|err| {
        ipc::AppError::io_error(format!(
            "规范化应用数据目录 '{}' 失败: {err}",
            existing.display()
        ))
    })?;
    for part in suffix.into_iter().rev() {
        canonical.push(part);
    }
    Ok(canonical)
}

fn is_bare_git_repo_dir(dir: &std::path::Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

fn path_is_within_or_equal(candidate: &std::path::Path, base: &std::path::Path) -> bool {
    candidate == base || candidate.starts_with(base)
}

/// 校验并规范化布局持久化使用的应用数据目录：
/// - 必须为不含 `..` 的绝对路径；
/// - 绝不能位于任何磁盘 Git 仓库工作区、`.git` 管理目录或裸仓库内部；
/// - 绝不能位于 `RepoManager` 中任何已知打开仓库的工作区、`git_dir` 或 `common_dir` 内。
pub fn validate_layout_app_data_dir(
    app_data_dir: &std::path::Path,
) -> Result<PathBuf, ipc::AppError> {
    let canonical = normalize_path_lexical_and_canonical(app_data_dir)?;

    for comp in canonical.components() {
        if let std::path::Component::Normal(seg) = comp {
            if seg.to_string_lossy().eq_ignore_ascii_case(".git") {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝在 .git 管理目录内读写布局文件: '{}'",
                    canonical.display()
                )));
            }
        }
    }

    for ancestor in canonical.ancestors() {
        let dot_git = ancestor.join(".git");
        if std::fs::symlink_metadata(&dot_git).is_ok() || is_bare_git_repo_dir(ancestor) {
            return Err(ipc::AppError::invalid_input(format!(
                "拒绝在 Git 仓库工作区或元数据目录内读写布局文件: '{}'",
                canonical.display()
            )));
        }
    }

    let manager = crate::repo_manager::RepoManager::shared();
    for open_id in manager.list_open_repo_ids() {
        if let Ok(handle) = manager.get_handle(&open_id) {
            if path_is_within_or_equal(&canonical, handle.worktree_root())
                || path_is_within_or_equal(&canonical, handle.git_dir())
                || path_is_within_or_equal(&canonical, handle.common_dir())
            {
                return Err(ipc::AppError::invalid_input(format!(
                    "拒绝在已打开 Git 仓库 '{}' 目录内读写布局文件: '{}'",
                    open_id,
                    canonical.display()
                )));
            }
        }
    }

    Ok(canonical)
}

/// 直接从可信 Tauri `AppHandle` 解析并校验应用数据目录（失败直接返回错误，绝不回退环境变量或临时目录）
fn resolve_trusted_app_data_dir(app: &tauri::AppHandle) -> Result<PathBuf, ipc::AppError> {
    let resolved = app.path().app_data_dir().map_err(|err| {
        ipc::AppError::io_error(format!("无法从 Tauri 运行时解析可信应用数据目录: {err}"))
    })?;
    validate_layout_app_data_dir(&resolved)
}

fn normalize_layout_repo_id(repo_id: Option<&str>) -> Option<String> {
    repo_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn layout_storage_key(window_kind: ipc::WindowKind, repo_id: Option<&str>) -> String {
    let kind_prefix = match window_kind {
        ipc::WindowKind::Main => "main",
        ipc::WindowKind::Bookmarks => "bookmarks",
    };
    match normalize_layout_repo_id(repo_id) {
        Some(id) => format!("{kind_prefix}::repo:{id}"),
        None => format!("{kind_prefix}::__global__"),
    }
}

fn default_layout_for(
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> ipc::LayoutSnapshot {
    let mut fallback = ipc::LayoutSnapshot::default_main();
    fallback.repo_id = normalize_layout_repo_id(repo_id.as_deref());
    fallback.window_kind = window_kind;
    fallback
}

/// 严格校验待落盘的布局快照，阻断非有限/越界/非法比例与非法写入序号写入磁盘
pub fn validate_layout_snapshot_for_save(
    layout: &ipc::LayoutSnapshot,
) -> Result<(), ipc::AppError> {
    if layout.version == 0 {
        return Err(ipc::AppError::invalid_input(
            "Layout snapshot version must be greater than 0",
        ));
    }
    if layout.write_sequence == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout writeSequence must be greater than 0 when specified",
        ));
    }
    if layout.write_epoch == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout writeEpoch must be greater than 0 when specified",
        ));
    }
    if let Some(ref writer_id) = layout.writer_id {
        if writer_id.trim().is_empty() || writer_id.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "Layout writerId must be non-empty and contain no control characters when specified",
            ));
        }
    }
    if layout.expected_base_sequence == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout expectedBaseSequence must be greater than 0 when specified",
        ));
    }
    if layout.expected_base_epoch == Some(0) {
        return Err(ipc::AppError::invalid_input(
            "Layout expectedBaseEpoch must be greater than 0 when specified",
        ));
    }
    if let Some(ref base_writer_id) = layout.expected_base_writer_id {
        if base_writer_id.trim().is_empty() || base_writer_id.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "Layout expectedBaseWriterId must be non-empty and contain no control characters when specified",
            ));
        }
    }
    if !layout.has_valid_column_ratios() {
        return Err(ipc::AppError::invalid_input(
            "Layout column ratios must be finite positive numbers summing to 1.0",
        ));
    }
    if layout.width < ipc::MIN_WINDOW_WIDTH {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout window width ({}) must be >= {}",
            layout.width,
            ipc::MIN_WINDOW_WIDTH
        )));
    }
    if layout.height == 0 {
        return Err(ipc::AppError::invalid_input(
            "Layout window height must be greater than 0",
        ));
    }
    if !layout.working_copy_composer_ratio.is_finite()
        || layout.working_copy_composer_ratio < MIN_WORKING_COPY_COMPOSER_RATIO
        || layout.working_copy_composer_ratio > MAX_WORKING_COPY_COMPOSER_RATIO
    {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout workingCopyComposerRatio ({}) must be finite and within [{MIN_WORKING_COPY_COMPOSER_RATIO}, {MAX_WORKING_COPY_COMPOSER_RATIO}]",
            layout.working_copy_composer_ratio
        )));
    }
    if layout.sidebar_width < ipc::MIN_SIDEBAR_WIDTH {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout sidebarWidth ({}) must be >= {}",
            layout.sidebar_width,
            ipc::MIN_SIDEBAR_WIDTH
        )));
    }
    if layout.right_panel_width < ipc::MIN_RIGHT_PANEL_WIDTH {
        return Err(ipc::AppError::invalid_input(format!(
            "Layout rightPanelWidth ({}) must be >= {}",
            layout.right_panel_width,
            ipc::MIN_RIGHT_PANEL_WIDTH
        )));
    }
    Ok(())
}

/// 校验布局快照自带的归属字段（`repo_id` 与 `window_kind`）与目标存储键是否严格一致
pub fn validate_layout_ownership(
    layout: &ipc::LayoutSnapshot,
    expected_repo_id: Option<&str>,
    expected_window_kind: ipc::WindowKind,
) -> Result<(), ipc::AppError> {
    let expected_repo = normalize_layout_repo_id(expected_repo_id);
    let actual_repo = normalize_layout_repo_id(layout.repo_id.as_deref());
    if actual_repo != expected_repo || layout.window_kind != expected_window_kind {
        return Err(ipc::AppError::invalid_input(format!(
            "布局快照归属不匹配：期望 (repoId={expected_repo:?}, windowKind={expected_window_kind:?})，实际 (repoId={actual_repo:?}, windowKind={:?})",
            layout.window_kind
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "layout_ownership_mismatch",
            "expectedRepoId": expected_repo,
            "actualRepoId": actual_repo,
            "expectedWindowKind": expected_window_kind,
            "actualWindowKind": layout.window_kind,
        })));
    }
    Ok(())
}

/// 对读取出的布局快照执行归属校验与边界安全清洗：
/// - 必须先验证快照内 `repo_id` 与 `window_kind` 与目标键一致，不匹配时直接拒绝采用并回退默认布局，绝不静默改写归属；
/// - 发现越界或非有限值时仅回退当前条目为默认布局。
pub fn sanitize_loaded_layout(
    layout: ipc::LayoutSnapshot,
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> ipc::LayoutSnapshot {
    let normalized_repo_id = normalize_layout_repo_id(repo_id.as_deref());
    if validate_layout_ownership(&layout, normalized_repo_id.as_deref(), window_kind).is_err() {
        return default_layout_for(normalized_repo_id, window_kind);
    }
    if validate_layout_snapshot_for_save(&layout).is_ok() {
        let mut sanitized = layout;
        sanitized.repo_id = normalized_repo_id;
        sanitized.window_kind = window_kind;
        sanitized
    } else {
        default_layout_for(normalized_repo_id, window_kind)
    }
}

enum ReadLayoutStoreOutcome {
    Loaded(LayoutStoreFile),
    NotFound,
    CorruptJson,
}

/// 读取布局存储文件：仅 `ErrorKind::NotFound` 视为空存储，其他 I/O 错误必须保留原文件并直接返回错误
fn read_layout_store_file(
    store_path: &std::path::Path,
) -> Result<ReadLayoutStoreOutcome, ipc::AppError> {
    let bytes = match std::fs::read(store_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReadLayoutStoreOutcome::NotFound);
        }
        Err(err) => {
            return Err(ipc::AppError::io_error(format!(
                "读取布局存储文件 '{}' 失败（已保留原文件）: {err}",
                store_path.display()
            )));
        }
    };

    match serde_json::from_slice::<LayoutStoreFile>(&bytes) {
        Ok(store) => Ok(ReadLayoutStoreOutcome::Loaded(store)),
        Err(_) => Ok(ReadLayoutStoreOutcome::CorruptJson),
    }
}

/// 临时文件独占清理守卫：仅在本次调用成功 `create_new` 后才负责清理
struct OwnedTempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl OwnedTempFileGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedTempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn atomic_write_layout_store(
    target_path: &std::path::Path,
    bytes: &[u8],
) -> Result<(), ipc::AppError> {
    let parent = target_path
        .parent()
        .ok_or_else(|| ipc::AppError::io_error("布局存储路径缺少父目录"))?;
    std::fs::create_dir_all(parent).map_err(|err| {
        ipc::AppError::io_error(format!(
            "创建布局应用数据目录 '{}' 失败: {err}",
            parent.display()
        ))
    })?;

    let seq = NEXT_LAYOUT_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let tmp_path = parent.join(format!(".layout-store.{pid}.{seq}.{nonce}.tmp"));

    // create_new 失败时绝不删除同名目标路径，仅在创建成功后激活临时文件清理守卫
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| {
            ipc::AppError::io_error(format!(
                "创建布局临时文件 '{}' 失败: {err}",
                tmp_path.display()
            ))
        })?;
    let mut tmp_guard = OwnedTempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    file.write_all(bytes).map_err(|err| {
        ipc::AppError::io_error(format!(
            "写入布局临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.flush().map_err(|err| {
        ipc::AppError::io_error(format!(
            "刷新布局临时文件 '{}' 失败: {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        ipc::AppError::io_error(format!(
            "同步布局临时文件 '{}' 至磁盘失败: {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    // 严禁先删除旧目标文件；直接调用平台原生原子替换（POSIX rename / Windows MoveFileExW）
    crate::platform::atomic_replace_file(&tmp_path, target_path).map_err(|err| {
        ipc::AppError::io_error(format!(
            "原子替换布局存储文件 '{}' 失败（原文件已保留）: {err}",
            target_path.display()
        ))
    })?;
    tmp_guard.disarm();
    Ok(())
}

/// 在指定应用数据目录内按 `(window_kind, repo_id)` 独立原子持久化布局快照（严禁写入任何 Git 仓库目录；校验窗口写入方、代次、单调写入序号与读取基线版本防旧覆新）
pub fn layout_save_in_dir(
    app_data_dir: &std::path::Path,
    layout: ipc::LayoutSnapshot,
) -> Result<(), ipc::AppError> {
    layout_save_in_dir_with_writer(app_data_dir, layout, atomic_write_layout_store)
}

/// 可注入磁盘写函数的布局保存核心实现（供生产原子替换与单测确定性模拟普通 I/O 失败共用同一校验路径）
fn layout_save_in_dir_with_writer<W>(
    app_data_dir: &std::path::Path,
    mut layout: ipc::LayoutSnapshot,
    write_store: W,
) -> Result<(), ipc::AppError>
where
    W: FnOnce(&std::path::Path, &[u8]) -> Result<(), ipc::AppError>,
{
    let validated_dir = validate_layout_app_data_dir(app_data_dir)?;
    layout.repo_id = normalize_layout_repo_id(layout.repo_id.as_deref());
    validate_layout_snapshot_for_save(&layout)?;
    layout.writer_id = layout.writer_id.map(|writer| writer.trim().to_string());

    // 提取并规范化写入者声明的读取基线版本（CAS 前置条件），不将其持久化进布局条目正文
    let expected_base_writer = layout
        .expected_base_writer_id
        .take()
        .map(|writer| writer.trim().to_string());
    let expected_base_epoch = layout.expected_base_epoch.take();
    let expected_base_seq = layout.expected_base_sequence.take();

    let storage_key = layout_storage_key(layout.window_kind, layout.repo_id.as_deref());
    let layout_value = serde_json::to_value(&layout).map_err(|err| {
        ipc::AppError::serialization_error(format!("Failed to serialize layout snapshot: {err}"))
    })?;

    let _guard = lock_mutex(shared_layout_store_lock());
    let store_path = validated_dir.join(LAYOUT_STORE_FILE_NAME);
    let mut store = match read_layout_store_file(&store_path)? {
        ReadLayoutStoreOutcome::Loaded(existing) => existing,
        ReadLayoutStoreOutcome::NotFound | ReadLayoutStoreOutcome::CorruptJson => LayoutStoreFile {
            version: LAYOUT_STORE_SCHEMA_VERSION,
            entries: HashMap::new(),
            write_sequences: HashMap::new(),
            write_epochs: HashMap::new(),
            writer_ids: HashMap::new(),
        },
    };

    // 提取已落盘的 (writer_id, write_epoch, write_sequence) 乐观并发水位
    let embedded_seq = store
        .entries
        .get(&storage_key)
        .and_then(|val| val.get("writeSequence"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&seq| seq > 0);
    let stored_seq = match (
        store
            .write_sequences
            .get(&storage_key)
            .copied()
            .filter(|&seq| seq > 0),
        embedded_seq,
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let embedded_epoch = store
        .entries
        .get(&storage_key)
        .and_then(|val| val.get("writeEpoch"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&ep| ep > 0);
    let stored_epoch = match (
        store
            .write_epochs
            .get(&storage_key)
            .copied()
            .filter(|&ep| ep > 0),
        embedded_epoch,
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let embedded_writer = store
        .entries
        .get(&storage_key)
        .and_then(|val| val.get("writerId"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let stored_writer = store
        .writer_ids
        .get(&storage_key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(embedded_writer);

    let has_versioned_record =
        stored_seq.is_some() || stored_epoch.is_some() || stored_writer.is_some();
    let has_stored_record = store.entries.contains_key(&storage_key) || has_versioned_record;
    let has_incoming_baseline = expected_base_writer.is_some()
        || expected_base_epoch.is_some()
        || expected_base_seq.is_some();

    let incoming_writer = layout.writer_id.as_deref();
    let incoming_epoch = layout.write_epoch;
    let incoming_seq = layout.write_sequence;

    let make_stale_details = |reason: &str| {
        serde_json::json!({
            "reason": reason,
            "storageKey": storage_key,
            "existingWriteSequence": stored_seq,
            "incomingWriteSequence": incoming_seq,
            "existingWriterId": stored_writer,
            "incomingWriterId": incoming_writer,
            "existingWriteEpoch": stored_epoch,
            "incomingWriteEpoch": incoming_epoch,
            "expectedBaseWriterId": expected_base_writer.as_deref(),
            "expectedBaseEpoch": expected_base_epoch,
            "expectedBaseSequence": expected_base_seq,
        })
    };

    if has_stored_record {
        let stored_seq_val = stored_seq.unwrap_or(0);
        let stored_epoch_val = stored_epoch.unwrap_or(0);

        // P1-07：已有受追踪写入方或代次水位（含完整 `(writerId, writeEpoch, writeSequence)` 记录）时，
        // 严禁缺少 `writerId` 或 `writeEpoch` 的不完整写入绕过归属/代次校验
        let missing_required_writer = stored_writer.is_some() && incoming_writer.is_none();
        let missing_required_epoch = stored_epoch_val > 0 && incoming_epoch.is_none();
        if missing_required_writer || missing_required_epoch {
            return Err(ipc::AppError::stale_state(
                format!(
                    "拒绝不完整布局写入覆盖已受控记录：键 '{storage_key}' 当前归属 ({stored_writer:?}, epoch={stored_epoch_val}, seq={stored_seq_val})，收到 ({incoming_writer:?}, epoch={incoming_epoch:?}, seq={incoming_seq:?})"
                ),
                None,
                None,
                None,
            )
            .with_sanitized_details(make_stale_details("stale_layout_writer")));
        }

        if stored_writer.as_deref() == incoming_writer {
            // 同一写入方（或均未携带 writerId 保持向后兼容）：要求代次不回退且序号严格递增
            if stored_epoch_val > 0 && !incoming_epoch.is_some_and(|ep| ep >= stored_epoch_val) {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝落盘过期代次布局快照：键 '{storage_key}' 当前代次为 {stored_epoch_val}，收到代次 {incoming_epoch:?}"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(make_stale_details("stale_layout_writer")));
            }
            if stored_seq_val > 0 && !incoming_seq.is_some_and(|seq| seq > stored_seq_val) {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝落盘过期布局快照：键 '{storage_key}' 当前持久化序号为 {stored_seq_val}，收到序号 {incoming_seq:?}"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(make_stale_details("stale_write_sequence")));
            }
        } else {
            // 跨窗口写入方接管：必须携带有效 writerId，且同时满足 writeEpoch 与 writeSequence 严格递增
            let can_takeover = incoming_writer.is_some()
                && incoming_epoch.is_some_and(|ep| ep > stored_epoch_val)
                && incoming_seq.is_some_and(|seq| seq > stored_seq_val);
            if !can_takeover {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝过期窗口写入方覆盖布局快照：键 '{storage_key}' 当前归属 ({stored_writer:?}, epoch={stored_epoch_val}, seq={stored_seq_val})，收到 ({incoming_writer:?}, epoch={incoming_epoch:?}, seq={incoming_seq:?})"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(make_stale_details("stale_layout_writer")));
            }
        }
    }

    // P0-10：磁盘已有版本记录（或写入者显式声明基线）时，强制执行基线版本 CAS 校验，
    // 要求写入者声明的读取基线与磁盘当前实际版本 `(writerId, writeEpoch, writeSequence)` 完全一致，
    // 防止普通 I/O 失败后未重读的旧布局凭借更高 epoch/sequence 覆盖其他窗口已落盘的新布局。
    if has_versioned_record || has_incoming_baseline {
        let base_matches = expected_base_writer.as_deref() == stored_writer.as_deref()
            && expected_base_epoch == stored_epoch
            && expected_base_seq == stored_seq;
        if !base_matches {
            return Err(ipc::AppError::stale_state(
                format!(
                    "拒绝基线版本不匹配的布局写入：键 '{storage_key}' 磁盘当前版本为 ({stored_writer:?}, epoch={stored_epoch:?}, seq={stored_seq:?})，写入者声明基线为 ({expected_base_writer:?}, epoch={expected_base_epoch:?}, seq={expected_base_seq:?})"
                ),
                None,
                None,
                None,
            )
            .with_sanitized_details(make_stale_details("stale_layout_base_version")));
        }
    }

    if let Some(incoming_seq) = layout.write_sequence {
        store
            .write_sequences
            .insert(storage_key.clone(), incoming_seq);
    }
    if let Some(incoming_epoch) = layout.write_epoch {
        store
            .write_epochs
            .insert(storage_key.clone(), incoming_epoch);
    }
    if let Some(ref writer_id) = layout.writer_id {
        store
            .writer_ids
            .insert(storage_key.clone(), writer_id.clone());
    }

    store.version = LAYOUT_STORE_SCHEMA_VERSION;
    store.entries.insert(storage_key, layout_value);

    let serialized = serde_json::to_vec_pretty(&store).map_err(|err| {
        ipc::AppError::serialization_error(format!("Failed to serialize layout store JSON: {err}"))
    })?;
    write_store(&store_path, &serialized)
}

/// 从指定应用数据目录加载 `(window_kind, repo_id)` 对应的布局快照；
/// 仅 `NotFound` 或损坏 JSON 时回退默认布局，其他 I/O 错误直接报错；
/// 单个条目归属不匹配、格式损坏或数值越界时拒绝采用并仅回退当前条目，绝不静默改写归属。
pub fn layout_load_in_dir(
    app_data_dir: &std::path::Path,
    repo_id: Option<String>,
    window_kind: ipc::WindowKind,
) -> Result<ipc::LayoutSnapshot, ipc::AppError> {
    let validated_dir = validate_layout_app_data_dir(app_data_dir)?;
    let normalized_repo_id = normalize_layout_repo_id(repo_id.as_deref());
    let storage_key = layout_storage_key(window_kind, normalized_repo_id.as_deref());

    let _guard = lock_mutex(shared_layout_store_lock());
    let store_path = validated_dir.join(LAYOUT_STORE_FILE_NAME);
    let store = match read_layout_store_file(&store_path)? {
        ReadLayoutStoreOutcome::Loaded(existing) => existing,
        ReadLayoutStoreOutcome::NotFound | ReadLayoutStoreOutcome::CorruptJson => {
            return Ok(default_layout_for(normalized_repo_id, window_kind));
        }
    };

    let Some(raw_entry) = store.entries.get(&storage_key) else {
        return Ok(default_layout_for(normalized_repo_id, window_kind));
    };

    match serde_json::from_value::<ipc::LayoutSnapshot>(raw_entry.clone()) {
        Ok(mut parsed) => {
            if validate_layout_ownership(&parsed, normalized_repo_id.as_deref(), window_kind)
                .is_err()
            {
                return Ok(default_layout_for(normalized_repo_id, window_kind));
            }
            if let Some(seq) = store
                .write_sequences
                .get(&storage_key)
                .copied()
                .filter(|&seq| seq > 0 && parsed.write_sequence.is_none_or(|cur| seq > cur))
            {
                parsed.write_sequence = Some(seq);
            }
            if let Some(epoch) = store
                .write_epochs
                .get(&storage_key)
                .copied()
                .filter(|&epoch| epoch > 0 && parsed.write_epoch.is_none_or(|cur| epoch > cur))
            {
                parsed.write_epoch = Some(epoch);
            }
            if parsed.writer_id.is_none() {
                parsed.writer_id = store
                    .writer_ids
                    .get(&storage_key)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            Ok(sanitize_loaded_layout(
                parsed,
                normalized_repo_id,
                window_kind,
            ))
        }
        Err(_) => Ok(default_layout_for(normalized_repo_id, window_kind)),
    }
}

/// 提前取消与已结束请求 ID 有界记忆表容量上限（FIFO 淘汰，严防长时间运行内存泄漏）
const MAX_BOUNDED_CANCEL_RECORD_IDS: usize = 512;

/// 向有界 FIFO 去重集合插入新标识，超出上限时淘汰最旧记录
fn insert_bounded_id(order: &mut VecDeque<String>, set: &mut HashSet<String>, id: String) {
    if set.contains(&id) {
        return;
    }
    while order.len() >= MAX_BOUNDED_CANCEL_RECORD_IDS {
        if let Some(oldest) = order.pop_front() {
            set.remove(&oldest);
        } else {
            break;
        }
    }
    set.insert(id.clone());
    order.push_back(id);
}

/// 进程级 AI Commit Message 生成运行时配置（供 `ai_generate_commit_message` 命令读取）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiRuntimeConfig {
    pub client_config: crate::ai::client::AiClientConfig,
    pub char_budget: usize,
    pub include_recent_titles: bool,
    pub recent_title_limit: usize,
}

impl Default for AiRuntimeConfig {
    fn default() -> Self {
        Self {
            client_config: crate::ai::client::AiClientConfig::default(),
            char_budget: crate::ai::context::DEFAULT_AI_CONTEXT_CHAR_BUDGET,
            include_recent_titles: false,
            recent_title_limit: crate::ai::context::DEFAULT_RECENT_TITLE_LIMIT,
        }
    }
}

/// 生产路径固定使用的系统钥匙串账户名（严禁调用方传入自定义账户覆盖）
const FIXED_AI_KEYCHAIN_ACCOUNT: &str = "default";

/// 进程级 AI 运行时配置状态（维护单调确认版本号与当前活跃配置对应版本）
#[derive(Debug, Clone, Default)]
struct AiRuntimeConfigState {
    active: Option<AiRuntimeConfig>,
    active_config_version: Option<u64>,
    confirmed_config_version: u64,
}

/// 前端通过 `action_dispatch("ai.config.sync:<json>", null)` 同步 AI 运行时配置的受控载荷
/// （后端强制固定 `keychain_account = "default"` 与 `allow_insecure_remote_http = false`，忽略任意绕过字段）
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiConfigSyncPayload {
    base_url: String,
    model: String,
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    connect_timeout_ms: Option<u64>,
    #[serde(default)]
    idle_timeout_ms: Option<u64>,
    #[serde(default)]
    char_budget: Option<usize>,
    #[serde(default)]
    include_recent_titles: Option<bool>,
    #[serde(default)]
    recent_title_limit: Option<usize>,
}

/// 前端通过 `action_dispatch("ai.secret.set:<json>", null)` 写入系统凭据的受控载荷（不实现 `Debug` 防明文日志泄露）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiSecretSetPayload {
    api_key: String,
    #[serde(default)]
    base_url: Option<String>,
}

/// AI 生成取消结果分类（准确区分活跃取消、提前取消登记与已结束幂等）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiCancelStatus {
    /// 命中在途活跃请求并已触发取消令牌与底层连接中止
    CancelledActive,
    /// 请求尚未注册，已原子登记到有界提前取消表，生成启动前将被立即拦截
    RecordedPreCancel,
    /// 请求已到达终态，幂等忽略且不污染提前取消表
    AlreadyFinished,
}

/// 仓库长操作取消结果分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationCancelStatus {
    /// 命中正在执行的真实操作并已触发底层 `CancellationToken`
    CancelledActive,
    /// 操作尚未开始，已原子登记到有界提前取消表
    RecordedPreCancel,
    /// 操作已到达终态，幂等忽略
    AlreadyFinished,
}

struct ActiveAiSession {
    repo_id: String,
    session_generation: Option<u64>,
    window_label: Option<String>,
    cancel_handle: crate::ai::client::AiCancelHandle,
    context_cancel: crate::env_fix::CancellationToken,
}

/// 进程级 AI 流式生成会话协调器（单把互斥锁原子维护活跃会话、有界提前取消表、有界终态表与仓/会话/窗口归属）
#[derive(Default)]
struct AiSessionCoordinatorState {
    active: HashMap<String, ActiveAiSession>,
    pre_cancelled_order: VecDeque<String>,
    pre_cancelled_set: HashSet<String>,
    finished_order: VecDeque<String>,
    finished_set: HashSet<String>,
}

struct ActiveOperationEntry {
    repo_id: String,
    session_generation: Option<u64>,
    is_sync: bool,
    token: crate::env_fix::CancellationToken,
}

/// 有界提前取消记录键（C-R1-P1-08：绑定 `operation_id`、`repo_id` 与 `session_generation`，防止跨仓/跨会话/跨窗误消费）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PreCancelledOperationKey {
    operation_id: String,
    repo_id: Option<String>,
    session_generation: Option<u64>,
}

/// 有界终态操作记录键（绑定 `operation_id`、`repo_id` 与可选 `session_generation`）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FinishedOperationKey {
    operation_id: String,
    repo_id: String,
    session_generation: Option<u64>,
}

/// 进程级真实写操作取消注册表（绑定 `operation_id -> (repo_id, session_generation, CancellationToken)` 及仓/会话作用域提前取消表）
#[derive(Default)]
struct ActiveOperationRegistryState {
    active: HashMap<String, ActiveOperationEntry>,
    pre_cancelled_order: VecDeque<PreCancelledOperationKey>,
    pre_cancelled_set: HashSet<PreCancelledOperationKey>,
    finished_order: VecDeque<FinishedOperationKey>,
    finished_set: HashSet<FinishedOperationKey>,
}

impl ActiveOperationRegistryState {
    fn insert_pre_cancel(&mut self, key: PreCancelledOperationKey) {
        if self.pre_cancelled_set.contains(&key) {
            return;
        }
        while self.pre_cancelled_order.len() >= MAX_BOUNDED_CANCEL_RECORD_IDS {
            if let Some(oldest) = self.pre_cancelled_order.pop_front() {
                self.pre_cancelled_set.remove(&oldest);
            } else {
                break;
            }
        }
        self.pre_cancelled_set.insert(key.clone());
        self.pre_cancelled_order.push_back(key);
    }

    /// 严格按归属消费提前取消记录：优先 `(op, Some(repo), session_gen)`，其次 `(op, Some(repo), None)`，最后 `(op, None, None)`；
    /// 绝不消费归属其他仓库或其他会话代次的提前取消记录
    fn take_matching_pre_cancel(
        &mut self,
        operation_id: &str,
        repo_id: &str,
        session_generation: Option<u64>,
    ) -> bool {
        let mut candidates = Vec::with_capacity(3);
        if session_generation.is_some() {
            candidates.push(PreCancelledOperationKey {
                operation_id: operation_id.to_string(),
                repo_id: Some(repo_id.to_string()),
                session_generation,
            });
        }
        candidates.push(PreCancelledOperationKey {
            operation_id: operation_id.to_string(),
            repo_id: Some(repo_id.to_string()),
            session_generation: None,
        });
        candidates.push(PreCancelledOperationKey {
            operation_id: operation_id.to_string(),
            repo_id: None,
            session_generation: None,
        });
        for candidate in candidates {
            if self.pre_cancelled_set.remove(&candidate) {
                self.pre_cancelled_order.retain(|item| item != &candidate);
                return true;
            }
        }
        false
    }

    /// 清理指定仓库（及可选会话代次）遗留的提前取消记录，避免关仓后滞留
    fn remove_pre_cancels_for_repo_session(
        &mut self,
        repo_id: &str,
        session_generation: Option<u64>,
    ) {
        self.pre_cancelled_set.retain(|item| {
            let repo_matches = item.repo_id.as_deref() == Some(repo_id);
            let gen_matches = match session_generation {
                Some(gen_id) => item.session_generation == Some(gen_id),
                None => true,
            };
            !(repo_matches && gen_matches)
        });
        self.pre_cancelled_order
            .retain(|item| self.pre_cancelled_set.contains(item));
    }

    #[cfg(test)]
    fn has_pre_cancel_for_op(&self, operation_id: &str) -> bool {
        self.pre_cancelled_set
            .iter()
            .any(|item| item.operation_id == operation_id)
    }

    fn insert_finished(&mut self, key: FinishedOperationKey) {
        if self.finished_set.contains(&key) {
            return;
        }
        while self.finished_order.len() >= MAX_BOUNDED_CANCEL_RECORD_IDS {
            if let Some(oldest) = self.finished_order.pop_front() {
                self.finished_set.remove(&oldest);
            } else {
                break;
            }
        }
        self.finished_set.insert(key.clone());
        self.finished_order.push_back(key);
    }

    fn is_finished_for(
        &self,
        operation_id: &str,
        repo_id: Option<&str>,
        session_generation: Option<u64>,
    ) -> bool {
        self.finished_set.iter().any(|rec| {
            rec.operation_id == operation_id
                && repo_id.is_none_or(|r| rec.repo_id == r)
                && session_generation.is_none_or(|g| {
                    rec.session_generation.is_none() || rec.session_generation == Some(g)
                })
        })
    }

    fn remove_finished_for(
        &mut self,
        operation_id: &str,
        repo_id: &str,
        session_generation: Option<u64>,
    ) {
        self.finished_set.retain(|rec| {
            !(rec.operation_id == operation_id
                && rec.repo_id == repo_id
                && rec.session_generation == session_generation)
        });
        self.finished_order
            .retain(|rec| self.finished_set.contains(rec));
    }
}

/// 获取进程级全局共享 AI 流式会话取消注册表
pub fn shared_ai_session_registry() -> &'static crate::ai::client::AiStreamSessionRegistry {
    static REGISTRY: OnceLock<crate::ai::client::AiStreamSessionRegistry> = OnceLock::new();
    REGISTRY.get_or_init(crate::ai::client::AiStreamSessionRegistry::new)
}

fn shared_ai_session_coordinator() -> &'static StdMutex<AiSessionCoordinatorState> {
    static COORD: OnceLock<StdMutex<AiSessionCoordinatorState>> = OnceLock::new();
    COORD.get_or_init(|| StdMutex::new(AiSessionCoordinatorState::default()))
}

fn shared_active_operation_registry() -> &'static StdMutex<ActiveOperationRegistryState> {
    static OPS: OnceLock<StdMutex<ActiveOperationRegistryState>> = OnceLock::new();
    OPS.get_or_init(|| StdMutex::new(ActiveOperationRegistryState::default()))
}

fn shared_ai_runtime_config_lock() -> &'static StdMutex<AiRuntimeConfigState> {
    static CONFIG: OnceLock<StdMutex<AiRuntimeConfigState>> = OnceLock::new();
    CONFIG.get_or_init(|| StdMutex::new(AiRuntimeConfigState::default()))
}

fn shared_tauri_app_handle_lock() -> &'static StdMutex<Option<tauri::AppHandle>> {
    static HANDLE: OnceLock<StdMutex<Option<tauri::AppHandle>>> = OnceLock::new();
    HANDLE.get_or_init(|| StdMutex::new(None))
}

fn register_shared_tauri_app_handle(app: tauri::AppHandle) {
    let mut guard = lock_mutex(shared_tauri_app_handle_lock());
    *guard = Some(app);
}

/// 读取当前进程级 AI 运行时配置快照（兼容只读视图；未显式配置时返回默认值，生产生成严禁使用此回退）
pub fn get_ai_runtime_config() -> AiRuntimeConfig {
    lock_mutex(shared_ai_runtime_config_lock())
        .active
        .clone()
        .unwrap_or_default()
}

/// 读取当前已显式配置的生产 AI 运行时配置（未配置时明确返回 `None`）
pub fn get_configured_ai_runtime_config() -> Option<AiRuntimeConfig> {
    lock_mutex(shared_ai_runtime_config_lock()).active.clone()
}

/// 读取当前已确认的单调 AI 配置同步版本号
pub fn get_confirmed_ai_config_version() -> u64 {
    lock_mutex(shared_ai_runtime_config_lock()).confirmed_config_version
}

/// 读取当前处于活跃状态的 AI 配置对应确认版本号（未配置时返回 `None`）
pub fn get_active_ai_config_version() -> Option<u64> {
    lock_mutex(shared_ai_runtime_config_lock()).active_config_version
}

/// 原子读取当前单调确认水位与活跃配置版本号（避免分次加锁观察到不一致快照）
fn get_ai_config_watermarks() -> (u64, Option<u64>) {
    let guard = lock_mutex(shared_ai_runtime_config_lock());
    (guard.confirmed_config_version, guard.active_config_version)
}

/// 构造 `ai.config.sync` / `ai.config.clear` 成功后的后端权威水位响应载荷（P0-07）
fn build_ai_config_watermark_response(
    confirmed_config_version: u64,
    active_config_version: Option<u64>,
) -> serde_json::Value {
    serde_json::json!({
        "confirmedConfigVersion": confirmed_config_version,
        "activeConfigVersion": active_config_version,
    })
}

/// 从 `ai.config.clear` / `ai.config.sync` JSON 对象解析可选 CAS 基线版本 `expectedBaseConfigVersion`（非负整数 >= 0）
fn parse_optional_expected_base_config_version(
    obj: &serde_json::Map<String, serde_json::Value>,
    action_name: &str,
    cur_watermark: u64,
    cur_active_version: Option<u64>,
) -> Result<Option<u64>, ipc::AppError> {
    match obj.get("expectedBaseConfigVersion") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(base_val) => {
            let Some(base_ver) = base_val.as_u64() else {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(format!(
                        "{action_name} expectedBaseConfigVersion must be a non-negative integer (>= 0)"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_expected_base_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                ));
            };
            Ok(Some(base_ver))
        }
    }
}

/// 构造统一的 AI 配置版本冲突 `StaleState` 错误，暴露后端权威水位与活跃配置版本供多窗口感知（P0-07）
fn build_stale_ai_config_error(
    message: String,
    conflict_kind: &str,
    cur_watermark: u64,
    cur_active_version: Option<u64>,
    incoming_version: serde_json::Value,
    expected_base_version: Option<u64>,
) -> ipc::AppError {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_string(),
        serde_json::json!("stale_config_version"),
    );
    details.insert("conflictKind".to_string(), serde_json::json!(conflict_kind));
    details.insert(
        "latestConfigVersion".to_string(),
        serde_json::json!(cur_watermark),
    );
    details.insert(
        "confirmedConfigVersion".to_string(),
        serde_json::json!(cur_watermark),
    );
    details.insert(
        "activeConfigVersion".to_string(),
        serde_json::json!(cur_active_version),
    );
    details.insert("incomingConfigVersion".to_string(), incoming_version);
    if let Some(expected_base) = expected_base_version {
        details.insert(
            "expectedBaseConfigVersion".to_string(),
            serde_json::json!(expected_base),
        );
    }
    ipc::AppError::stale_state(message, None, None, None)
        .with_sanitized_details(serde_json::Value::Object(details))
}

/// 查询当前进程是否已显式配置有效 AI 运行时设置
pub fn is_ai_runtime_configured() -> bool {
    lock_mutex(shared_ai_runtime_config_lock()).active.is_some()
}

/// 更新进程级 AI 运行时配置（写入前严格校验端点、模型名、超时与字符预算，强制固定安全策略并推进确认版本）
pub fn set_ai_runtime_config(mut config: AiRuntimeConfig) -> Result<(), ipc::AppError> {
    config.client_config.keychain_account = FIXED_AI_KEYCHAIN_ACCOUNT.to_string();
    config.client_config.allow_insecure_remote_http = false;
    config.client_config.validate()?;
    if config.char_budget == 0 {
        return Err(ipc::AppError::invalid_input(
            "AI context char_budget must be greater than 0",
        ));
    }
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    let next_ver = guard.confirmed_config_version.saturating_add(1).max(1);
    guard.active = Some(config);
    guard.active_config_version = Some(next_ver);
    guard.confirmed_config_version = next_ver;
    Ok(())
}

/// 兼容旧签名的运行时配置更新入口（10E P0-04：绝不信任调用方声明的 `api_key_configured` 标志）
pub fn set_ai_runtime_config_with_credential_state(
    config: AiRuntimeConfig,
    _api_key_configured: Option<bool>,
) -> Result<(), ipc::AppError> {
    set_ai_runtime_config(config)
}

/// 清除当前进程级 AI 运行时配置，恢复到严格的未配置状态；
/// P0-07：保留 `confirmed_config_version` 单调水位（绝不重置为 0），防止清除后旧版本配置复活。
pub fn clear_ai_runtime_config() {
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    guard.active = None;
    guard.active_config_version = None;
}

#[cfg(test)]
fn reset_ai_runtime_config_state_for_test() {
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    guard.active = None;
    guard.active_config_version = None;
    guard.confirmed_config_version = 0;
}

/// 按版本与可选 CAS 基线校验清除进程级 AI 运行时配置（P0-07）：
/// - 仅当无活跃配置且水位为 0 时允许无版本幂等清除（若显式携带 `expectedBaseConfigVersion` 则必须为 0）；
/// - 一旦存在版本水位（`confirmed_config_version > 0`）或活跃配置，清除必须提供严格大于当前水位的正整数 `configVersion > confirmed_config_version`（同版本 `==` 一律拒绝），
///   且若携带可选 `expectedBaseConfigVersion` 必须严格等于当前水位，否则返回 `StaleState` 并绝不清除已有 `active`；
/// - 合法清除时清空 `active`、将单调水位推进至 `incoming_version`，并返回最新后端权威水位 JSON。
pub fn clear_ai_runtime_config_versioned_with_status(
    raw_json: Option<&str>,
) -> Result<serde_json::Value, ipc::AppError> {
    enum ParsedClearVersion {
        OmittedOrNull,
        Positive(u64),
        Zero,
    }

    let mut state = lock_mutex(shared_ai_runtime_config_lock());
    let cur_watermark = state.confirmed_config_version;
    let cur_active_version = state.active_config_version;
    let has_active = state.active.is_some();

    let (parsed_version, expected_base_version) = match raw_json {
        None => (ParsedClearVersion::OmittedOrNull, None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input("ai.config.clear JSON payload must not be empty")
                        .with_sanitized_details(serde_json::json!({
                            "reason": "invalid_config_version",
                        })),
                    cur_watermark,
                    cur_active_version,
                ));
            }
            let raw_val: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
                attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(format!(
                        "Invalid ai.config.clear JSON payload: {}",
                        ipc::sanitize_diagnostic(&err.to_string())
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                )
            })?;
            let Some(obj) = raw_val.as_object() else {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(
                        "Invalid ai.config.clear JSON payload: expected JSON object",
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                ));
            };
            let expected_base = parse_optional_expected_base_config_version(
                obj,
                "ai.config.clear",
                cur_watermark,
                cur_active_version,
            )?;
            let parsed_ver = match obj.get("configVersion") {
                None | Some(serde_json::Value::Null) => ParsedClearVersion::OmittedOrNull,
                Some(ver_val) => {
                    let Some(ver) = ver_val.as_u64() else {
                        return Err(attach_confirmed_config_version_to_error(
                            ipc::AppError::invalid_input(
                                "ai.config.clear configVersion must be a positive integer (>= 1)",
                            )
                            .with_sanitized_details(
                                serde_json::json!({
                                    "reason": "invalid_config_version",
                                }),
                            ),
                            cur_watermark,
                            cur_active_version,
                        ));
                    };
                    if ver == 0 {
                        ParsedClearVersion::Zero
                    } else {
                        ParsedClearVersion::Positive(ver)
                    }
                }
            };
            (parsed_ver, expected_base)
        }
    };

    match parsed_version {
        ParsedClearVersion::OmittedOrNull => {
            if cur_watermark == 0 && !has_active {
                if let Some(expected_base) = expected_base_version.filter(|&b| b != 0) {
                    return Err(build_stale_ai_config_error(
                        format!(
                            "拒绝基线不匹配的 AI 配置清除：期望基线版本为 {expected_base}，当前已确认版本水位为 0"
                        ),
                        "base_version_mismatch",
                        0,
                        None,
                        serde_json::Value::Null,
                        Some(expected_base),
                    ));
                }
                return Ok(build_ai_config_watermark_response(0, None));
            }
            let conflict_kind = if expected_base_version.is_some_and(|base| base != cur_watermark) {
                "base_version_mismatch"
            } else {
                "version_not_greater_than_watermark"
            };
            Err(build_stale_ai_config_error(
                format!(
                    "拒绝缺少有效 configVersion 的 AI 配置清除：当前已确认版本水位为 {cur_watermark}"
                ),
                conflict_kind,
                cur_watermark,
                cur_active_version,
                serde_json::Value::Null,
                expected_base_version,
            ))
        }
        ParsedClearVersion::Zero => {
            if cur_watermark > 0 || has_active {
                let conflict_kind =
                    if expected_base_version.is_some_and(|base| base != cur_watermark) {
                        "base_version_mismatch"
                    } else {
                        "version_not_greater_than_watermark"
                    };
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝过期 AI 配置清除：收到 configVersion=0，当前已确认版本水位为 {cur_watermark}"
                    ),
                    conflict_kind,
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(0),
                    expected_base_version,
                ));
            }
            Err(attach_confirmed_config_version_to_error(
                ipc::AppError::invalid_input(
                    "ai.config.clear configVersion must be a positive integer (>= 1)",
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "invalid_config_version",
                })),
                0,
                None,
            ))
        }
        ParsedClearVersion::Positive(ver) => {
            if let Some(expected_base) = expected_base_version.filter(|&b| b != cur_watermark) {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝基线过期的 AI 配置清除：期望基线版本为 {expected_base}，当前已确认版本水位为 {cur_watermark}"
                    ),
                    "base_version_mismatch",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    Some(expected_base),
                ));
            }
            // P0-07：严格要求 ver > cur_watermark，杜绝双窗口同版本（ver == cur_watermark）迟到 clear 清除另一窗口的新 active 配置
            if ver <= cur_watermark {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝过期或同版本 AI 配置清除：收到 configVersion={ver}，必须严格大于当前已确认版本水位 {cur_watermark}"
                    ),
                    "version_not_greater_than_watermark",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    expected_base_version,
                ));
            }
            state.active = None;
            state.active_config_version = None;
            state.confirmed_config_version = ver;
            Ok(build_ai_config_watermark_response(ver, None))
        }
    }
}

/// 按版本校验清除进程级 AI 运行时配置（保留无返回值签名供既有调用方复用）
pub fn clear_ai_runtime_config_versioned(raw_json: Option<&str>) -> Result<(), ipc::AppError> {
    clear_ai_runtime_config_versioned_with_status(raw_json).map(|_| ())
}

/// 将当前单调 `confirmedConfigVersion` 与 `activeConfigVersion` 合并写入错误 `details`，供前端重载/多窗口同步权威水位
fn attach_confirmed_config_version_to_error(
    mut err: ipc::AppError,
    confirmed_version: u64,
    active_version: Option<u64>,
) -> ipc::AppError {
    match err.details.as_mut() {
        Some(serde_json::Value::Object(map)) => {
            map.insert(
                "confirmedConfigVersion".to_string(),
                serde_json::json!(confirmed_version),
            );
            map.insert(
                "activeConfigVersion".to_string(),
                serde_json::json!(active_version),
            );
        }
        Some(other) => {
            let previous = other.clone();
            err.details = Some(serde_json::json!({
                "detail": previous,
                "confirmedConfigVersion": confirmed_version,
                "activeConfigVersion": active_version,
            }));
        }
        None => {
            err.details = Some(serde_json::json!({
                "confirmedConfigVersion": confirmed_version,
                "activeConfigVersion": active_version,
            }));
        }
    }
    err
}

/// 通过指定 `KeychainManager` 执行 `ai.secret.set:<json>` 写入系统凭据与规范化端点绑定元数据（固定 `KEYCHAIN_SERVICE` 与 `"default"` 账户，错误零明文）：
/// - 若请求携带合法 `baseUrl` 则优先校验并绑定其规范化端点指纹；
/// - 否则若进程已存在确认的 `active` 配置则绑定该 `active.base_url`；
/// - 两者均缺失时绝不盲目绑定默认端点（`https://api.openai.com/v1`）。
pub fn handle_ai_secret_set_with_keychain(
    raw_json: &str,
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<(), ipc::AppError> {
    let payload_str = raw_json.trim();
    if payload_str.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "ai.secret.set requires a non-empty JSON payload",
        ));
    }
    let parsed: AiSecretSetPayload = serde_json::from_str(payload_str).map_err(|_| {
        // 严禁把原始 JSON 解析错误或输入片段暴露在诊断消息中，防止泄露明文密钥
        ipc::AppError::invalid_input(
            "Invalid ai.secret.set JSON payload: expected {\"apiKey\":\"...\"}",
        )
    })?;

    let target_base_url: Option<String> = match parsed.base_url.as_deref() {
        Some(raw_url) => {
            let trimmed_url = raw_url.trim();
            if trimmed_url.is_empty() {
                return Err(ipc::AppError::invalid_input(
                    "ai.secret.set baseUrl must not be empty when specified",
                ));
            }
            let _ = crate::ai::client::normalize_endpoint_fingerprint(trimmed_url)?;
            Some(trimmed_url.to_string())
        }
        None => get_configured_ai_runtime_config().map(|cfg| cfg.client_config.base_url),
    };

    let secret = crate::ai::keychain::SecretString::new(parsed.api_key);
    match target_base_url {
        Some(ref base_url) => {
            let _ =
                keychain.set_api_key_for_endpoint(FIXED_AI_KEYCHAIN_ACCOUNT, secret, base_url)?;
            Ok(())
        }
        None => {
            keychain.set_api_key_with_endpoint_fingerprint(FIXED_AI_KEYCHAIN_ACCOUNT, secret, None)
        }
    }
}

/// 通过指定 `KeychainManager` 执行 `ai.secret.clear` 清除固定 `"default"` 账户凭据并令缓存失效（幂等）
pub fn handle_ai_secret_clear_with_keychain(
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<(), ipc::AppError> {
    keychain.clear_api_key(FIXED_AI_KEYCHAIN_ACCOUNT)?;
    keychain.invalidate_cache(Some(FIXED_AI_KEYCHAIN_ACCOUNT));
    Ok(())
}

/// 通过指定 `KeychainManager` 执行 `ai.secret.status` 查询固定 `"default"` 账户非敏感元数据状态（R2-NEW-P0-01 / R2-NEW-P1-01 / P0-07）：
/// - 严格走 `keychain.secret_metadata` 非敏感元数据查询，启动与打开设置页 0 次调用底层系统钥匙串 `get_secret()`；
/// - 已配置与未配置均返回明确包含布尔 `configured`、单调水位 `confirmedConfigVersion`、活跃配置版本 `activeConfigVersion`、
///   绑定端点指纹及 `endpointBindingRequired` 指示的对象；
/// - 仅在元数据存储读取异常时返回 `Err(AppError)` 并附带 `details.confirmedConfigVersion` 与 `details.activeConfigVersion`。
pub fn handle_ai_secret_status_with_keychain(
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<serde_json::Value, ipc::AppError> {
    let (confirmed_version, active_version) = get_ai_config_watermarks();
    match keychain.secret_metadata(FIXED_AI_KEYCHAIN_ACCOUNT) {
        Ok(meta) => {
            let has_bound_endpoint = meta.bound_endpoint_fingerprint.is_some();
            let endpoint_binding_required = meta.configured && !has_bound_endpoint;
            Ok(serde_json::json!({
                "configured": meta.configured,
                "confirmedConfigVersion": confirmed_version,
                "activeConfigVersion": active_version,
                "boundEndpointFingerprint": meta.bound_endpoint_fingerprint,
                "hasBoundEndpoint": has_bound_endpoint,
                "endpointBindingRequired": endpoint_binding_required,
                "details": {
                    "account": FIXED_AI_KEYCHAIN_ACCOUNT,
                    "confirmedConfigVersion": confirmed_version,
                    "activeConfigVersion": active_version,
                    "boundEndpointFingerprint": meta.bound_endpoint_fingerprint,
                    "hasBoundEndpoint": has_bound_endpoint,
                    "endpointBindingRequired": endpoint_binding_required,
                },
            }))
        }
        Err(err) => Err(attach_confirmed_config_version_to_error(
            err,
            confirmed_version,
            active_version,
        )),
    }
}

/// 按单调 `configVersion` 与可选 CAS 基线 `expectedBaseConfigVersion` 同步生产 AI 运行时配置并返回权威水位（10E P0-04 / 10I P0-07）：
/// - 强制固定 `keychain_account = "default"`、`allow_insecure_remote_http = false`，忽略调用方绕过字段；
/// - 严格要求正整数 `configVersion >= 1` 且严格大于当前水位（若携带 `expectedBaseConfigVersion` 则额外要求等于当前水位）；
/// - 所有 JSON 解析、版本/CAS 校验与 URL/模型/预算校验均在修改 `active` 之前完成，畸形或校验失败载荷绝不清空或篡改已有 `active`。
pub fn sync_ai_runtime_config_json_with_status(
    raw_json: &str,
) -> Result<serde_json::Value, ipc::AppError> {
    let payload_str = raw_json.trim();
    let mut state = lock_mutex(shared_ai_runtime_config_lock());
    let cur_watermark = state.confirmed_config_version;
    let cur_active_version = state.active_config_version;

    if payload_str.is_empty() {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(
                "ai.config.sync requires a non-empty JSON configuration payload",
            ),
            cur_watermark,
            cur_active_version,
        ));
    }

    let raw_value: serde_json::Value = serde_json::from_str(payload_str).map_err(|err| {
        attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(format!(
                "Invalid ai.config.sync JSON payload: {}",
                ipc::sanitize_diagnostic(&err.to_string())
            )),
            cur_watermark,
            cur_active_version,
        )
    })?;

    let Some(obj) = raw_value.as_object() else {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(
                "Invalid ai.config.sync JSON payload: expected JSON object",
            ),
            cur_watermark,
            cur_active_version,
        ));
    };

    let expected_base_version = parse_optional_expected_base_config_version(
        obj,
        "ai.config.sync",
        cur_watermark,
        cur_active_version,
    )?;

    let incoming_version: u64 = match obj.get("configVersion") {
        None | Some(serde_json::Value::Null) => {
            if cur_watermark > 0 {
                let conflict_kind =
                    if expected_base_version.is_some_and(|base| base != cur_watermark) {
                        "base_version_mismatch"
                    } else {
                        "version_not_greater_than_watermark"
                    };
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝缺少有效 configVersion 的 AI 配置同步：当前已确认版本为 {cur_watermark}"
                    ),
                    conflict_kind,
                    cur_watermark,
                    cur_active_version,
                    serde_json::Value::Null,
                    expected_base_version,
                ));
            }
            return Err(attach_confirmed_config_version_to_error(
                ipc::AppError::invalid_input(
                    "ai.config.sync requires a positive integer configVersion (>= 1)",
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "invalid_config_version",
                })),
                0,
                cur_active_version,
            ));
        }
        Some(ver_val) => {
            let Some(ver) = ver_val.as_u64() else {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(
                        "ai.config.sync configVersion must be a positive integer (>= 1)",
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                ));
            };
            if ver == 0 {
                if cur_watermark > 0 {
                    let conflict_kind =
                        if expected_base_version.is_some_and(|base| base != cur_watermark) {
                            "base_version_mismatch"
                        } else {
                            "version_not_greater_than_watermark"
                        };
                    return Err(build_stale_ai_config_error(
                        format!(
                            "拒绝过期 AI 配置同步：收到 configVersion=0，当前已确认版本为 {cur_watermark}"
                        ),
                        conflict_kind,
                        cur_watermark,
                        cur_active_version,
                        serde_json::json!(0),
                        expected_base_version,
                    ));
                }
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(
                        "ai.config.sync configVersion must be a positive integer (>= 1)",
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    0,
                    cur_active_version,
                ));
            }
            if let Some(expected_base) = expected_base_version.filter(|&b| b != cur_watermark) {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝基线过期的 AI 配置同步：期望基线版本为 {expected_base}，当前已确认版本水位为 {cur_watermark}"
                    ),
                    "base_version_mismatch",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    Some(expected_base),
                ));
            }
            if ver <= cur_watermark {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝过期 AI 配置同步：收到 configVersion={ver}，当前已确认版本为 {cur_watermark}"
                    ),
                    "version_not_greater_than_watermark",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    expected_base_version,
                ));
            }
            ver
        }
    };

    let parsed: AiConfigSyncPayload = serde_json::from_value(raw_value).map_err(|err| {
        attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(format!(
                "Invalid ai.config.sync JSON payload: {}",
                ipc::sanitize_diagnostic(&err.to_string())
            )),
            cur_watermark,
            cur_active_version,
        )
    })?;
    if parsed.base_url.trim().is_empty() {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input("ai.config.sync requires a non-empty baseUrl"),
            cur_watermark,
            cur_active_version,
        ));
    }
    if parsed.model.trim().is_empty() {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input("ai.config.sync requires a non-empty model"),
            cur_watermark,
            cur_active_version,
        ));
    }

    let defaults = AiRuntimeConfig::default();
    let runtime_cfg = AiRuntimeConfig {
        client_config: crate::ai::client::AiClientConfig {
            base_url: parsed.base_url.trim().to_string(),
            model: parsed.model.trim().to_string(),
            system_prompt: parsed
                .system_prompt
                .unwrap_or(defaults.client_config.system_prompt),
            connect_timeout_ms: parsed
                .connect_timeout_ms
                .unwrap_or(defaults.client_config.connect_timeout_ms),
            idle_timeout_ms: parsed
                .idle_timeout_ms
                .unwrap_or(defaults.client_config.idle_timeout_ms),
            keychain_account: FIXED_AI_KEYCHAIN_ACCOUNT.to_string(),
            allow_insecure_remote_http: false,
        },
        char_budget: parsed.char_budget.unwrap_or(defaults.char_budget),
        include_recent_titles: parsed
            .include_recent_titles
            .unwrap_or(defaults.include_recent_titles),
        recent_title_limit: parsed
            .recent_title_limit
            .unwrap_or(defaults.recent_title_limit),
    };
    runtime_cfg.client_config.validate().map_err(|err| {
        attach_confirmed_config_version_to_error(err, cur_watermark, cur_active_version)
    })?;
    if runtime_cfg.char_budget == 0 {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input("AI context char_budget must be greater than 0"),
            cur_watermark,
            cur_active_version,
        ));
    }

    // 仅在全部 JSON 解析、版本/CAS 校验与 URL/模型/预算校验全部通过后原子更新活跃配置与单调水位
    state.active = Some(runtime_cfg);
    state.active_config_version = Some(incoming_version);
    state.confirmed_config_version = incoming_version;
    Ok(build_ai_config_watermark_response(
        incoming_version,
        Some(incoming_version),
    ))
}

/// 按单调 `configVersion` 同步生产 AI 运行时配置（保留无返回值签名供既有调用方复用）
pub fn sync_ai_runtime_config_json(raw_json: &str) -> Result<(), ipc::AppError> {
    sync_ai_runtime_config_json_with_status(raw_json).map(|_| ())
}

/// 严格解析并校验生产 AI 运行时配置、请求配置版本/端点身份绑定与密钥端点绑定硬护栏（P0-07 / R2-NEW-P0-01 / R2-NEW-P1-01）：
/// - 绝不回退默认第三方端点，绝不信任调用方伪造凭据标记；
/// - 要求请求携带正整数 `config_version` 与当前进程级 `active` 确认版本完全一致，且可选 `expected_base_url`/`expected_model` 与 `active` 一致；
/// - 通过非敏感元数据确认密钥已配置并强制校验端点绑定一致性（均 0 次调用底层 `get_secret()`），杜绝私有密钥外发默认端点。
fn resolve_production_ai_runtime_config(
    request: &ipc::AiGenerateCommitRequest,
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<AiRuntimeConfig, ipc::AppError> {
    let operation_id = Some(request.operation_id.as_str());
    let (configured_opt, active_version, confirmed_version) = {
        let state = lock_mutex(shared_ai_runtime_config_lock());
        (
            state.active.clone(),
            state.active_config_version,
            state.confirmed_config_version,
        )
    };

    let Some(mut config) = configured_opt else {
        let mut err = ipc::AppError::invalid_input(
            "AI commit message generation is not configured; configure provider baseUrl, model, and API key in Settings before generating",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_not_configured",
            "confirmedConfigVersion": confirmed_version,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    };

    // P0-07：强校验请求绑定的 config_version 必须为正整数且与当前进程级 active 版本完全一致
    let Some(req_config_version) = request.config_version.filter(|&v| v > 0) else {
        let mut err = ipc::AppError::invalid_input(
            "AI commit generation requires a positive configVersion matching the confirmed runtime configuration",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_config_version_required",
            "confirmedConfigVersion": confirmed_version,
            "activeConfigVersion": active_version,
            "requestedConfigVersion": request.config_version,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    };

    if active_version != Some(req_config_version) {
        return Err(ipc::AppError::stale_state(
            format!(
                "Stale AI configuration version for generation: requested configVersion={req_config_version}, active configVersion={active_version:?} (confirmed watermark={confirmed_version})"
            ),
            operation_id.map(ToString::to_string),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_config_version_mismatch",
            "requestedConfigVersion": req_config_version,
            "activeConfigVersion": active_version,
            "confirmedConfigVersion": confirmed_version,
        })));
    }

    config.client_config.keychain_account = FIXED_AI_KEYCHAIN_ACCOUNT.to_string();
    config.client_config.allow_insecure_remote_http = false;
    config.client_config.validate()?;
    if config.char_budget == 0 {
        let mut err = ipc::AppError::invalid_input("AI context char_budget must be greater than 0");
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    }

    // P0-07：若请求绑定了预期端点，规范化指纹必须与当前进程级 active 端点完全一致
    if let Some(ref raw_expected_url) = request.expected_base_url {
        let trimmed_expected = raw_expected_url.trim();
        if trimmed_expected.is_empty() {
            let mut err = ipc::AppError::invalid_input(
                "AI commit generation expectedBaseUrl must not be empty when specified",
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_endpoint_invalid",
                "confirmedConfigVersion": confirmed_version,
            }));
            err.operation_id = operation_id.map(ToString::to_string);
            return Err(err);
        }
        let expected_fp = crate::ai::client::normalize_endpoint_fingerprint(trimmed_expected)
            .map_err(|mut err| {
                err.operation_id = operation_id.map(ToString::to_string);
                attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
            })?;
        let active_fp =
            crate::ai::client::normalize_endpoint_fingerprint(&config.client_config.base_url)
                .map_err(|mut err| {
                    err.operation_id = operation_id.map(ToString::to_string);
                    attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
                })?;
        if expected_fp != active_fp {
            return Err(ipc::AppError::stale_state(
                "AI generation target endpoint does not match the active runtime configuration",
                operation_id.map(ToString::to_string),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_endpoint_mismatch",
                "expectedEndpointFingerprint": expected_fp,
                "activeEndpointFingerprint": active_fp,
                "confirmedConfigVersion": confirmed_version,
            })));
        }
    }

    // P0-07：若请求绑定了预期模型，必须与当前进程级 active 模型完全一致
    if let Some(ref raw_expected_model) = request.expected_model {
        let trimmed_expected_model = raw_expected_model.trim();
        if trimmed_expected_model.is_empty() {
            let mut err = ipc::AppError::invalid_input(
                "AI commit generation expectedModel must not be empty when specified",
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_model_invalid",
                "confirmedConfigVersion": confirmed_version,
            }));
            err.operation_id = operation_id.map(ToString::to_string);
            return Err(err);
        }
        if trimmed_expected_model != config.client_config.model.trim() {
            return Err(ipc::AppError::stale_state(
                "AI generation target model does not match the active runtime configuration",
                operation_id.map(ToString::to_string),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_model_mismatch",
                "expectedModel": trimmed_expected_model,
                "activeModel": config.client_config.model.trim(),
                "confirmedConfigVersion": confirmed_version,
            })));
        }
    }

    // R2-NEW-P1-01：先经非敏感元数据核对密钥已配置（0 次调用底层系统钥匙串 get_secret）
    let credentials_ready = keychain
        .has_secret_configured(FIXED_AI_KEYCHAIN_ACCOUNT)
        .map_err(|mut err| {
            err.operation_id = operation_id.map(ToString::to_string);
            attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
        })?;
    if !credentials_ready {
        let mut err = ipc::AppError::auth_failed(
            "AI API credentials are not configured; save a valid API key in Settings before generating",
            Some("category=NotFound".to_string()),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_credentials_not_configured",
            "category": "NotFound",
            "account": FIXED_AI_KEYCHAIN_ACCOUNT,
            "confirmedConfigVersion": confirmed_version,
            "activeConfigVersion": active_version,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    }

    // R2-NEW-P0-01：后端端点绑定硬护栏（0 次 get_secret）：
    // 强制要求存在有效且与当前生成目标端点一致的绑定；未绑定凭据返回 ai_endpoint_binding_missing，端点不匹配返回 ai_endpoint_binding_mismatch
    keychain
        .verify_endpoint_binding(
            FIXED_AI_KEYCHAIN_ACCOUNT,
            &config.client_config.base_url,
            false,
        )
        .map_err(|mut err| {
            err.operation_id = operation_id.map(ToString::to_string);
            attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
        })?;

    Ok(config)
}

/// 原子注册 AI 生成会话（可选绑定仓库打开会话代次）或消费已先到达的提前取消标记（P0-05 & P1-16 & R1-P1-11）
fn register_ai_session_or_consume_pre_cancel_for_session(
    request_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
    window_label: Option<String>,
) -> Result<
    Option<(
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )>,
    ipc::AppError,
> {
    let key = request_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "AI commit generation requires a non-empty request_id",
        ));
    }

    let mut guard = lock_mutex(shared_ai_session_coordinator());
    let state = &mut *guard;
    if state.pre_cancelled_set.remove(key) {
        state.pre_cancelled_order.retain(|item| item != key);
        insert_bounded_id(
            &mut state.finished_order,
            &mut state.finished_set,
            key.to_string(),
        );
        return Ok(None);
    }
    if state.active.contains_key(key) {
        return Err(ipc::AppError::invalid_input(format!(
            "AI generation session '{key}' is already active"
        )));
    }

    let cancel_handle = crate::ai::client::AiCancelHandle::new();
    let context_cancel = crate::env_fix::CancellationToken::new();
    shared_ai_session_registry().register(key.to_string(), cancel_handle.clone())?;

    if state.finished_set.remove(key) {
        state.finished_order.retain(|item| item != key);
    }
    state.active.insert(
        key.to_string(),
        ActiveAiSession {
            repo_id: repo_id.to_string(),
            session_generation,
            window_label,
            cancel_handle: cancel_handle.clone(),
            context_cancel: context_cancel.clone(),
        },
    );
    Ok(Some((cancel_handle, context_cancel)))
}

/// 原子注册 AI 生成会话或消费已先到达的提前取消标记（兼容无会话代次调用）
#[allow(dead_code)]
fn register_ai_session_or_consume_pre_cancel(
    request_id: &str,
    repo_id: &str,
    window_label: Option<String>,
) -> Result<
    Option<(
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )>,
    ipc::AppError,
> {
    register_ai_session_or_consume_pre_cancel_for_session(request_id, repo_id, None, window_label)
}

fn finish_ai_session(request_id: &str) {
    let key = request_id.trim();
    let _ = shared_ai_session_registry().remove(key);
    let mut guard = lock_mutex(shared_ai_session_coordinator());
    let state = &mut *guard;
    state.active.remove(key);
    if !key.is_empty() {
        insert_bounded_id(
            &mut state.finished_order,
            &mut state.finished_set,
            key.to_string(),
        );
    }
}

/// 取消指定 `request_id` 的 AI 生成请求并返回精确取消状态（支持首帧前提前取消且绝不误报）
pub fn cancel_ai_generation_with_status(request_id: &str) -> Result<AiCancelStatus, ipc::AppError> {
    let key = request_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "AI cancellation requires a non-empty request_id",
        ));
    }

    let active_handles = {
        let mut guard = lock_mutex(shared_ai_session_coordinator());
        let state = &mut *guard;
        if let Some(session) = state.active.get(key) {
            Some((
                session.cancel_handle.clone(),
                session.context_cancel.clone(),
            ))
        } else if shared_ai_session_registry().cancel(key)
            || (key != request_id && shared_ai_session_registry().cancel(request_id))
        {
            return Ok(AiCancelStatus::CancelledActive);
        } else if state.finished_set.contains(key) {
            return Ok(AiCancelStatus::AlreadyFinished);
        } else {
            insert_bounded_id(
                &mut state.pre_cancelled_order,
                &mut state.pre_cancelled_set,
                key.to_string(),
            );
            return Ok(AiCancelStatus::RecordedPreCancel);
        }
    };

    if let Some((cancel_handle, context_cancel)) = active_handles {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(key);
        return Ok(AiCancelStatus::CancelledActive);
    }
    Ok(AiCancelStatus::AlreadyFinished)
}

/// 向底层确认取消活跃中的 AI 生成请求（10E P0-06）：
/// - 目标请求不存在（既不在活跃会话表也不在流式注册表）时返回 `StaleState` + `details.reason = "ai_request_not_found"`；
/// - 底层状态机已被完成/失败终态抢先占有时返回 `StaleState` + `details.reason = "ai_request_already_terminal"`；
/// - 仅在底层确已成功触发取消时返回 `Ok(())`。
pub fn cancel_active_ai_generation_confirmed(request_id: &str) -> Result<(), ipc::AppError> {
    let key = request_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "AI cancellation requires a non-empty request_id",
        ));
    }

    let active_handles = {
        let guard = lock_mutex(shared_ai_session_coordinator());
        guard.active.get(key).map(|session| {
            (
                session.cancel_handle.clone(),
                session.context_cancel.clone(),
            )
        })
    };

    if let Some((cancel_handle, context_cancel)) = active_handles {
        context_cancel.cancel();
        let cancel_won = cancel_handle.try_cancel();
        let _ = shared_ai_session_registry().cancel(key);
        if cancel_won {
            return Ok(());
        }
        return Err(ipc::AppError::stale_state(
            format!(
                "AI generation request '{key}' already reached terminal state and could not be cancelled"
            ),
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_request_already_terminal",
            "requestId": key,
        })));
    }

    let registry_outcome = shared_ai_session_registry().try_cancel(key).or_else(|| {
        if key != request_id {
            shared_ai_session_registry().try_cancel(request_id)
        } else {
            None
        }
    });
    match registry_outcome {
        Some(true) => return Ok(()),
        Some(false) => {
            return Err(ipc::AppError::stale_state(
                format!(
                    "AI generation request '{key}' already reached terminal state and could not be cancelled"
                ),
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_request_already_terminal",
                "requestId": key,
            })));
        }
        None => {}
    }

    Err(ipc::AppError::stale_state(
        format!("AI generation request '{key}' is not active or was not found"),
        None,
        None,
        None,
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "ai_request_not_found",
        "requestId": key,
    })))
}

/// 仅取消指定 `(repo_id, session_generation)` 绑定的在途 AI 生成请求（R1-P1-11：防旧会话延迟回收误杀新会话）
pub fn cancel_ai_generations_for_repo_session(repo_id: &str, session_generation: u64) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || session_generation == 0 {
        return 0;
    }
    let targets: Vec<(
        String,
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )> = {
        let state = lock_mutex(shared_ai_session_coordinator());
        state
            .active
            .iter()
            .filter(|(_, session)| {
                session.repo_id == trimmed && session.session_generation == Some(session_generation)
            })
            .map(|(req_id, session)| {
                (
                    req_id.clone(),
                    session.cancel_handle.clone(),
                    session.context_cancel.clone(),
                )
            })
            .collect()
    };
    let count = targets.len();
    for (req_id, cancel_handle, context_cancel) in targets {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(&req_id);
    }
    count
}

/// 取消并清理指定仓库下所有在途 AI 生成请求（P1-16：关仓与跨仓切换防泄露）
pub fn cancel_ai_generations_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let targets: Vec<(
        String,
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )> = {
        let state = lock_mutex(shared_ai_session_coordinator());
        state
            .active
            .iter()
            .filter(|(_, session)| session.repo_id == trimmed)
            .map(|(req_id, session)| {
                (
                    req_id.clone(),
                    session.cancel_handle.clone(),
                    session.context_cancel.clone(),
                )
            })
            .collect()
    };
    let count = targets.len();
    for (req_id, cancel_handle, context_cancel) in targets {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(&req_id);
    }
    count
}

/// 取消指定窗口关联的所有在途 AI 生成请求（窗口关闭/销毁自动回收）
pub fn cancel_ai_generations_for_window(window_label: &str) -> usize {
    let trimmed = window_label.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let targets: Vec<(
        String,
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )> = {
        let state = lock_mutex(shared_ai_session_coordinator());
        state
            .active
            .iter()
            .filter(|(_, session)| session.window_label.as_deref() == Some(trimmed))
            .map(|(req_id, session)| {
                (
                    req_id.clone(),
                    session.cancel_handle.clone(),
                    session.context_cancel.clone(),
                )
            })
            .collect()
    };
    let count = targets.len();
    for (req_id, cancel_handle, context_cancel) in targets {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(&req_id);
    }
    count
}

/// 返回当前活跃在途的 AI 生成会话数量（供集成测试核验清理完备性）
pub fn active_ai_generation_count() -> usize {
    lock_mutex(shared_ai_session_coordinator()).active.len()
}

/// 返回当前有界提前取消表中的 AI 请求条目数量
pub fn pre_cancelled_ai_request_count() -> usize {
    lock_mutex(shared_ai_session_coordinator())
        .pre_cancelled_set
        .len()
}

/// 原子注册真实写/同步操作的 `CancellationToken` 并绑定仓库会话代次与操作类别（仅消费归属同仓/同会话的提前取消记录）
fn register_active_operation_token_for_session_with_kind(
    operation_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
    is_sync: bool,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }
    let normalized_repo = repo_id.trim();

    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;
    if state.take_matching_pre_cancel(key, normalized_repo, session_generation) {
        // 同步清理 cli_writer 联动提前取消条目，防止消费后在同步注册表残留（单向锁序）
        crate::git::cli_writer::clear_early_sync_cancel_for_session(
            key,
            Some(normalized_repo),
            session_generation,
        );
        state.insert_finished(FinishedOperationKey {
            operation_id: key.to_string(),
            repo_id: normalized_repo.to_string(),
            session_generation,
        });
        let pre_cancelled = crate::env_fix::CancellationToken::new();
        pre_cancelled.cancel();
        return Ok((pre_cancelled, false));
    }
    if state.active.contains_key(key) {
        return Err(ipc::AppError::invalid_input(format!(
            "Repository operation '{key}' is already active"
        )));
    }
    state.remove_finished_for(key, normalized_repo, session_generation);

    let token = crate::env_fix::CancellationToken::new();
    state.active.insert(
        key.to_string(),
        ActiveOperationEntry {
            repo_id: normalized_repo.to_string(),
            session_generation,
            is_sync,
            token: token.clone(),
        },
    );
    Ok((token, true))
}

/// 原子注册本地写操作的 `CancellationToken` 并绑定仓库会话代次（若已命中提前取消表则返回已取消令牌）
fn register_active_operation_token_for_session(
    operation_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    register_active_operation_token_for_session_with_kind(
        operation_id,
        repo_id,
        session_generation,
        false,
    )
}

/// 原子注册远端同步操作（Fetch / Pull / Push）的 `CancellationToken` 并绑定仓库会话代次
fn register_active_sync_operation_token_for_session(
    operation_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    register_active_operation_token_for_session_with_kind(
        operation_id,
        repo_id,
        session_generation,
        true,
    )
}

/// 原子注册真实写操作的 `CancellationToken`（兼容无会话代次调用）
#[allow(dead_code)]
fn register_active_operation_token(
    operation_id: &str,
    repo_id: &str,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    register_active_operation_token_for_session(operation_id, repo_id, None)
}

fn finish_active_operation(operation_id: &str) {
    let key = operation_id.trim();
    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;
    if let Some(entry) = state.active.remove(key) {
        if !key.is_empty() {
            state.insert_finished(FinishedOperationKey {
                operation_id: key.to_string(),
                repo_id: entry.repo_id,
                session_generation: entry.session_generation,
            });
        }
    }
}

/// 按 `(operation_id, repo_id, session_generation)` 精确取消真实在途仓库操作（C-R1-P1-08）：
/// - 单一临界区 + 严格单向锁序（`shared_active_operation_registry` -> `cli_writer::shared_sync_registry`）；
/// - 活跃条目与提前取消记录均绑定 `(repo_id, session_generation)`，彻底防止跨仓/跨会话误取消或误消费；
/// - 命中已进入 `Finalizing` 或终态的同步操作时，绝不触发取消且返回 `AlreadyFinished`（R1-P1-08）。
pub fn cancel_repo_operation_for_session(
    operation_id: &str,
    repo_id: Option<&str>,
    session_generation: Option<u64>,
) -> Result<OperationCancelStatus, ipc::AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "Operation cancellation requires a non-empty operation_id",
        ));
    }
    let expected_repo = repo_id.map(str::trim).filter(|s| !s.is_empty());
    let expected_gen = session_generation.filter(|&g| g > 0);

    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;

    if let Some(entry) = state.active.get(key) {
        if let Some(req_repo) = expected_repo {
            if entry.repo_id != req_repo {
                return Err(ipc::AppError::invalid_input(format!(
                    "Operation '{key}' does not belong to repository '{req_repo}'"
                )));
            }
        }
        if let (Some(req_gen), Some(entry_gen)) = (expected_gen, entry.session_generation) {
            if entry_gen != req_gen {
                return Err(ipc::AppError::invalid_input(format!(
                    "Operation '{key}' belongs to a different repository session generation"
                )));
            }
        }
        if !entry.is_sync {
            entry.token.cancel();
            return Ok(OperationCancelStatus::CancelledActive);
        }
        // 在同一锁区间内裁定同步操作是否已进入 Finalizing 或终态，避免公共取消入口与 Completed 终态帧矛盾
        let sync_outcome = crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
            key,
            expected_repo,
            expected_gen.or(entry.session_generation),
            false,
        )?;
        return match sync_outcome {
            crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing
            | crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal => {
                Ok(OperationCancelStatus::AlreadyFinished)
            }
            crate::git::cli_writer::SyncCancelSignalOutcome::SignalledActive
            | crate::git::cli_writer::SyncCancelSignalOutcome::NotFound => {
                entry.token.cancel();
                Ok(OperationCancelStatus::CancelledActive)
            }
        };
    }

    // 未在 lib.rs 活跃表命中：在持有外层锁的情况下原子裁定同步注册表（兼容绕过 lib.rs 直调 cli_writer 的路径）
    let already_finished_in_lib = state.is_finished_for(key, expected_repo, expected_gen);
    let sync_outcome = crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
        key,
        expected_repo,
        expected_gen,
        !already_finished_in_lib,
    )?;
    match sync_outcome {
        crate::git::cli_writer::SyncCancelSignalOutcome::SignalledActive => {
            Ok(OperationCancelStatus::CancelledActive)
        }
        crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing
        | crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal => {
            Ok(OperationCancelStatus::AlreadyFinished)
        }
        crate::git::cli_writer::SyncCancelSignalOutcome::NotFound => {
            if already_finished_in_lib {
                return Ok(OperationCancelStatus::AlreadyFinished);
            }
            state.insert_pre_cancel(PreCancelledOperationKey {
                operation_id: key.to_string(),
                repo_id: expected_repo.map(ToString::to_string),
                session_generation: expected_gen,
            });
            Ok(OperationCancelStatus::RecordedPreCancel)
        }
    }
}

/// 按 `operation_id` 与可选 `repo_id` 取消真实在途仓库操作（兼容旧签名，委托至 `cancel_repo_operation_for_session`）
pub fn cancel_repo_operation(
    operation_id: &str,
    repo_id: Option<&str>,
) -> Result<OperationCancelStatus, ipc::AppError> {
    cancel_repo_operation_for_session(operation_id, repo_id, None)
}

/// 仅取消指定 `(repo_id, session_generation)` 绑定的活跃写操作与远程同步操作，并清理该会话遗留的提前取消记录（R1-P1-11 / C-R1-P1-08）
pub fn cancel_operations_for_repo_session(repo_id: &str, session_generation: u64) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || session_generation == 0 {
        return 0;
    }
    let mut cancelled_in_lib = 0usize;
    let sync_count = {
        let mut state = lock_mutex(shared_active_operation_registry());
        state.remove_pre_cancels_for_repo_session(trimmed, Some(session_generation));
        for (op_id, entry) in &state.active {
            if entry.repo_id == trimmed && entry.session_generation == Some(session_generation) {
                let is_finalizing = entry.is_sync
                    && matches!(
                        crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
                            op_id,
                            Some(trimmed),
                            Some(session_generation),
                            false,
                        ),
                        Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing)
                            | Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal)
                    );
                if !is_finalizing {
                    entry.token.cancel();
                    cancelled_in_lib = cancelled_in_lib.saturating_add(1);
                }
            }
        }
        crate::git::cli_writer::signal_cancel_syncs_for_repo_session(trimmed, session_generation)
    };
    cancelled_in_lib.max(sync_count)
}

/// 取消指定仓库下所有活跃在途写操作与远程同步操作并清理其提前取消记录（无会话令牌时的兜底按 repo_id 回收）
pub fn cancel_operations_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let sync_count = {
        let mut state = lock_mutex(shared_active_operation_registry());
        state.remove_pre_cancels_for_repo_session(trimmed, None);
        for (op_id, entry) in &state.active {
            if entry.repo_id == trimmed {
                let is_finalizing = entry.is_sync
                    && matches!(
                        crate::git::cli_writer::signal_cancel_sync_atomic_for_session(
                            op_id,
                            Some(trimmed),
                            entry.session_generation,
                            false,
                        ),
                        Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyFinalizing)
                            | Ok(crate::git::cli_writer::SyncCancelSignalOutcome::AlreadyTerminal)
                    );
                if !is_finalizing {
                    entry.token.cancel();
                    count = count.saturating_add(1);
                }
            }
        }
        crate::git::cli_writer::signal_cancel_syncs_for_repo(trimmed)
    };
    count.max(sync_count)
}

/// 返回当前注册表内仍处于活跃态的仓库写操作数量（用于验证终态零泄漏）
pub fn active_operation_count() -> usize {
    lock_mutex(shared_active_operation_registry()).active.len()
}

/// 返回当前有界提前取消表中的仓库写操作条目数量
pub fn pre_cancelled_operation_count() -> usize {
    lock_mutex(shared_active_operation_registry())
        .pre_cancelled_set
        .len()
}

/// 10P 占位及基础 IPC 命令子模块（避免 Tauri v2 命令宏在 crate root 与 pub fn 冲突）
pub mod commands {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    use crate::ai;
    use crate::git;
    use crate::ipc;
    use crate::ipc::{
        AiCommitMode, AiGenerateCommitRequest, AppBootstrapResponse, AppError, CommitRequest,
        DiffRequest, DiffResponse, HeadKind, IpcStreamFrame, LayoutSnapshot, PingRequest,
        PingResponse, RepoSnapshot, StagePathsRequest, UnstagePathsRequest, WindowKind,
    };

    /// RAII 守卫：确保单次 AI 流式生成离开作用域（完成、失败、取消或 drop）时必定清理双表并记入终态
    struct AiSessionRegistryGuard {
        request_id: String,
    }

    impl Drop for AiSessionRegistryGuard {
        fn drop(&mut self) {
            crate::finish_ai_session(&self.request_id);
        }
    }

    /// RAII 守卫：确保真实仓库写操作离开作用域（成功、失败、取消或 panic）时必定从活跃表清理
    struct ActiveOperationGuard {
        operation_id: String,
        registered: bool,
    }

    impl Drop for ActiveOperationGuard {
        fn drop(&mut self) {
            if self.registered {
                crate::finish_active_operation(&self.operation_id);
            }
        }
    }

    /// 校验 AI Commit Message 生成请求基础参数
    fn validate_ai_request_basics(request: &AiGenerateCommitRequest) -> Result<(), AppError> {
        if request.repo_id.trim().is_empty() {
            return Err(AppError::invalid_input(
                "AI commit generation requires a non-empty repo_id",
            ));
        }
        if request.request_id.trim().is_empty() {
            return Err(AppError::invalid_input(
                "AI commit generation requires a non-empty request_id",
            ));
        }
        if request.operation_id.trim().is_empty() {
            return Err(AppError::invalid_input(
                "AI commit generation requires a non-empty operation_id",
            ));
        }
        if request.index_version == 0 {
            return Err(AppError::invalid_input(
                "AI commit generation requires index_version >= 1",
            ));
        }
        if request.draft_revision == 0 {
            return Err(AppError::invalid_input(
                "AI commit generation requires draft_revision >= 1",
            ));
        }
        if let Some(ref raw_base) = request.base_oid {
            if raw_base.trim().is_empty() {
                return Err(AppError::invalid_input(
                    "AI commit generation base_oid cannot be empty when specified",
                ));
            }
        }
        Ok(())
    }

    /// P1-14：校验实时内存版本号、冻结 Index 与磁盘实时 HEAD/base OID 是否发生漂移（即使 `index_version` 未变）
    async fn verify_live_ai_generation_state(
        handle: &crate::repo_manager::RepoHandle,
        request: &AiGenerateCommitRequest,
        snapshot: &RepoSnapshot,
        fixed: &git::reader::FixedIndexSnapshot,
        context_base_oid: Option<&str>,
    ) -> Result<(), AppError> {
        let (cur_state, cur_index) = handle.current_versions();
        if request.index_version != snapshot.index_version
            || request.index_version != fixed.index_version
            || request.index_version != cur_index
        {
            return Err(AppError::stale_state(
                format!(
                    "Stale AI commit generation request: requested index_version={}, current index_version={cur_index}",
                    request.index_version
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }

        let live_snap = handle.latest_snapshot();
        if live_snap.head_kind != snapshot.head_kind || live_snap.head_oid != snapshot.head_oid {
            return Err(AppError::stale_state(
                format!(
                    "Repository HEAD changed in memory before AI generation: snapshot HEAD='{}', live HEAD='{}'",
                    snapshot.head_oid.as_deref().unwrap_or("<unborn>"),
                    live_snap.head_oid.as_deref().unwrap_or("<unborn>"),
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }

        // 实时纯只读探测磁盘 HEAD 状态（透传仓库隔离环境变量），防止外部 `git reset --soft` / `update-ref` 移动 HEAD 但 index_version 未变
        let wt_root = handle.worktree_root().to_path_buf();
        let env_state = handle.env_state().clone();
        let extra_envs = handle.git_env_overrides();
        let probe = tokio::task::spawn_blocking(move || {
            git::state::probe_repo_state_with_env_and_overrides(&wt_root, &env_state, &extra_envs)
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining live HEAD check for AI: {err}"))
        })?
        .map_err(|err| {
            AppError::stale_state(
                format!(
                    "Repository HEAD became unreadable before AI generation: {}",
                    err.message
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            )
        })?;

        if probe.head_kind != snapshot.head_kind || probe.head_oid != snapshot.head_oid {
            return Err(AppError::stale_state(
                format!(
                    "Repository HEAD drifted on disk before AI generation: expected '{}', live HEAD is '{}'",
                    snapshot.head_oid.as_deref().unwrap_or("<unborn>"),
                    probe.head_oid.as_deref().unwrap_or("<unborn>"),
                ),
                Some(request.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            ));
        }

        if let Some(expected_base) = request.base_oid.as_deref() {
            let trimmed_expected = expected_base.trim();
            if let Some(ctx_base) = context_base_oid {
                let matches_context_base = ctx_base.eq_ignore_ascii_case(trimmed_expected);
                // Amend 模式下前端快照仅暴露当前 HEAD OID，同时允许匹配待 Amend 的实时 HEAD 或已解析的基线 OID（HEAD^1 / EMPTY_TREE）
                let matches_amend_head = request.commit_mode == AiCommitMode::Amend
                    && probe
                        .head_oid
                        .as_deref()
                        .is_some_and(|head| head.eq_ignore_ascii_case(trimmed_expected));
                if !matches_context_base && !matches_amend_head {
                    return Err(AppError::stale_state(
                        format!(
                            "Stale AI commit base_oid: requested '{trimmed_expected}', resolved context base is '{ctx_base}' (HEAD is '{}')",
                            probe.head_oid.as_deref().unwrap_or("<none>"),
                        ),
                        Some(request.operation_id.clone()),
                        Some(cur_state),
                        Some(cur_index),
                    ));
                }
            } else if request.commit_mode == AiCommitMode::Normal
                && probe.head_kind != HeadKind::Unborn
            {
                if let Some(current_head) = probe.head_oid.as_deref() {
                    if !current_head.eq_ignore_ascii_case(trimmed_expected) {
                        return Err(AppError::stale_state(
                            format!(
                                "Stale AI commit base_oid: requested '{trimmed_expected}', current HEAD is '{current_head}'"
                            ),
                            Some(request.operation_id.clone()),
                            Some(cur_state),
                            Some(cur_index),
                        ));
                    }
                }
            }
        }

        Ok(())
    }

    /// IPC 基础连通性探测命令
    #[tauri::command]
    pub fn ping(request: PingRequest) -> Result<PingResponse, AppError> {
        crate::ipc::ping(request)
    }

    /// 应用冷启动基础环境与默认配置引导命令
    #[tauri::command]
    pub async fn app_bootstrap(app: tauri::AppHandle) -> Result<AppBootstrapResponse, AppError> {
        crate::ipc::app_bootstrap(app).await
    }

    /// 在指定 `AppState` 与调用方窗口上下文中打开本地 Git 仓库（P0-06 / P1-03 / P2-07）
    pub async fn repo_open_in_state(
        state: &crate::AppState,
        path: String,
        caller_window_label: Option<&str>,
        app: Option<&tauri::AppHandle>,
    ) -> Result<RepoSnapshot, AppError> {
        state
            .open_repo_for_window_with_app(std::path::Path::new(&path), caller_window_label, app)
            .await
    }

    /// 打开本地 Git 仓库、自动注册并启动对应仓库的 `RepoWatcher` 监听器，返回初始快照
    ///
    /// 注：Tauri 生产调用由 `tauri_commands::repo_open` 注入调用方 `WebviewWindow` 标签；
    /// 此处保持单参数 Rust 签名以兼容无 Tauri 运行时的既有测试与冒烟调用方。
    pub async fn repo_open(path: String) -> Result<RepoSnapshot, AppError> {
        let state = crate::AppState::shared();
        let app_opt = crate::lock_mutex(crate::shared_tauri_app_handle_lock()).clone();
        repo_open_in_state(&state, path, None, app_opt.as_ref()).await
    }

    /// 在指定 `AppState` 中关闭已打开仓库（P0-06 / P1-05）
    pub async fn repo_close_in_state(
        state: &crate::AppState,
        repo_id: String,
    ) -> Result<bool, AppError> {
        state.close_repo(&repo_id).await
    }

    /// 关闭指定已打开仓库：取消在途 AI 与写操作、原子摘除并等待具体代次 `RepoWatcher` 停机，再清理图片预览并注销句柄
    #[tauri::command]
    pub async fn repo_close(repo_id: String) -> Result<bool, AppError> {
        repo_close_in_state(&crate::AppState::shared(), repo_id).await
    }

    /// 在指定 `AppState` 中获取仓库最新只读状态快照（P0-06）
    pub async fn repo_get_snapshot_in_state(
        state: &crate::AppState,
        repo_id: String,
    ) -> Result<RepoSnapshot, AppError> {
        state.repo_manager.get_snapshot(&repo_id, None).await
    }

    /// 获取指定仓库的最新只读状态快照（实时只读刷新以感知外部变更）
    #[tauri::command]
    pub async fn repo_get_snapshot(repo_id: String) -> Result<RepoSnapshot, AppError> {
        repo_get_snapshot_in_state(&crate::AppState::shared(), repo_id).await
    }

    /// 在指定 `AppState` 中暂存指定相对路径列表并返回最新快照（P0-06）
    pub async fn repo_stage_paths_in_state(
        state: &crate::AppState,
        request: StagePathsRequest,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_gen = handle.session_generation();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_gen),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        git::cli_writer::stage_paths(&handle, request, Some(&cancel_token)).await
    }

    /// 暂存指定相对路径列表并返回最新仓库快照（注册真实 `CancellationToken` 支持按 `operation_id` 取消）
    #[tauri::command]
    pub async fn repo_stage_paths(request: StagePathsRequest) -> Result<RepoSnapshot, AppError> {
        repo_stage_paths_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中取消暂存指定相对路径列表并返回最新快照（P0-06）
    pub async fn repo_unstage_paths_in_state(
        state: &crate::AppState,
        request: UnstagePathsRequest,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_gen = handle.session_generation();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_gen),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        git::cli_writer::unstage_paths(&handle, request, Some(&cancel_token)).await
    }

    /// 取消暂存指定相对路径列表并返回最新仓库快照（注册真实 `CancellationToken` 支持按 `operation_id` 取消）
    #[tauri::command]
    pub async fn repo_unstage_paths(
        request: UnstagePathsRequest,
    ) -> Result<RepoSnapshot, AppError> {
        repo_unstage_paths_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中执行 Git 提交操作（P0-06）
    pub async fn repo_commit_in_state(
        state: &crate::AppState,
        request: CommitRequest,
    ) -> Result<RepoSnapshot, AppError> {
        repo_commit_with_hook_sink_in_state(state, request, None).await
    }

    /// 在单仓串行写队列内执行 Git 提交操作，实时通过共享 Hook 输出桥接转发脱敏日志并支持按 `operation_id` 真实取消
    #[tauri::command]
    pub async fn repo_commit(request: CommitRequest) -> Result<RepoSnapshot, AppError> {
        repo_commit_with_hook_sink(request, None).await
    }

    /// 在指定 `AppState` 中执行 `repo_commit` 并允许额外注入局部 `HookOutputSink`
    pub async fn repo_commit_with_hook_sink_in_state(
        state: &crate::AppState,
        request: CommitRequest,
        extra_sink: Option<git::cli_writer::HookOutputSink>,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_gen = handle.session_generation();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_gen),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let sink = crate::build_commit_hook_sink(
            request.repo_id.clone(),
            request.operation_id.clone(),
            extra_sink,
        );
        git::cli_writer::commit(&handle, request, Some(sink), Some(&cancel_token))
            .await
            .map(|outcome| outcome.snapshot)
    }

    /// 执行 `repo_commit` 并允许额外注入局部 `HookOutputSink`（P0-06：按 `operation_id` 注册真实 `CancellationToken`）
    pub async fn repo_commit_with_hook_sink(
        request: CommitRequest,
        extra_sink: Option<git::cli_writer::HookOutputSink>,
    ) -> Result<RepoSnapshot, AppError> {
        repo_commit_with_hook_sink_in_state(&crate::AppState::shared(), request, extra_sink).await
    }

    /// 在指定 `AppState` 中获取文件或提交结构化 Diff（P0-06）
    pub async fn repo_get_diff_in_state(
        state: &crate::AppState,
        request: DiffRequest,
    ) -> Result<DiffResponse, AppError> {
        ipc::validate_commit_diff_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::reader::read_file_diff(&handle, request).await
    }

    /// 获取指定文件或 Hunk 的结构化 Diff（支持 Text / Image / ModeOnly / RenameOnly / Binary）
    #[tauri::command]
    pub async fn repo_get_diff(request: DiffRequest) -> Result<DiffResponse, AppError> {
        repo_get_diff_in_state(&crate::AppState::shared(), request).await
    }

    /// 执行 AI 流式生成 Commit Message（支持可失败帧回调、首帧前提前取消、上下文取消令牌穿透与发 HTTP 前 HEAD 二次校验）
    pub async fn ai_generate_commit_message_with_fallible_sink<F>(
        request: AiGenerateCommitRequest,
        client_config: &ai::client::AiClientConfig,
        context_options: ai::context::AiContextOptions,
        keychain: &ai::keychain::KeychainManager,
        window_label: Option<String>,
        mut on_frame: F,
    ) -> Result<ai::client::AiGenerationResult, AppError>
    where
        F: FnMut(IpcStreamFrame) -> Result<(), String> + Send,
    {
        validate_ai_request_basics(&request)?;

        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        let session_gen = handle.session_generation();
        let snapshot = handle.latest_snapshot();
        let fixed = handle.latest_fixed_index_snapshot();

        // 1. P0-05：先在注册生成句柄前原子检查提前取消表；命中立即发唯一 Cancelled 帧并零上下文/零 HTTP 返回
        let Some((cancel_handle, context_cancel)) =
            crate::register_ai_session_or_consume_pre_cancel_for_session(
                &request.request_id,
                &request.repo_id,
                Some(session_gen),
                window_label,
            )?
        else {
            let _ = on_frame(IpcStreamFrame::Cancelled {
                request_id: request.request_id,
                operation_id: request.operation_id.clone(),
                seq: 1,
            });
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "AI commit message generation cancelled before start",
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        };
        let _session_guard = AiSessionRegistryGuard {
            request_id: request.request_id.clone(),
        };

        // 2. P1-14：上下文提取前校验 index_version 与实时磁盘 HEAD / base_oid
        verify_live_ai_generation_state(&handle, &request, &snapshot, &fixed, None).await?;

        if cancel_handle.is_cancelled() || context_cancel.is_cancelled() {
            let _ = on_frame(IpcStreamFrame::Cancelled {
                request_id: request.request_id,
                operation_id: request.operation_id.clone(),
                seq: 1,
            });
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "AI commit message generation cancelled before context build",
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        }

        // 3. P0-05：将真实取消令牌贯穿上下文提取全周期（不再传 None）
        let ctx_res = ai::context::build_ai_commit_context(
            &handle,
            &fixed,
            context_options,
            Some(&context_cancel),
        )
        .await;
        let context = match ctx_res {
            Ok(ctx) => ctx,
            Err(mut err) => {
                if cancel_handle.is_cancelled() || context_cancel.is_cancelled() {
                    let _ = on_frame(IpcStreamFrame::Cancelled {
                        request_id: request.request_id,
                        operation_id: request.operation_id.clone(),
                        seq: 1,
                    });
                    return Err(AppError::cancelled(
                        Some(request.operation_id),
                        "AI commit message generation cancelled",
                        Some(snapshot.state_version),
                        Some(snapshot.index_version),
                    ));
                }
                if err.operation_id.is_none() {
                    err.operation_id = Some(request.operation_id.clone());
                }
                let err = err.with_latest_versions(
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                );
                let _ = on_frame(IpcStreamFrame::Failed {
                    request_id: request.request_id,
                    operation_id: request.operation_id,
                    seq: 1,
                    error: err.clone(),
                });
                return Err(err);
            }
        };

        if cancel_handle.is_cancelled() || context_cancel.is_cancelled() {
            let _ = on_frame(IpcStreamFrame::Cancelled {
                request_id: request.request_id,
                operation_id: request.operation_id.clone(),
                seq: 1,
            });
            return Err(AppError::cancelled(
                Some(request.operation_id),
                "AI commit message generation cancelled after context build",
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        }

        // 4. P1-14：发起 HTTP 前二次复核实时 HEAD/base OID 与 index_version（防止上下文提取窗口内 HEAD 漂移）
        if let Err(stale_err) = verify_live_ai_generation_state(
            &handle,
            &request,
            &snapshot,
            &fixed,
            context.base_oid.as_deref(),
        )
        .await
        {
            if cancel_handle.is_cancelled() || context_cancel.is_cancelled() {
                let _ = on_frame(IpcStreamFrame::Cancelled {
                    request_id: request.request_id,
                    operation_id: request.operation_id.clone(),
                    seq: 1,
                });
                return Err(AppError::cancelled(
                    Some(request.operation_id),
                    "AI commit message generation cancelled",
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            let _ = on_frame(IpcStreamFrame::Failed {
                request_id: request.request_id,
                operation_id: request.operation_id,
                seq: 1,
                error: stale_err.clone(),
            });
            return Err(stale_err);
        }

        let op_id_for_disconnect = request.operation_id.clone();
        let identity = ai::client::AiStreamIdentity {
            request_id: request.request_id,
            operation_id: request.operation_id,
            repo_id: request.repo_id,
            index_version: request.index_version,
            draft_revision: request.draft_revision,
        };

        // 5. P1-15：检测下游 Channel/sink 发送失败，不静默吞错，立即中止底层 SSE 连接并释放资源
        let sink_disconnected = Arc::new(AtomicBool::new(false));
        let sink_disconnect_reason: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
        let disconnected_flag = Arc::clone(&sink_disconnected);
        let disconnect_reason_ref = Arc::clone(&sink_disconnect_reason);
        let cancel_for_sink = cancel_handle.clone();
        let context_cancel_for_sink = context_cancel.clone();

        let stream_res = ai::client::stream_commit_message(
            client_config,
            &identity,
            &context,
            keychain,
            cancel_handle,
            snapshot.state_version,
            move |frame| {
                if disconnected_flag.load(Ordering::SeqCst) {
                    return;
                }
                if let Err(reason) = on_frame(frame) {
                    disconnected_flag.store(true, Ordering::SeqCst);
                    *crate::lock_mutex(&disconnect_reason_ref) =
                        Some(crate::ipc::sanitize_diagnostic(&reason));
                    context_cancel_for_sink.cancel();
                    cancel_for_sink.cancel();
                }
            },
        )
        .await;

        if sink_disconnected.load(Ordering::SeqCst) {
            let detail = crate::lock_mutex(&sink_disconnect_reason)
                .clone()
                .unwrap_or_else(|| "downstream event channel disconnected".to_string());
            let (cur_state, cur_index) = handle.current_versions();
            return Err(AppError::cancelled(
                Some(op_id_for_disconnect),
                format!("AI stream aborted because event channel disconnected: {detail}"),
                Some(cur_state),
                Some(cur_index),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "channel_disconnected",
            })));
        }

        stream_res
    }

    /// 执行 AI 流式生成 Commit Message 核心逻辑并向自定义帧回调转发 `IpcStreamFrame`（供既有调用方与集成测试共用）
    pub async fn ai_generate_commit_message_with_sink<F>(
        request: AiGenerateCommitRequest,
        client_config: &ai::client::AiClientConfig,
        context_options: ai::context::AiContextOptions,
        keychain: &ai::keychain::KeychainManager,
        mut on_frame: F,
    ) -> Result<ai::client::AiGenerationResult, AppError>
    where
        F: FnMut(IpcStreamFrame) + Send,
    {
        ai_generate_commit_message_with_fallible_sink(
            request,
            client_config,
            context_options,
            keychain,
            None,
            move |frame| {
                on_frame(frame);
                Ok(())
            },
        )
        .await
    }

    /// 生产 AI 生成入口核心（P0-04 / P0-07 / P1-06 / R2-NEW-P0-01：强制校验显式配置、请求版本/端点绑定、凭据非敏感元数据就绪与端点绑定硬护栏，绑定来源窗口标签支持关窗自动回收）
    pub async fn ai_generate_commit_message_production_with_keychain_and_window<F>(
        request: AiGenerateCommitRequest,
        keychain: &ai::keychain::KeychainManager,
        window_label: Option<String>,
        on_frame: F,
    ) -> Result<ai::client::AiGenerationResult, AppError>
    where
        F: FnMut(IpcStreamFrame) -> Result<(), String> + Send,
    {
        validate_ai_request_basics(&request)?;
        // 先核对仓库已注册，保持未注册 repo_id 返回 InvalidInput 的既有契约
        let _handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        let runtime_cfg = crate::resolve_production_ai_runtime_config(&request, keychain)?;
        let context_options = ai::context::AiContextOptions {
            commit_mode: request.commit_mode,
            char_budget: runtime_cfg.char_budget,
            include_recent_titles: runtime_cfg.include_recent_titles,
            recent_title_limit: runtime_cfg.recent_title_limit,
        };
        let normalized_window_label = window_label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(ToString::to_string);
        ai_generate_commit_message_with_fallible_sink(
            request,
            &runtime_cfg.client_config,
            context_options,
            keychain,
            normalized_window_label,
            on_frame,
        )
        .await
    }

    /// 生产 AI 生成入口核心（P0-04：强制校验显式配置与凭据就绪，绝不静默回退默认第三方端点；保留三参数签名供集成测试复用）
    pub async fn ai_generate_commit_message_production_with_keychain<F>(
        request: AiGenerateCommitRequest,
        keychain: &ai::keychain::KeychainManager,
        on_frame: F,
    ) -> Result<ai::client::AiGenerationResult, AppError>
    where
        F: FnMut(IpcStreamFrame) -> Result<(), String> + Send,
    {
        ai_generate_commit_message_production_with_keychain_and_window(
            request, keychain, None, on_frame,
        )
        .await
    }

    /// `ai_generate_commit_message` 无窗口核心入口（供无 Tauri Channel 的冒烟分发路径复用，走同一生产配置校验）
    pub async fn ai_generate_commit_message_impl(
        request: AiGenerateCommitRequest,
    ) -> Result<(), AppError> {
        ai_generate_commit_message_production_with_keychain(
            request,
            ai::keychain::KeychainManager::shared(),
            |_frame| Ok(()),
        )
        .await
        .map(|_| ())
    }

    /// 发起 AI 流式生成 Commit Message 请求（实时通过 Tauri Channel `onEvent` 推送有序 `IpcStreamFrame`，P1-06 注入真实 `WebviewWindow` 标签支持关窗取消，断连立即中止底层流）
    #[tauri::command]
    pub async fn ai_generate_commit_message(
        window: tauri::WebviewWindow,
        request: AiGenerateCommitRequest,
        on_event: tauri::ipc::Channel<IpcStreamFrame>,
    ) -> Result<(), AppError> {
        let label = window.label().trim();
        let window_label = (!label.is_empty()).then(|| label.to_string());
        ai_generate_commit_message_production_with_keychain_and_window(
            request,
            ai::keychain::KeychainManager::shared(),
            window_label,
            move |frame| on_event.send(frame).map_err(|err| err.to_string()),
        )
        .await
        .map(|_| ())
    }

    /// 取消进行中的 AI Commit Message 生成请求（10E P0-06：未命中活跃会话/注册表或底层取消失败时返回明确错误，绝不静默成功）
    #[tauri::command]
    pub fn ai_cancel_generation(request_id: String) -> Result<(), AppError> {
        crate::cancel_active_ai_generation_confirmed(&request_id)
    }

    /// 持久化窗口及分栏布局快照到可信应用数据目录（直接由 `AppHandle` 解析，失败直接返回错误）
    #[tauri::command]
    pub fn layout_save(app: tauri::AppHandle, layout: LayoutSnapshot) -> Result<(), AppError> {
        let app_data_dir = crate::resolve_trusted_app_data_dir(&app)?;
        crate::layout_save_in_dir(&app_data_dir, layout)
    }

    /// 从可信应用数据目录读取窗口或仓库级持久化布局快照（目录解析或 I/O 失败直接报错；条目缺失、损坏、归属错配或越界时回退默认布局）
    #[tauri::command]
    pub fn layout_load(
        app: tauri::AppHandle,
        repo_id: Option<String>,
        window_kind: WindowKind,
    ) -> Result<LayoutSnapshot, AppError> {
        let app_data_dir = crate::resolve_trusted_app_data_dir(&app)?;
        crate::layout_load_in_dir(&app_data_dir, repo_id, window_kind)
    }

    /// 在指定 `AppState` 与调用方窗口上下文中分发系统菜单、全局快捷键与生产动作指令（P0-06 / P1-03 / P1-04）：
    /// - 新增 `window.bound_repo_snapshot` / `window.bound_repo_snapshot:<windowLabel>` 按调用方窗口标签返回绑定仓库初始快照（未绑定返回 `Ok(None)`）；
    /// - `file.open_repo` 携带路径时统一走调用方窗口的同仓聚焦与切仓释放路径；
    /// - 全部仓库状态查询与关闭均路由至传入的 `state`，支持完全隔离测试与冒烟调度。
    pub async fn action_dispatch_in_state(
        state: &crate::AppState,
        action_id: String,
        repo_id: Option<String>,
        caller_window_label: Option<&str>,
        app: Option<&tauri::AppHandle>,
    ) -> Result<Option<serde_json::Value>, AppError> {
        let trimmed = action_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::invalid_input("action_id must not be empty"));
        }
        let normalized_repo_id = repo_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let normalized_caller_label = caller_window_label
            .map(str::trim)
            .filter(|label| !label.is_empty());

        // 0. P1-04：新窗口冷启动按自身窗口标签拉取已绑定仓库初始快照（不新增 IPC 命令，复用冻结 action_dispatch）
        if trimmed == "window.bound_repo_snapshot"
            || trimmed.starts_with("window.bound_repo_snapshot:")
        {
            let target_label = if let Some(raw_suffix) =
                trimmed.strip_prefix("window.bound_repo_snapshot:")
            {
                let suffix = raw_suffix.trim();
                if suffix.is_empty() || suffix.chars().any(char::is_control) {
                    return Err(AppError::invalid_input(
                        "window.bound_repo_snapshot window label must be non-empty without control characters",
                    ));
                }
                if let Some(caller) = normalized_caller_label {
                    if suffix != caller {
                        return Err(AppError::invalid_input(format!(
                            "Window '{caller}' is not permitted to query bound repository snapshot for window '{suffix}'"
                        )));
                    }
                }
                suffix.to_string()
            } else {
                normalized_caller_label
                    .unwrap_or(crate::DEFAULT_MAIN_WINDOW_LABEL)
                    .to_string()
            };

            let Some(bound_repo_id) = state
                .repo_manager
                .wait_repo_id_for_window(&target_label)
                .await
            else {
                return Ok(None);
            };
            return match state.repo_manager.get_snapshot(&bound_repo_id, None).await {
                Ok(snapshot) => Ok(Some(serde_json::json!({
                    "windowLabel": target_label,
                    "repoId": bound_repo_id,
                    "snapshot": snapshot,
                }))),
                Err(err) if err.code == ipc::AppErrorCode::InvalidInput => Ok(None),
                Err(err) => Err(err),
            };
        }

        // 1. 真实操作取消路径：`operation.cancel:<operationId>`（绑定当前活跃仓库与会话代次，防跨仓/跨会话误消费）
        if let Some(raw_op_id) = trimmed.strip_prefix("operation.cancel:") {
            let op_id = raw_op_id.trim();
            if op_id.is_empty() {
                return Err(AppError::invalid_input(
                    "operation.cancel requires a non-empty operationId suffix",
                ));
            }
            let session_gen = normalized_repo_id
                .as_deref()
                .and_then(|rid| state.repo_manager.get_handle(rid).ok())
                .map(|h| h.session_generation());
            crate::cancel_repo_operation_for_session(
                op_id,
                normalized_repo_id.as_deref(),
                session_gen,
            )?;
            return Ok(None);
        }

        // 1.5 仓库进行中状态机退出路径：`operation.exit:<continue|skip|abort>:<operationId>[:<expectedStateVersion>:<expectedIndexVersion>]`
        if let Some(raw_exit_spec) = trimmed.strip_prefix("operation.exit:") {
            let parts: Vec<&str> = raw_exit_spec.split(':').collect();
            if parts.len() != 2 && parts.len() != 4 {
                return Err(AppError::invalid_input(
                    "operation.exit 格式非法，应为 operation.exit:<continue|skip|abort>:<operationId>[:<expectedStateVersion>:<expectedIndexVersion>]",
                ));
            }
            let exit_action = match parts[0].trim() {
                "continue" => git::state::OperationExitAction::Continue,
                "skip" => git::state::OperationExitAction::Skip,
                "abort" => git::state::OperationExitAction::Abort,
                other => {
                    return Err(AppError::invalid_input(format!(
                        "不支持的 operation.exit 动作类型: '{other}'"
                    )));
                }
            };
            let op_id = parts[1].trim();
            if op_id.is_empty() {
                return Err(AppError::invalid_input(
                    "operation.exit 需要非空的 operationId",
                ));
            }
            let (expected_state, expected_index) = if parts.len() == 4 {
                let sv = parts[2].trim().parse::<u64>().map_err(|_| {
                    AppError::invalid_input(
                        "operation.exit 的 expectedStateVersion 必须为无符号整数",
                    )
                })?;
                let iv = parts[3].trim().parse::<u64>().map_err(|_| {
                    AppError::invalid_input(
                        "operation.exit 的 expectedIndexVersion 必须为无符号整数",
                    )
                })?;
                (Some(sv), Some(iv))
            } else {
                (None, None)
            };
            let target_repo = normalized_repo_id
                .ok_or_else(|| AppError::invalid_input("operation.exit 需要非空的活跃 repoId"))?;
            let handle = state.repo_manager.get_handle(&target_repo)?;
            let session_gen = handle.session_generation();
            let (cancel_token, registered) = crate::register_active_operation_token_for_session(
                op_id,
                &target_repo,
                Some(session_gen),
            )?;
            let _op_guard = ActiveOperationGuard {
                operation_id: op_id.to_string(),
                registered,
            };
            let exit_req = git::cli_writer::OperationExitRequest::new(exit_action, op_id)
                .with_expected_versions(expected_state, expected_index);
            let _ = git::cli_writer::execute_operation_exit(&handle, exit_req, Some(&cancel_token))
                .await?;
            return Ok(None);
        }

        // 2. 图片预览句柄显式释放路径：`media.release:<previewHandle>`
        if let Some(raw_handle) = trimmed.strip_prefix("media.release:") {
            let preview_handle = raw_handle.trim();
            if preview_handle.is_empty() {
                return Err(AppError::invalid_input(
                    "media.release requires a non-empty previewHandle suffix",
                ));
            }
            let _ = crate::git::reader::release_image_preview_handle(preview_handle);
            return Ok(None);
        }

        // 3. 系统凭据管理路径：`ai.secret.set:<json>`（固定 KEYCHAIN_SERVICE 与 "default" 账户，错误与日志零明文）
        if let Some(raw_json) = trimmed.strip_prefix("ai.secret.set:") {
            crate::handle_ai_secret_set_with_keychain(
                raw_json,
                ai::keychain::KeychainManager::shared(),
            )?;
            return Ok(None);
        }

        // 4. AI 运行时配置同步路径：`ai.config.sync:<json>`（单调 configVersion + 可选 CAS + 强制固定安全策略，返回最新权威水位）
        if let Some(raw_json) = trimmed.strip_prefix("ai.config.sync:") {
            let status = crate::sync_ai_runtime_config_json_with_status(raw_json)?;
            return Ok(Some(status));
        }

        // 4.5 AI 运行时配置版本化清除路径：`ai.config.clear:<json>`（P0-07：严格递增 + 可选 CAS，返回最新权威水位）
        if let Some(raw_json) = trimmed.strip_prefix("ai.config.clear:") {
            let status = crate::clear_ai_runtime_config_versioned_with_status(Some(raw_json))?;
            return Ok(Some(status));
        }

        // 5. 原生菜单状态与窗口上下文同步路径：`menu.sync:<json>`
        if let Some(raw_json) = trimmed.strip_prefix("menu.sync:") {
            let (window_label, ctx) =
                crate::sync_window_menu_context_json(raw_json, normalized_repo_id.as_deref())?;
            let resolved_app = app
                .cloned()
                .or_else(|| crate::lock_mutex(crate::shared_tauri_app_handle_lock()).clone());
            if let Some(app_handle) = resolved_app {
                crate::apply_window_menu_state_to_app(&app_handle, &window_label, &ctx);
            }
            return Ok(None);
        }

        match trimmed {
            "ai.secret.clear" => {
                crate::handle_ai_secret_clear_with_keychain(
                    ai::keychain::KeychainManager::shared(),
                )?;
                Ok(None)
            }
            "ai.secret.status" => {
                let status = crate::handle_ai_secret_status_with_keychain(
                    ai::keychain::KeychainManager::shared(),
                )?;
                Ok(Some(status))
            }
            "ai.config.clear" => {
                let status = crate::clear_ai_runtime_config_versioned_with_status(None)?;
                Ok(Some(status))
            }
            "ai.cancel_repo" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input("ai.cancel_repo requires a non-empty repoId")
                })?;
                let _ = crate::cancel_ai_generations_for_repo(&target_repo);
                Ok(None)
            }
            "repo.close" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input("repo.close requires a non-empty repoId")
                })?;
                let _ = state.close_repo(&target_repo).await?;
                Ok(None)
            }
            "repo.refresh" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input("repo.refresh requires a non-empty repoId")
                })?;
                let _ = state.repo_manager.get_snapshot(&target_repo, None).await?;
                Ok(None)
            }
            "file.open_repo" => {
                if let Some(repo_path) = normalized_repo_id {
                    let _ = state
                        .open_repo_for_window_with_app(
                            std::path::Path::new(&repo_path),
                            normalized_caller_label,
                            app,
                        )
                        .await?;
                } else {
                    crate::emit_action_dispatch_event("file.open_repo", None)?;
                }
                Ok(None)
            }
            "repo.open_quickly"
            | "view.working_copy"
            | "view.toggle_sidebar"
            | "app.about"
            | "app.settings"
            | "help.documentation" => {
                crate::emit_action_dispatch_event(trimmed, normalized_repo_id)?;
                Ok(None)
            }
            "view.diff_unified"
            | "view.ignore_whitespace"
            | "composer.ai_generate"
            | "repo.commit"
            | "working_copy.stage_all"
            | "working_copy.unstage_all"
            | "working_copy.toggle_stage_selected"
            | "repo.operation_continue"
            | "repo.operation_skip"
            | "repo.operation_abort" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input(format!(
                        "Action '{trimmed}' requires a non-empty active repoId"
                    ))
                })?;
                let _ = state.repo_manager.get_handle(&target_repo)?;
                crate::emit_action_dispatch_event(trimmed, Some(target_repo))?;
                Ok(None)
            }
            other => Err(AppError::not_implemented(other, "unscheduled")),
        }
    }

    /// 分发系统菜单、全局快捷键与 10E/10F/10I/11A 生产动作指令
    ///
    /// 注：Tauri 生产调用由 `tauri_commands::action_dispatch` 注入调用方 `WebviewWindow` 标签；
    /// 此处保持两参数 Rust 签名以兼容既有无头测试与冒烟调用方。
    pub async fn action_dispatch(
        action_id: String,
        repo_id: Option<String>,
    ) -> Result<Option<serde_json::Value>, AppError> {
        let state = crate::AppState::shared();
        let app_opt = crate::lock_mutex(crate::shared_tauri_app_handle_lock()).clone();
        action_dispatch_in_state(&state, action_id, repo_id, None, app_opt.as_ref()).await
    }

    // ========================================================================
    // M1.1（波次 11A）已接线真实 IPC 命令（其余 11 个 11B.4/11C.1/11D.3 保持 NotImplemented 桩）
    // ========================================================================

    /// 在指定 `AppState` 中异步非阻塞查询书签、分组文件夹与最近打开仓库列表（P0-06 / P2-07）
    pub async fn bookmarks_list_in_state(
        state: &crate::AppState,
    ) -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
        state.repo_manager.list_bookmarks_async().await
    }

    /// 查询书签、分组文件夹与最近打开仓库列表（11A.1 真实异步实现，避免阻塞 Tokio 工作线程）
    #[tauri::command]
    pub async fn bookmarks_list() -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
        bookmarks_list_in_state(&crate::AppState::shared()).await
    }

    /// 在指定 `AppState` 中异步非阻塞变更书签、分组文件夹与排序并原子持久化（P0-06 / P2-07）
    pub async fn bookmarks_mutate_in_state(
        state: &crate::AppState,
        request: ipc::BookmarkMutationRequest,
    ) -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
        state.repo_manager.mutate_bookmarks_async(request).await
    }

    /// 变更书签、分组文件夹与排序并原子持久化（11A.1 真实异步实现，避免阻塞 Tokio 工作线程）
    #[tauri::command]
    pub async fn bookmarks_mutate(
        request: ipc::BookmarkMutationRequest,
    ) -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
        bookmarks_mutate_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中按仓库路径聚焦已有窗口或开启新窗口（P0-06 / P1-01）
    pub async fn window_focus_or_open_repo_in_state(
        state: &crate::AppState,
        request: ipc::WindowFocusRequest,
        app: Option<&tauri::AppHandle>,
    ) -> Result<ipc::WindowFocusResponse, ipc::AppError> {
        crate::focus_or_open_repo_in_state(state, request, app).await
    }

    /// 按仓库路径聚焦已有窗口或开启新窗口（11A.1 真实实现；Tauri 生产路径由 `tauri_commands::window_focus_or_open_repo` 注入 `AppHandle`）
    pub async fn window_focus_or_open_repo(
        request: ipc::WindowFocusRequest,
    ) -> Result<ipc::WindowFocusResponse, ipc::AppError> {
        let state = crate::AppState::shared();
        let app_opt = crate::lock_mutex(crate::shared_tauri_app_handle_lock()).clone();
        window_focus_or_open_repo_in_state(&state, request, app_opt.as_ref()).await
    }

    /// 在指定 `AppState` 中列出仓库引用树（P0-06）
    pub async fn repo_list_refs_in_state(
        state: &crate::AppState,
        request: ipc::ListRefsRequest,
    ) -> Result<ipc::RefTreeSnapshot, ipc::AppError> {
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::reader::list_refs(&handle, request).await
    }

    /// 列出指定仓库的本地分支、远端分支与标签引用树（11A.2 真实实现）
    #[tauri::command]
    pub async fn repo_list_refs(
        request: ipc::ListRefsRequest,
    ) -> Result<ipc::RefTreeSnapshot, ipc::AppError> {
        repo_list_refs_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中分页列出仓库提交历史（P0-06）
    pub async fn repo_list_history_in_state(
        state: &crate::AppState,
        request: ipc::CommitHistoryRequest,
    ) -> Result<ipc::CommitHistoryPage, ipc::AppError> {
        ipc::validate_history_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::reader::list_history(&handle, request).await
    }

    /// 分页列出指定仓库或引用的提交历史（11A.2 真实实现）
    #[tauri::command]
    pub async fn repo_list_history(
        request: ipc::CommitHistoryRequest,
    ) -> Result<ipc::CommitHistoryPage, ipc::AppError> {
        repo_list_history_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中获取提交详情（P0-06）
    pub async fn repo_get_commit_detail_in_state(
        state: &crate::AppState,
        request: ipc::CommitDetailRequest,
    ) -> Result<ipc::CommitDetailResponse, ipc::AppError> {
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::reader::get_commit_detail(&handle, request).await
    }

    /// 获取指定提交的完整元数据与变更文件详情（11A.2 真实实现）
    #[tauri::command]
    pub async fn repo_get_commit_detail(
        request: ipc::CommitDetailRequest,
    ) -> Result<ipc::CommitDetailResponse, ipc::AppError> {
        repo_get_commit_detail_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中获取 Amend 提交基线（P0-06）
    pub async fn repo_get_amend_baseline_in_state(
        state: &crate::AppState,
        request: ipc::AmendBaselineRequest,
    ) -> Result<ipc::AmendBaselineResponse, ipc::AppError> {
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::reader::get_amend_baseline(&handle, request).await
    }

    /// 获取 Amend 提交所需的 HEAD 基线元数据（11A.2 真实实现）
    #[tauri::command]
    pub async fn repo_get_amend_baseline(
        request: ipc::AmendBaselineRequest,
    ) -> Result<ipc::AmendBaselineResponse, ipc::AppError> {
        repo_get_amend_baseline_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中初始化本地新 Git 仓库并异步记录最近打开与挂载监听（P0-06 / P2-07）
    pub async fn repo_init_in_state(
        state: &crate::AppState,
        request: ipc::InitRepoRequest,
    ) -> Result<ipc::InitRepoResponse, ipc::AppError> {
        let response = git::cli_writer::init_repo(state.repo_manager.as_ref(), request).await?;
        if let Ok(handle) = state.repo_manager.get_handle(&response.repo_id) {
            let _ = state.repo_manager.record_recent_repo_async(&handle).await;
            let _ = crate::ensure_watcher_started_for_handle(state, &handle);
        }
        Ok(response)
    }

    /// 初始化本地新 Git 仓库并自动挂载监听与最近仓库记录（11A.3 真实实现）
    #[tauri::command]
    pub async fn repo_init(
        request: ipc::InitRepoRequest,
    ) -> Result<ipc::InitRepoResponse, ipc::AppError> {
        repo_init_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中通过受控测试钩子与流式帧回调执行完整克隆命令层（与生产 `repo_clone_with_sink_for_window_in_state` 共用全部登记与门控逻辑）
    #[doc(hidden)]
    pub async fn repo_clone_with_test_hooks_for_window_in_state<F>(
        state: &crate::AppState,
        window_label: Option<&str>,
        request: ipc::CloneRepoRequest,
        on_frame: F,
        hooks: git::cli_writer::CloneTestHooks,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError>
    where
        F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
    {
        ipc::validate_clone_request(&request)?;
        let _window_clone_guard =
            crate::WindowCloneOperationGuard::register(window_label, &request.operation_id);

        let user_on_frame = Arc::new(on_frame);
        let forward_on_frame = Arc::clone(&user_on_frame);
        let pending_completed_frame: Arc<StdMutex<Option<ipc::CloneStreamFrame>>> =
            Arc::new(StdMutex::new(None));
        let pending_completed_cb = Arc::clone(&pending_completed_frame);

        let response = git::cli_writer::clone_repo_with_test_hooks(
            state.repo_manager.as_ref(),
            request,
            move |frame| {
                if matches!(frame, ipc::CloneStreamFrame::Completed { .. }) {
                    *crate::lock_mutex(&pending_completed_cb) = Some(frame);
                } else {
                    forward_on_frame(frame);
                }
            },
            hooks,
        )
        .await?;

        if response.terminal_kind == ipc::CloneTerminalKind::Completed {
            if let Some(ref repo_id) = response.repo_id {
                if let Ok(handle) = state.repo_manager.get_handle(repo_id) {
                    let _ = state.repo_manager.record_recent_repo_async(&handle).await;
                    let _ = crate::ensure_watcher_started_for_handle(state, &handle);
                }
            }
        }

        if let Some(completed_frame) = crate::lock_mutex(&pending_completed_frame).take() {
            user_on_frame(completed_frame);
        }

        Ok(response)
    }

    /// 在指定 `AppState` 中通过受控测试钩子与流式帧回调执行克隆（供 11I 端到端链路贯通正式命令层登记）
    #[doc(hidden)]
    pub async fn repo_clone_with_test_hooks_in_state<F>(
        state: &crate::AppState,
        request: ipc::CloneRepoRequest,
        on_frame: F,
        hooks: git::cli_writer::CloneTestHooks,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError>
    where
        F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
    {
        repo_clone_with_test_hooks_for_window_in_state(state, None, request, on_frame, hooks).await
    }

    /// 在指定 `AppState` 中绑定可选窗口标签执行克隆核心入口：
    /// - 登记窗口与在途 Clone 归属，窗口异常销毁时自动取消并回收半成品；
    /// - 拦截流式 `Completed` 帧，确保后端先完成 `record_recent_repo_async` 与监听器挂载后再发送 `Completed` 帧，杜绝前端刷新读到旧书签快照。
    pub async fn repo_clone_with_sink_for_window_in_state<F>(
        state: &crate::AppState,
        window_label: Option<&str>,
        request: ipc::CloneRepoRequest,
        on_frame: F,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError>
    where
        F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
    {
        repo_clone_with_test_hooks_for_window_in_state(
            state,
            window_label,
            request,
            on_frame,
            git::cli_writer::CloneTestHooks::default(),
        )
        .await
    }

    /// 在指定 `AppState` 中克隆远端 Git 仓库核心入口（接受自定义流式帧回调，P0-06 / P2-07）
    pub async fn repo_clone_with_sink_in_state<F>(
        state: &crate::AppState,
        request: ipc::CloneRepoRequest,
        on_frame: F,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError>
    where
        F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
    {
        repo_clone_with_sink_for_window_in_state(state, None, request, on_frame).await
    }

    /// 克隆远端 Git 仓库核心入口（接受自定义流式帧回调，供 `repo_clone` 命令与既有调用方共用）
    pub async fn repo_clone_with_sink<F>(
        request: ipc::CloneRepoRequest,
        on_frame: F,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError>
    where
        F: Fn(ipc::CloneStreamFrame) + Send + Sync + 'static,
    {
        repo_clone_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
    }

    /// 在任意线程（含 Windows stderr 读取 `std::thread` 等非 Tokio 线程）安全投递在途 Clone 断连取消任务并支持可选完成确认通知，绝不触发 `tokio::spawn` panic
    pub(crate) fn dispatch_clone_disconnect_cancel_with_ack(
        rt_handle: Option<&tokio::runtime::Handle>,
        operation_id: String,
        ack_tx: Option<tokio::sync::oneshot::Sender<()>>,
    ) {
        if operation_id.trim().is_empty() {
            if let Some(tx) = ack_tx {
                let _ = tx.send(());
            }
            return;
        }
        if let Some(handle) = rt_handle {
            handle.spawn(async move {
                let _ =
                    git::cli_writer::cancel_clone(ipc::CloneCancelRequest { operation_id }).await;
                if let Some(tx) = ack_tx {
                    let _ = tx.send(());
                }
            });
            return;
        }
        let _ = std::thread::Builder::new()
            .name("turret-clone-disconnect-cancel".to_string())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(async move {
                        let _ =
                            git::cli_writer::cancel_clone(ipc::CloneCancelRequest { operation_id })
                                .await;
                    });
                }
                if let Some(tx) = ack_tx {
                    let _ = tx.send(());
                }
            });
    }

    /// 在任意线程（含 Windows stderr 读取 `std::thread` 等非 Tokio 线程）安全投递在途 Clone 断连取消任务，绝不触发 `tokio::spawn` panic
    pub(crate) fn dispatch_clone_disconnect_cancel(
        rt_handle: Option<&tokio::runtime::Handle>,
        operation_id: String,
    ) {
        dispatch_clone_disconnect_cancel_with_ack(rt_handle, operation_id, None);
    }

    /// 在指定 `AppState` 中绑定可选窗口标签通过 Tauri Channel 执行克隆（通道因窗口销毁断连时自动触发在途克隆取消回收）
    pub async fn repo_clone_for_window_in_state(
        state: &crate::AppState,
        window_label: Option<&str>,
        request: ipc::CloneRepoRequest,
        on_event: tauri::ipc::Channel<ipc::CloneStreamFrame>,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError> {
        let op_id_for_disconnect = request.operation_id.trim().to_string();
        let disconnect_cancel_triggered = Arc::new(AtomicBool::new(false));
        let disconnect_flag_cb = Arc::clone(&disconnect_cancel_triggered);
        // D-R2-P1-05：在异步入口捕获当前 Tokio Runtime Handle，供非 Tokio 进度读取线程安全跨线程投递取消任务
        let rt_handle = tokio::runtime::Handle::try_current().ok();

        repo_clone_with_sink_for_window_in_state(state, window_label, request, move |frame| {
            let is_progress = matches!(frame, ipc::CloneStreamFrame::Progress { .. });
            if on_event.send(frame).is_err()
                && is_progress
                && !op_id_for_disconnect.is_empty()
                && !disconnect_flag_cb.swap(true, Ordering::SeqCst)
            {
                dispatch_clone_disconnect_cancel(rt_handle.as_ref(), op_id_for_disconnect.clone());
            }
        })
        .await
    }

    /// 在指定 `AppState` 中通过 Tauri Channel 执行克隆（P0-06）
    pub async fn repo_clone_in_state(
        state: &crate::AppState,
        request: ipc::CloneRepoRequest,
        on_event: tauri::ipc::Channel<ipc::CloneStreamFrame>,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError> {
        repo_clone_for_window_in_state(state, None, request, on_event).await
    }

    /// 克隆远端 Git 仓库并通过 Tauri Channel 实时转发进度与终态帧（11A.3 / 11D.1 真实实现，绑定发起窗口归属）
    #[tauri::command]
    pub async fn repo_clone(
        window: tauri::WebviewWindow,
        request: ipc::CloneRepoRequest,
        on_event: tauri::ipc::Channel<ipc::CloneStreamFrame>,
    ) -> Result<ipc::CloneRepoResponse, ipc::AppError> {
        repo_clone_for_window_in_state(
            &crate::AppState::shared(),
            Some(window.label()),
            request,
            on_event,
        )
        .await
    }

    /// 取消进行中的克隆操作并汇报临时目录清理结果（11A.3 真实实现）
    #[tauri::command]
    pub async fn repo_clone_cancel(
        request: ipc::CloneCancelRequest,
    ) -> Result<ipc::CloneCancelResponse, ipc::AppError> {
        git::cli_writer::cancel_clone(request).await
    }

    /// 远程同步操作结束后仅当会话令牌仍为当前活跃会话且与目标 Watcher 代次一致时，通知对应仓库监听器同步定向 Git 元数据基线（R1-P1-11）
    pub(crate) fn notify_watcher_after_sync(
        state: &crate::AppState,
        handle: &crate::repo_manager::RepoHandle,
        session_token: &crate::repo_manager::RepoSessionToken,
    ) {
        if session_token.is_closed() || !handle.is_session_token_current(session_token) {
            return;
        }
        if let Some(watcher) = state.watcher_registry.get_watcher(handle.repo_id()) {
            if watcher.session_generation() == session_token.session_generation()
                && !watcher.session_token().is_closed()
            {
                watcher.notify_raw_paths(vec![
                    handle.git_dir().join("HEAD"),
                    handle.git_dir().join("index"),
                    handle.common_dir().join("packed-refs"),
                    handle.common_dir().join("refs"),
                ]);
            }
        }
    }

    /// 在指定 `AppState` 中执行远端 Fetch 核心入口（支持自定义流式帧回调，经单仓写队列与版本门禁串行执行，结束后按会话代次通知监听器）
    pub async fn repo_fetch_with_sink_in_state<F>(
        state: &crate::AppState,
        request: ipc::FetchRequest,
        on_frame: F,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError>
    where
        F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
    {
        ipc::validate_fetch_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_sync_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let extra_envs = handle.git_env_overrides();
        let result = git::cli_writer::fetch_remote_with_env(
            &handle,
            request,
            on_frame,
            &extra_envs,
            Some(&cancel_token),
        )
        .await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 执行远端 Fetch 核心入口（在共享 `AppState` 中运行并向自定义回调推送 `SyncStreamFrame`）
    pub async fn repo_fetch_with_sink<F>(
        request: ipc::FetchRequest,
        on_frame: F,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError>
    where
        F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
    {
        repo_fetch_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
    }

    /// 在指定 `AppState` 中通过 Tauri Channel 执行远端 Fetch
    pub async fn repo_fetch_in_state(
        state: &crate::AppState,
        request: ipc::FetchRequest,
        on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
        repo_fetch_with_sink_in_state(state, request, move |frame| {
            let _ = on_event.send(frame);
        })
        .await
    }

    /// 执行远端 Fetch 并通过 Tauri Channel 实时推送进度与前台认证等待帧（11B.4 真实实现）
    #[tauri::command]
    pub async fn repo_fetch(
        request: ipc::FetchRequest,
        on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
        repo_fetch_in_state(&crate::AppState::shared(), request, on_event).await
    }

    /// 在指定 `AppState` 中执行远端 Pull 核心入口（支持 Merge / Rebase 策略、冲突接管与流式进度回调，结束后按会话代次通知监听器）
    pub async fn repo_pull_with_sink_in_state<F>(
        state: &crate::AppState,
        request: ipc::PullRequest,
        on_frame: F,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError>
    where
        F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
    {
        ipc::validate_pull_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_sync_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let extra_envs = handle.git_env_overrides();
        let result = git::cli_writer::pull_remote_with_env(
            &handle,
            request,
            on_frame,
            &extra_envs,
            Some(&cancel_token),
        )
        .await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 执行远端 Pull 核心入口（在共享 `AppState` 中运行并向自定义回调推送 `SyncStreamFrame`）
    pub async fn repo_pull_with_sink<F>(
        request: ipc::PullRequest,
        on_frame: F,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError>
    where
        F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
    {
        repo_pull_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
    }

    /// 在指定 `AppState` 中通过 Tauri Channel 执行远端 Pull
    pub async fn repo_pull_in_state(
        state: &crate::AppState,
        request: ipc::PullRequest,
        on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
        repo_pull_with_sink_in_state(state, request, move |frame| {
            let _ = on_event.send(frame);
        })
        .await
    }

    /// 执行远端 Pull 并通过 Tauri Channel 实时推送进度与前台认证等待帧（11B.4 真实实现）
    #[tauri::command]
    pub async fn repo_pull(
        request: ipc::PullRequest,
        on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
        repo_pull_in_state(&crate::AppState::shared(), request, on_event).await
    }

    /// 在指定 `AppState` 中执行远端 Push 核心入口（支持普通 Push / `setUpstream` / 无上游 `publish` 与非快进拒推识别，结束后按会话代次通知监听器）
    pub async fn repo_push_with_sink_in_state<F>(
        state: &crate::AppState,
        request: ipc::PushRequest,
        on_frame: F,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError>
    where
        F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
    {
        ipc::validate_push_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_sync_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let extra_envs = handle.git_env_overrides();
        let result = git::cli_writer::push_remote_with_env(
            &handle,
            request,
            on_frame,
            &extra_envs,
            Some(&cancel_token),
        )
        .await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 执行远端 Push 核心入口（在共享 `AppState` 中运行并向自定义回调推送 `SyncStreamFrame`）
    pub async fn repo_push_with_sink<F>(
        request: ipc::PushRequest,
        on_frame: F,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError>
    where
        F: Fn(ipc::SyncStreamFrame) + Send + Sync + 'static,
    {
        repo_push_with_sink_in_state(&crate::AppState::shared(), request, on_frame).await
    }

    /// 在指定 `AppState` 中通过 Tauri Channel 执行远端 Push
    pub async fn repo_push_in_state(
        state: &crate::AppState,
        request: ipc::PushRequest,
        on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
        repo_push_with_sink_in_state(state, request, move |frame| {
            let _ = on_event.send(frame);
        })
        .await
    }

    /// 执行远端 Push 并通过 Tauri Channel 实时推送进度与前台认证等待帧（11B.4 真实实现）
    #[tauri::command]
    pub async fn repo_push(
        request: ipc::PushRequest,
        on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
    ) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
        repo_push_in_state(&crate::AppState::shared(), request, on_event).await
    }

    /// 在指定 `AppState` 中创建本地分支并可选立即检出（11C.1 真实实现，经单仓串行写队列执行，支持取消与写后监听通知）
    pub async fn repo_branch_create_in_state(
        state: &crate::AppState,
        request: ipc::BranchCreateRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        git::cli_writer::validate_branch_create_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let result = git::cli_writer::branch_create(&handle, request, Some(&cancel_token)).await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 创建本地分支并可选立即检出（11C.1 真实实现）
    #[tauri::command]
    pub async fn repo_branch_create(
        request: ipc::BranchCreateRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        repo_branch_create_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中安全重命名本地分支（11C.1 真实实现，仅 `-m` 不覆盖，支持取消与写后监听通知）
    pub async fn repo_branch_rename_in_state(
        state: &crate::AppState,
        request: ipc::BranchRenameRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        git::cli_writer::validate_branch_rename_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let result = git::cli_writer::branch_rename(&handle, request, Some(&cancel_token)).await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 重命名本地分支（11C.1 真实实现）
    #[tauri::command]
    pub async fn repo_branch_rename(
        request: ipc::BranchRenameRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        repo_branch_rename_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中删除本地分支（11C.1 真实实现，支持 `-d`/`-D` 与当前 HEAD 保护，支持取消与写后监听通知）
    pub async fn repo_branch_delete_in_state(
        state: &crate::AppState,
        request: ipc::BranchDeleteRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        git::cli_writer::validate_branch_delete_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let result = git::cli_writer::branch_delete(&handle, request, Some(&cancel_token)).await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 删除本地分支（11C.1 真实实现）
    #[tauri::command]
    pub async fn repo_branch_delete(
        request: ipc::BranchDeleteRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        repo_branch_delete_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中检出目标引用（11C.1 真实实现，仅允许 `Checkout` 意图，拒绝覆盖本地脏改动，支持取消与写后监听通知）
    pub async fn repo_checkout_ref_in_state(
        state: &crate::AppState,
        request: ipc::CheckoutRefRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        ipc::validate_checkout_ref_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let result = git::cli_writer::checkout_ref(&handle, request, Some(&cancel_token)).await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 检出目标引用（11C.1 真实实现）
    #[tauri::command]
    pub async fn repo_checkout_ref(
        request: ipc::CheckoutRefRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        repo_checkout_ref_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中显式合并指定源分支到当前分支（11C.1 真实实现，冲突进入 Merging 并返回 `RepoConflict`，支持取消与写后监听通知）
    pub async fn repo_merge_branch_in_state(
        state: &crate::AppState,
        request: ipc::MergeBranchRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        git::cli_writer::validate_merge_branch_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let result = git::cli_writer::merge_branch(&handle, request, Some(&cancel_token)).await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 合并指定源分支到当前分支（11C.1 真实实现）
    #[tauri::command]
    pub async fn repo_merge_branch(
        request: ipc::MergeBranchRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        repo_merge_branch_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中显式将当前分支变基至目标引用（11C.1 真实实现，冲突进入 Rebasing 并返回 `RepoConflict`，支持取消与写后监听通知）
    pub async fn repo_rebase_branch_in_state(
        state: &crate::AppState,
        request: ipc::RebaseBranchRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        git::cli_writer::validate_rebase_branch_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        let session_token = handle.session_token();
        let (cancel_token, registered) = crate::register_active_operation_token_for_session(
            &request.operation_id,
            &request.repo_id,
            Some(session_token.session_generation()),
        )?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        let result = git::cli_writer::rebase_branch(&handle, request, Some(&cancel_token)).await;
        notify_watcher_after_sync(state, &handle, &session_token);
        result
    }

    /// 将当前分支变基至目标引用（11C.1 真实实现）
    #[tauri::command]
    pub async fn repo_rebase_branch(
        request: ipc::RebaseBranchRequest,
    ) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
        repo_rebase_branch_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中只读查询单仓身份配置快照（11D.3 真实实现，仅读不写）
    pub async fn repo_get_identity_in_state(
        state: &crate::AppState,
        request: ipc::RepoIdentityRequest,
    ) -> Result<ipc::RepoIdentitySnapshot, ipc::AppError> {
        if request.repo_id.trim().is_empty() {
            return Err(AppError::invalid_input("repoId must not be empty"));
        }
        if request.repo_id.chars().any(char::is_control) {
            return Err(AppError::invalid_input(
                "repoId must not contain control characters",
            ));
        }
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::cli_writer::get_repo_identity(&handle, request).await
    }

    /// 读取单仓身份配置快照（11D.3 真实实现）
    #[tauri::command]
    pub async fn repo_get_identity(
        request: ipc::RepoIdentityRequest,
    ) -> Result<ipc::RepoIdentitySnapshot, ipc::AppError> {
        repo_get_identity_in_state(&crate::AppState::shared(), request).await
    }

    /// 在指定 `AppState` 中按白名单局部更新单仓 `--local` 身份配置（11D.3 真实实现，经单仓串行写队列执行）
    pub async fn repo_set_identity_in_state(
        state: &crate::AppState,
        request: ipc::RepoIdentityUpdateRequest,
    ) -> Result<ipc::RepoIdentityUpdateResponse, ipc::AppError> {
        ipc::validate_repo_identity_update_request(&request)?;
        let handle = state.repo_manager.get_handle(&request.repo_id)?;
        git::cli_writer::set_repo_identity(&handle, request).await
    }

    /// 按白名单局部更新单仓 `--local` 身份配置（11D.3 真实实现）
    #[tauri::command]
    pub async fn repo_set_identity(
        request: ipc::RepoIdentityUpdateRequest,
    ) -> Result<ipc::RepoIdentityUpdateResponse, ipc::AppError> {
        repo_set_identity_in_state(&crate::AppState::shared(), request).await
    }
}

/// 需要注入 Tauri 运行时 `WebviewWindow` / `AppHandle` 上下文的命令包装子模块（保持 `commands::*` 无头 Rust 签名向后兼容）
mod tauri_commands {
    use tauri::Manager;

    use crate::ipc;

    /// Tauri 生产入口：同步捕获调用方窗口标签并在共享 `AppState` 中执行同仓聚焦与窗口切仓（P1-03）
    #[tauri::command]
    pub async fn repo_open(
        window: tauri::WebviewWindow,
        path: String,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        let caller_label = window.label().to_string();
        let app_handle = window.app_handle().clone();
        let state = crate::AppState::shared();
        crate::commands::repo_open_in_state(&state, path, Some(&caller_label), Some(&app_handle))
            .await
    }

    /// Tauri 生产入口：同步捕获调用方窗口标签并分发动作指令（覆盖 P1-03 `file.open_repo` 与 P1-04 `window.bound_repo_snapshot`）
    #[tauri::command]
    pub async fn action_dispatch(
        window: tauri::WebviewWindow,
        action_id: String,
        repo_id: Option<String>,
    ) -> Result<Option<serde_json::Value>, ipc::AppError> {
        let caller_label = window.label().to_string();
        let app_handle = window.app_handle().clone();
        let state = crate::AppState::shared();
        crate::commands::action_dispatch_in_state(
            &state,
            action_id,
            repo_id,
            Some(&caller_label),
            Some(&app_handle),
        )
        .await
    }

    /// Tauri 生产入口：注入可信 `AppHandle` 执行两阶段聚焦或新建仓库窗口（P1-01）
    #[tauri::command]
    pub async fn window_focus_or_open_repo(
        app: tauri::AppHandle,
        request: ipc::WindowFocusRequest,
    ) -> Result<ipc::WindowFocusResponse, ipc::AppError> {
        let state = crate::AppState::shared();
        crate::commands::window_focus_or_open_repo_in_state(&state, request, Some(&app)).await
    }
}

/// 单一权威 IPC 命令表宏：由唯一列表同时生成 `REGISTERED_IPC_COMMANDS` 与 `tauri::generate_handler!`
macro_rules! with_ipc_commands {
    ($callback:ident) => {
        $callback! {
            commands::ping => ping,
            commands::app_bootstrap => app_bootstrap,
            tauri_commands::repo_open => repo_open,
            commands::repo_get_snapshot => repo_get_snapshot,
            commands::repo_stage_paths => repo_stage_paths,
            commands::repo_unstage_paths => repo_unstage_paths,
            commands::repo_commit => repo_commit,
            commands::repo_get_diff => repo_get_diff,
            commands::ai_generate_commit_message => ai_generate_commit_message,
            commands::ai_cancel_generation => ai_cancel_generation,
            commands::layout_save => layout_save,
            commands::layout_load => layout_load,
            tauri_commands::action_dispatch => action_dispatch,
            commands::repo_close => repo_close,
            commands::bookmarks_list => bookmarks_list,
            commands::bookmarks_mutate => bookmarks_mutate,
            tauri_commands::window_focus_or_open_repo => window_focus_or_open_repo,
            commands::repo_list_refs => repo_list_refs,
            commands::repo_list_history => repo_list_history,
            commands::repo_get_commit_detail => repo_get_commit_detail,
            commands::repo_get_amend_baseline => repo_get_amend_baseline,
            commands::repo_init => repo_init,
            commands::repo_clone => repo_clone,
            commands::repo_clone_cancel => repo_clone_cancel,
            commands::repo_fetch => repo_fetch,
            commands::repo_pull => repo_pull,
            commands::repo_push => repo_push,
            commands::repo_branch_create => repo_branch_create,
            commands::repo_branch_rename => repo_branch_rename,
            commands::repo_branch_delete => repo_branch_delete,
            commands::repo_checkout_ref => repo_checkout_ref,
            commands::repo_merge_branch => repo_merge_branch,
            commands::repo_rebase_branch => repo_rebase_branch,
            commands::repo_get_identity => repo_get_identity,
            commands::repo_set_identity => repo_set_identity
        }
    };
}

macro_rules! define_registered_ipc_commands {
    ($($module:ident :: $cmd:ident => $name:ident),* $(,)?) => {
        /// 与 `tauri::generate_handler!` 及 `tests/fixtures/contracts/ipc-commands.json` 严格对齐的单一权威命令全集
        pub const REGISTERED_IPC_COMMANDS: &[&str] = &[$(stringify!($name)),*];
    };
}

macro_rules! build_tauri_invoke_handler {
    ($($module:ident :: $cmd:ident => $name:ident),* $(,)?) => {
        tauri::generate_handler![$($module::$cmd),*]
    };
}

with_ipc_commands!(define_registered_ipc_commands);

// 按函数名显式重导出全部 35 个已注册命令及测试辅助入口以保持 crate root 调用兼容，避免通配重导出命令宏引发冲突
pub use commands::{
    action_dispatch, ai_cancel_generation, ai_generate_commit_message,
    ai_generate_commit_message_production_with_keychain,
    ai_generate_commit_message_production_with_keychain_and_window,
    ai_generate_commit_message_with_fallible_sink, ai_generate_commit_message_with_sink,
    app_bootstrap, bookmarks_list, bookmarks_mutate, layout_load, layout_save, ping,
    repo_branch_create, repo_branch_delete, repo_branch_rename, repo_checkout_ref, repo_clone,
    repo_clone_cancel, repo_clone_with_sink, repo_close, repo_commit, repo_commit_with_hook_sink,
    repo_fetch, repo_fetch_with_sink, repo_get_amend_baseline, repo_get_commit_detail,
    repo_get_diff, repo_get_identity, repo_get_snapshot, repo_init, repo_list_history,
    repo_list_refs, repo_merge_branch, repo_open, repo_pull, repo_pull_with_sink, repo_push,
    repo_push_with_sink, repo_rebase_branch, repo_set_identity, repo_stage_paths,
    repo_unstage_paths, window_focus_or_open_repo,
};
pub use repo_manager::{RepoSnapshotUpdatedEvent, REPO_SNAPSHOT_UPDATED_EVENT};
pub use watcher::RepoWatcherRegistry;

/// 受限二进制图片预览协议名称（不新增 IPC 命令）
pub const TURRET_PREVIEW_SCHEME: &str = "turret-preview";

/// `turret-preview` 受限预览协议解析响应结构（供 Tauri 协议处理器与非 GUI 集成测试共用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewProtocolResponse {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn is_trusted_preview_origin(origin: &str) -> bool {
    let trimmed = origin.trim().trim_end_matches('/');
    matches!(
        trimmed,
        "tauri://localhost"
            | "http://tauri.localhost"
            | "https://tauri.localhost"
            | "http://localhost:1420"
            | "http://127.0.0.1:1420"
    )
}

fn decode_hex_nibble_byte(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_strict(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("查询参数包含截断的百分号编码".to_string());
            }
            let hi = decode_hex_nibble_byte(bytes[i + 1])
                .ok_or_else(|| "查询参数百分号编码包含非法十六进制字符".to_string())?;
            let lo = decode_hex_nibble_byte(bytes[i + 2])
                .ok_or_else(|| "查询参数百分号编码包含非法十六进制字符".to_string())?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return Err("查询参数不允许包含 NUL 字节".to_string());
            }
            out.push(decoded);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err("查询参数不允许包含 NUL 字节".to_string());
            }
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "查询参数解码后不是有效 UTF-8 文本".to_string())
}

fn extract_preview_query(uri: &str) -> Result<&str, String> {
    let without_fragment = uri.split('#').next().unwrap_or(uri);
    let (before_query, query) = without_fragment
        .split_once('?')
        .ok_or_else(|| "预览请求缺少必填查询参数".to_string())?;

    let path = if let Some((scheme, rest)) = before_query.split_once("://") {
        let (authority, path_part) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if scheme.eq_ignore_ascii_case(TURRET_PREVIEW_SCHEME) {
            if !authority.is_empty()
                && !authority.eq_ignore_ascii_case("localhost")
                && !authority.eq_ignore_ascii_case("turret-preview.localhost")
            {
                return Err(format!("不支持的预览协议主机: '{authority}'"));
            }
        } else if (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && authority.eq_ignore_ascii_case("turret-preview.localhost")
        {
            // Windows WebView2 映射的本地自定义协议主机
        } else {
            return Err(format!(
                "不支持的预览请求协议或来源: '{scheme}://{authority}'"
            ));
        }
        path_part
    } else if before_query.starts_with('/') {
        before_query
    } else {
        return Err("非法预览请求 URI 格式".to_string());
    };

    if path != "/image" {
        return Err(format!("不支持的预览路径（仅允许 /image）: '{path}'"));
    }
    Ok(query)
}

fn parse_preview_diff_basis(raw: &str) -> Result<ipc::DiffBasis, String> {
    match raw {
        "Unstaged" => Ok(ipc::DiffBasis::Unstaged),
        "Staged" => Ok(ipc::DiffBasis::Staged),
        "Commit" => Ok(ipc::DiffBasis::Commit),
        other => Err(format!("非法的 diff basis 参数: '{other}'")),
    }
}

fn build_preview_error_response(
    status: u16,
    message: &str,
    trusted_origin: Option<&str>,
) -> PreviewProtocolResponse {
    let mut headers = vec![
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Cache-Control".to_string(), "no-store".to_string()),
        (
            "Content-Security-Policy".to_string(),
            "default-src 'none'; sandbox".to_string(),
        ),
    ];
    if let Some(origin) = trusted_origin {
        headers.push((
            "Access-Control-Allow-Origin".to_string(),
            origin.to_string(),
        ));
        headers.push(("Vary".to_string(), "Origin".to_string()));
    }
    PreviewProtocolResponse {
        status,
        content_type: "text/plain; charset=utf-8".to_string(),
        headers,
        body: ipc::sanitize_diagnostic(message).into_bytes(),
    }
}

/// 解析并响应 `turret-preview` 受限二进制预览协议请求（校验 Origin、方法、路径、查询参数、repoId、basis、版本、侧别、指纹与句柄身份）
pub fn resolve_turret_preview_uri(
    method: &str,
    uri: &str,
    origin: Option<&str>,
) -> PreviewProtocolResponse {
    let trusted_origin = match origin.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_origin) => {
            if is_trusted_preview_origin(raw_origin) {
                Some(raw_origin)
            } else {
                return build_preview_error_response(403, "拒绝来自不受信任源的图片预览访问", None);
            }
        }
        None => None,
    };

    if method.eq_ignore_ascii_case("OPTIONS") {
        let Some(origin_val) = trusted_origin else {
            return build_preview_error_response(403, "预检请求缺少受信任 Origin 头", None);
        };
        return PreviewProtocolResponse {
            status: 204,
            content_type: "text/plain; charset=utf-8".to_string(),
            headers: vec![
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("Cache-Control".to_string(), "no-store".to_string()),
                (
                    "Access-Control-Allow-Origin".to_string(),
                    origin_val.to_string(),
                ),
                (
                    "Access-Control-Allow-Methods".to_string(),
                    "GET, OPTIONS".to_string(),
                ),
                ("Vary".to_string(), "Origin".to_string()),
            ],
            body: Vec::new(),
        };
    }

    if !method.eq_ignore_ascii_case("GET") {
        return build_preview_error_response(
            400,
            "turret-preview 协议仅允许 GET 请求",
            trusted_origin,
        );
    }

    let query = match extract_preview_query(uri) {
        Ok(parsed) => parsed,
        Err(err) => return build_preview_error_response(400, &err, trusted_origin),
    };

    let mut params: HashMap<String, String> = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((raw_k, raw_v)) = pair.split_once('=') else {
            return build_preview_error_response(
                400,
                "查询参数格式非法（缺少 '=' 分隔符）",
                trusted_origin,
            );
        };
        let key = match percent_decode_strict(raw_k) {
            Ok(k) if !k.is_empty() => k,
            Ok(_) => {
                return build_preview_error_response(400, "查询参数键名不能为空", trusted_origin)
            }
            Err(err) => return build_preview_error_response(400, &err, trusted_origin),
        };
        let value = match percent_decode_strict(raw_v) {
            Ok(v) => v,
            Err(err) => return build_preview_error_response(400, &err, trusted_origin),
        };
        if params.insert(key, value).is_some() {
            return build_preview_error_response(
                400,
                "查询参数包含重复键名，已拒绝",
                trusted_origin,
            );
        }
    }

    let require_param = |name: &str| -> Result<String, PreviewProtocolResponse> {
        params
            .get(name)
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .ok_or_else(|| {
                build_preview_error_response(
                    400,
                    &format!("预览请求缺少必填查询参数 '{name}'"),
                    trusted_origin,
                )
            })
    };

    let handle = match require_param("handle") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let repo_id = match require_param("repoId") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let basis_raw = match require_param("basis") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let basis = match parse_preview_diff_basis(&basis_raw) {
        Ok(v) => v,
        Err(err) => return build_preview_error_response(400, &err, trusted_origin),
    };
    let state_version_raw = match require_param("stateVersion") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let state_version = match state_version_raw.parse::<u64>() {
        Ok(v) if v > 0 => v,
        _ => {
            return build_preview_error_response(
                400,
                "查询参数 stateVersion 必须为正整数",
                trusted_origin,
            )
        }
    };
    let index_version_raw = match require_param("indexVersion") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let index_version = match index_version_raw.parse::<u64>() {
        Ok(v) if v > 0 => v,
        _ => {
            return build_preview_error_response(
                400,
                "查询参数 indexVersion 必须为正整数",
                trusted_origin,
            )
        }
    };
    let side = match require_param("side") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let fingerprint = match require_param("fingerprint") {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    match crate::git::reader::resolve_image_preview_handle_strict(
        &handle,
        &repo_id,
        basis,
        state_version,
        index_version,
        &side,
        &fingerprint,
    ) {
        Ok(payload) => {
            let mut headers = vec![
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("Cache-Control".to_string(), "no-store".to_string()),
                (
                    "Content-Security-Policy".to_string(),
                    "default-src 'none'; sandbox".to_string(),
                ),
            ];
            if let Some(origin_val) = trusted_origin {
                headers.push((
                    "Access-Control-Allow-Origin".to_string(),
                    origin_val.to_string(),
                ));
                headers.push(("Vary".to_string(), "Origin".to_string()));
            }
            PreviewProtocolResponse {
                status: 200,
                content_type: payload.mime_type,
                headers,
                body: payload.bytes,
            }
        }
        Err(err) => {
            let reason = err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str);
            let status = match reason {
                Some("invalid_preview_params") => 400,
                Some("preview_forbidden_mismatch") | Some("preview_size_exceeded") => 403,
                Some("preview_not_found_or_expired") | Some("preview_version_mismatch") => 404,
                _ => match err.code {
                    ipc::AppErrorCode::InvalidInput => 400,
                    ipc::AppErrorCode::StaleState => 404,
                    _ => 403,
                },
            };
            build_preview_error_response(status, &err.message, trusted_origin)
        }
    }
}

fn handle_turret_preview_protocol_request(
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    let method = request.method().as_str();
    let uri = request.uri().to_string();
    let origin = request
        .headers()
        .get(tauri::http::header::ORIGIN)
        .and_then(|val| val.to_str().ok());
    let resolved = resolve_turret_preview_uri(method, &uri, origin);

    let mut builder = tauri::http::Response::builder()
        .status(resolved.status)
        .header(
            tauri::http::header::CONTENT_TYPE,
            resolved.content_type.as_str(),
        );
    for (name, value) in &resolved.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder.body(resolved.body).unwrap_or_else(|_| {
        let mut fallback = tauri::http::Response::new(Vec::new());
        *fallback.status_mut() = tauri::http::StatusCode::INTERNAL_SERVER_ERROR;
        fallback
    })
}

/// 原生菜单条目类型（严格区分系统原生编辑/窗口预设项、自定义动作项、可勾选动作项、分隔线与嵌套子菜单）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeMenuEntryKind {
    Action,
    CheckableAction { default_checked: bool },
    PredefinedUndo,
    PredefinedRedo,
    PredefinedCut,
    PredefinedCopy,
    PredefinedPaste,
    PredefinedSelectAll,
    PredefinedMinimize,
    PredefinedCloseWindow,
    PredefinedQuit,
    Separator,
    Submenu(NativeMenuGroup),
}

/// 原生菜单单项定义（与 `tests/fixtures/contracts/actions-expected.json` 43 项动作目录同源）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuEntry {
    pub id: Option<String>,
    pub title: String,
    pub enabled: bool,
    pub accelerator: Option<String>,
    pub kind: NativeMenuEntryKind,
}

/// 原生子菜单分组定义
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuGroup {
    pub title: String,
    pub entries: Vec<NativeMenuEntry>,
}

/// 跨平台原生菜单完整规范（按运行时 `PlatformTarget` 区分 macOS / Windows 菜单树，零平台 `#[cfg]` 分支）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuSpec {
    pub target: crate::platform::PlatformTarget,
    pub groups: Vec<NativeMenuGroup>,
}

impl NativeMenuSpec {
    /// 递归收集菜单规范中的全部动作 ID（保持顺序，供双端菜单契约测试校验）
    pub fn collect_action_ids(&self) -> Vec<String> {
        fn collect_group(group: &NativeMenuGroup, out: &mut Vec<String>) {
            for entry in &group.entries {
                if let Some(ref id) = entry.id {
                    out.push(id.clone());
                }
                if let NativeMenuEntryKind::Submenu(ref sub) = entry.kind {
                    collect_group(sub, out);
                }
            }
        }
        let mut ids = Vec::new();
        for group in &self.groups {
            collect_group(group, &mut ids);
        }
        ids
    }
}

fn menu_action_item(
    id: &str,
    title: &str,
    enabled: bool,
    accelerator: Option<&str>,
) -> NativeMenuEntry {
    NativeMenuEntry {
        id: Some(id.to_string()),
        title: title.to_string(),
        enabled,
        accelerator: accelerator.map(ToString::to_string),
        kind: NativeMenuEntryKind::Action,
    }
}

fn menu_check_item(
    id: &str,
    title: &str,
    enabled: bool,
    default_checked: bool,
    accelerator: Option<&str>,
) -> NativeMenuEntry {
    NativeMenuEntry {
        id: Some(id.to_string()),
        title: title.to_string(),
        enabled,
        accelerator: accelerator.map(ToString::to_string),
        kind: NativeMenuEntryKind::CheckableAction { default_checked },
    }
}

fn menu_predefined_item(
    id: &str,
    title: &str,
    accelerator: Option<&str>,
    kind: NativeMenuEntryKind,
) -> NativeMenuEntry {
    NativeMenuEntry {
        id: Some(id.to_string()),
        title: title.to_string(),
        enabled: true,
        accelerator: accelerator.map(ToString::to_string),
        kind,
    }
}

fn menu_separator() -> NativeMenuEntry {
    NativeMenuEntry {
        id: None,
        title: String::new(),
        enabled: true,
        accelerator: None,
        kind: NativeMenuEntryKind::Separator,
    }
}

/// 按目标桌面平台构建完整原生菜单树（严格覆盖 `actions-expected.json` 全部 43 项动作；未交付波次项置灰禁用）
pub fn build_native_menu_spec(target: crate::platform::PlatformTarget) -> NativeMenuSpec {
    let is_mac = matches!(target, crate::platform::PlatformTarget::MacOs);
    let mut groups = Vec::with_capacity(9);

    if is_mac {
        groups.push(NativeMenuGroup {
            title: "Turret".to_string(),
            entries: vec![
                menu_action_item("app.about", "About Turret", true, None),
                menu_separator(),
                menu_action_item("app.settings", "Settings...", true, Some("Cmd+Comma")),
                menu_separator(),
                menu_predefined_item(
                    "app.quit",
                    "Quit Turret",
                    Some("Cmd+Q"),
                    NativeMenuEntryKind::PredefinedQuit,
                ),
            ],
        });
    }

    let mut file_entries = vec![
        menu_action_item(
            "repo.open_quickly",
            "Open Quickly...",
            true,
            Some(if is_mac { "Cmd+Shift+O" } else { "Ctrl+O" }),
        ),
        menu_action_item(
            "file.open_repo",
            "Open Repository...",
            true,
            Some(if is_mac { "Cmd+O" } else { "Ctrl+Shift+O" }),
        ),
        menu_action_item(
            "file.clone_repo",
            "Clone Repository...",
            true,
            Some(if is_mac {
                "Cmd+Shift+N"
            } else {
                "Ctrl+Shift+N"
            }),
        ),
        menu_action_item(
            "file.init_repo",
            "New Local Repository...",
            false,
            Some(if is_mac { "Cmd+Alt+N" } else { "Ctrl+Alt+N" }),
        ),
    ];
    if !is_mac {
        file_entries.push(menu_separator());
        file_entries.push(menu_action_item(
            "app.settings",
            "Settings...",
            true,
            Some("Ctrl+Comma"),
        ));
    }
    file_entries.push(menu_separator());
    file_entries.push(menu_predefined_item(
        "file.close_window",
        "Close Window",
        Some(if is_mac { "Cmd+W" } else { "Ctrl+W" }),
        NativeMenuEntryKind::PredefinedCloseWindow,
    ));
    if !is_mac {
        file_entries.push(menu_predefined_item(
            "app.quit",
            "Exit",
            Some("Alt+F4"),
            NativeMenuEntryKind::PredefinedQuit,
        ));
    }
    groups.push(NativeMenuGroup {
        title: "File".to_string(),
        entries: file_entries,
    });

    groups.push(NativeMenuGroup {
        title: "Edit".to_string(),
        entries: vec![
            menu_predefined_item(
                "edit.undo",
                "Undo",
                Some(if is_mac { "Cmd+Z" } else { "Ctrl+Z" }),
                NativeMenuEntryKind::PredefinedUndo,
            ),
            menu_predefined_item(
                "edit.redo",
                "Redo",
                Some(if is_mac { "Cmd+Shift+Z" } else { "Ctrl+Y" }),
                NativeMenuEntryKind::PredefinedRedo,
            ),
            menu_separator(),
            menu_predefined_item(
                "edit.cut",
                "Cut",
                Some(if is_mac { "Cmd+X" } else { "Ctrl+X" }),
                NativeMenuEntryKind::PredefinedCut,
            ),
            menu_predefined_item(
                "edit.copy",
                "Copy",
                Some(if is_mac { "Cmd+C" } else { "Ctrl+C" }),
                NativeMenuEntryKind::PredefinedCopy,
            ),
            menu_predefined_item(
                "edit.paste",
                "Paste",
                Some(if is_mac { "Cmd+V" } else { "Ctrl+V" }),
                NativeMenuEntryKind::PredefinedPaste,
            ),
            menu_predefined_item(
                "edit.select_all",
                "Select All",
                Some(if is_mac { "Cmd+A" } else { "Ctrl+A" }),
                NativeMenuEntryKind::PredefinedSelectAll,
            ),
        ],
    });

    let diff_submenu = NativeMenuGroup {
        title: "Diff".to_string(),
        entries: vec![
            menu_check_item(
                "view.diff_unified",
                "Unified",
                true,
                true,
                Some(if is_mac { "Cmd+Alt+1" } else { "Ctrl+Alt+1" }),
            ),
            menu_check_item(
                "view.diff_split",
                "Split",
                false,
                false,
                Some(if is_mac { "Cmd+Alt+2" } else { "Ctrl+Alt+2" }),
            ),
            menu_separator(),
            menu_check_item(
                "view.ignore_whitespace",
                "Ignore Whitespace",
                true,
                false,
                Some(if is_mac { "Cmd+Alt+W" } else { "Ctrl+Alt+W" }),
            ),
        ],
    };

    groups.push(NativeMenuGroup {
        title: "View".to_string(),
        entries: vec![
            menu_check_item(
                "view.working_copy",
                "Working Copy",
                true,
                true,
                Some(if is_mac { "Cmd+1" } else { "Ctrl+1" }),
            ),
            menu_check_item(
                "view.history",
                "History",
                false,
                false,
                Some(if is_mac { "Cmd+2" } else { "Ctrl+2" }),
            ),
            menu_check_item(
                "view.stashes",
                "Stashes",
                false,
                false,
                Some(if is_mac { "Cmd+3" } else { "Ctrl+3" }),
            ),
            menu_separator(),
            NativeMenuEntry {
                id: None,
                title: "Diff".to_string(),
                enabled: true,
                accelerator: None,
                kind: NativeMenuEntryKind::Submenu(diff_submenu),
            },
            menu_separator(),
            menu_check_item(
                "view.toggle_sidebar",
                "Toggle Sidebar",
                true,
                true,
                Some(if is_mac { "Cmd+Alt+S" } else { "Ctrl+Alt+S" }),
            ),
            menu_action_item(
                "app.quick_actions",
                "Quick Actions...",
                false,
                Some(if is_mac { "Cmd+Shift+A" } else { "Alt+Shift+A" }),
            ),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Repository".to_string(),
        entries: vec![
            menu_action_item(
                "working_copy.stage_all",
                "Stage All",
                true,
                Some(if is_mac {
                    "Cmd+Shift+E"
                } else {
                    "Ctrl+Shift+A"
                }),
            ),
            menu_action_item(
                "working_copy.unstage_all",
                "Unstage All",
                true,
                Some(if is_mac {
                    "Cmd+Shift+U"
                } else {
                    "Ctrl+Shift+U"
                }),
            ),
            // Space 仅在文件列表焦点生效，绝不注册全局菜单加速器以免抢占文本输入空格键
            menu_action_item(
                "working_copy.toggle_stage_selected",
                "Stage / Unstage Selected",
                true,
                None,
            ),
            menu_separator(),
            menu_action_item(
                "repo.refresh",
                "Refresh",
                true,
                Some(if is_mac { "Cmd+R" } else { "F5" }),
            ),
            menu_action_item(
                "repo.commit",
                "Commit",
                true,
                Some(if is_mac { "Cmd+Enter" } else { "Ctrl+Enter" }),
            ),
            menu_action_item(
                "composer.ai_generate",
                "Generate Commit Message with AI",
                true,
                Some(if is_mac {
                    "Cmd+Shift+G"
                } else {
                    "Ctrl+Shift+G"
                }),
            ),
            menu_check_item(
                "repo.amend_toggle",
                "Amend Last Commit",
                false,
                false,
                Some(if is_mac {
                    "Cmd+Shift+M"
                } else {
                    "Ctrl+Shift+M"
                }),
            ),
            menu_action_item(
                "repo.stash_save",
                "Save Stash...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+S"
                } else {
                    "Ctrl+Shift+S"
                }),
            ),
            menu_separator(),
            menu_action_item("repo.operation_continue", "Continue Operation", true, None),
            menu_action_item("repo.operation_skip", "Skip Current Step", true, None),
            menu_action_item("repo.operation_abort", "Abort Operation", true, None),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Branch".to_string(),
        entries: vec![
            menu_action_item(
                "branch.new",
                "New Branch...",
                false,
                Some(if is_mac { "Cmd+B" } else { "Ctrl+B" }),
            ),
            menu_action_item(
                "branch.checkout",
                "Checkout...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+B"
                } else {
                    "Ctrl+Shift+B"
                }),
            ),
            menu_separator(),
            menu_action_item(
                "tag.new",
                "New Tag...",
                false,
                Some(if is_mac { "Cmd+T" } else { "Ctrl+T" }),
            ),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Remote".to_string(),
        entries: vec![
            menu_action_item(
                "remote.fetch",
                "Fetch",
                false,
                Some(if is_mac { "Cmd+Alt+F" } else { "Ctrl+Alt+F" }),
            ),
            menu_action_item(
                "remote.pull",
                "Pull...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+L"
                } else {
                    "Ctrl+Shift+L"
                }),
            ),
            menu_action_item(
                "remote.push",
                "Push...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+P"
                } else {
                    "Ctrl+Shift+P"
                }),
            ),
            menu_separator(),
            menu_action_item("remote.manage", "Manage Remotes...", false, None),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Window".to_string(),
        entries: vec![
            menu_predefined_item(
                "window.minimize",
                "Minimize",
                if is_mac { Some("Cmd+M") } else { None },
                NativeMenuEntryKind::PredefinedMinimize,
            ),
            menu_action_item(
                "window.bookmarks",
                "Bookmarks",
                true,
                Some(if is_mac { "Cmd+0" } else { "Ctrl+0" }),
            ),
        ],
    });

    let mut help_entries = vec![menu_action_item(
        "help.documentation",
        "Turret Documentation",
        true,
        None,
    )];
    if !is_mac {
        help_entries.push(menu_separator());
        help_entries.push(menu_action_item("app.about", "About Turret", true, None));
    }
    groups.push(NativeMenuGroup {
        title: "Help".to_string(),
        entries: help_entries,
    });

    NativeMenuSpec { target, groups }
}

fn build_tauri_submenu(
    app: &tauri::AppHandle,
    group: &NativeMenuGroup,
) -> tauri::Result<tauri::menu::Submenu<tauri::Wry>> {
    use tauri::menu::{CheckMenuItem, MenuItem, PredefinedMenuItem, SubmenuBuilder};

    let mut builder = SubmenuBuilder::new(app, group.title.as_str());
    for entry in &group.entries {
        let title = entry.title.as_str();
        match &entry.kind {
            NativeMenuEntryKind::Separator => {
                builder = builder.separator();
            }
            NativeMenuEntryKind::Submenu(child_group) => {
                let child = build_tauri_submenu(app, child_group)?;
                builder = builder.item(&child);
            }
            NativeMenuEntryKind::Action => {
                let id = entry.id.as_deref().unwrap_or(title);
                let item = match MenuItem::with_id(
                    app,
                    id,
                    title,
                    entry.enabled,
                    entry.accelerator.as_deref(),
                ) {
                    Ok(item) => item,
                    Err(_) => MenuItem::with_id(app, id, title, entry.enabled, None::<&str>)?,
                };
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::CheckableAction { default_checked } => {
                let id = entry.id.as_deref().unwrap_or(title);
                let item = match CheckMenuItem::with_id(
                    app,
                    id,
                    title,
                    entry.enabled,
                    *default_checked,
                    entry.accelerator.as_deref(),
                ) {
                    Ok(item) => item,
                    Err(_) => CheckMenuItem::with_id(
                        app,
                        id,
                        title,
                        entry.enabled,
                        *default_checked,
                        None::<&str>,
                    )?,
                };
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedUndo => {
                let item = PredefinedMenuItem::undo(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedRedo => {
                let item = PredefinedMenuItem::redo(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedCut => {
                let item = PredefinedMenuItem::cut(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedCopy => {
                let item = PredefinedMenuItem::copy(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedPaste => {
                let item = PredefinedMenuItem::paste(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedSelectAll => {
                let item = PredefinedMenuItem::select_all(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedMinimize => {
                let item = PredefinedMenuItem::minimize(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedCloseWindow => {
                let item = PredefinedMenuItem::close_window(app, Some(title))?;
                builder = builder.item(&item);
            }
            NativeMenuEntryKind::PredefinedQuit => {
                let item = PredefinedMenuItem::quit(app, Some(title))?;
                builder = builder.item(&item);
            }
        }
    }
    builder.build()
}

/// 基于当前运行平台构建真实 Tauri v2 原生应用菜单栏
pub fn build_native_app_menu(
    app: &tauri::AppHandle,
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let spec = build_native_menu_spec(crate::platform::current_platform());
    let mut menu_builder = tauri::menu::MenuBuilder::new(app);
    for group in &spec.groups {
        let submenu = build_tauri_submenu(app, group)?;
        menu_builder = menu_builder.item(&submenu);
    }
    menu_builder.build()
}

/// 默认主窗口标签
const DEFAULT_MAIN_WINDOW_LABEL: &str = "main";

/// 单个原生菜单项的同步启用与勾选状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuItemSyncState {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// 按窗口维护的原生菜单上下文缓存（记录活跃仓库、选择代次及菜单项启用/勾选态）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowMenuContext {
    pub repo_id: Option<String>,
    pub selection_epoch: Option<u64>,
    #[serde(default)]
    pub items: HashMap<String, MenuItemSyncState>,
}

impl WindowMenuContext {
    /// 查询目标动作在当前窗口菜单缓存中是否被明确标记为禁用
    pub fn is_action_explicitly_disabled(&self, action_id: &str) -> bool {
        self.items
            .get(action_id)
            .is_some_and(|state| !state.enabled)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MenuSyncItemPayload {
    id: String,
    enabled: bool,
    #[serde(default)]
    checked: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MenuSyncPayload {
    #[serde(default)]
    window_label: Option<String>,
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    selection_epoch: Option<u64>,
    #[serde(default)]
    items: Vec<MenuSyncItemPayload>,
}

fn shared_window_menu_contexts() -> &'static StdMutex<HashMap<String, WindowMenuContext>> {
    static CONTEXTS: OnceLock<StdMutex<HashMap<String, WindowMenuContext>>> = OnceLock::new();
    CONTEXTS.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// 读取指定窗口标签缓存的 `WindowMenuContext` 快照
pub fn get_window_menu_context(window_label: &str) -> Option<WindowMenuContext> {
    let label = window_label.trim();
    if label.is_empty() {
        return None;
    }
    lock_mutex(shared_window_menu_contexts())
        .get(label)
        .cloned()
}

/// 清理指定窗口或全部窗口的 `WindowMenuContext` 缓存
pub fn clear_window_menu_context(window_label: Option<&str>) {
    let mut guard = lock_mutex(shared_window_menu_contexts());
    match window_label {
        Some(raw) => {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                guard.remove(trimmed);
            }
        }
        None => {
            guard.clear();
        }
    }
}

/// 解析 `menu.sync:<json>` 载荷并实时更新对应窗口的 `WindowMenuContext` 缓存
pub fn sync_window_menu_context_json(
    raw_json: &str,
    outer_repo_id: Option<&str>,
) -> Result<(String, WindowMenuContext), ipc::AppError> {
    let payload_str = raw_json.trim();
    if payload_str.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "menu.sync requires a non-empty JSON payload",
        ));
    }

    let raw_value: serde_json::Value = serde_json::from_str(payload_str).map_err(|err| {
        ipc::AppError::invalid_input(format!(
            "Invalid menu.sync JSON payload: {}",
            ipc::sanitize_diagnostic(&err.to_string())
        ))
    })?;
    let has_repo_id_key = raw_value
        .as_object()
        .is_some_and(|obj| obj.contains_key("repoId"));

    let parsed: MenuSyncPayload = serde_json::from_value(raw_value).map_err(|err| {
        ipc::AppError::invalid_input(format!(
            "Invalid menu.sync JSON payload: {}",
            ipc::sanitize_diagnostic(&err.to_string())
        ))
    })?;

    let window_label = match parsed.window_label {
        None => DEFAULT_MAIN_WINDOW_LABEL.to_string(),
        Some(raw_label) => {
            let trimmed = raw_label.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                return Err(ipc::AppError::invalid_input(
                    "menu.sync windowLabel must be non-empty and contain no control characters",
                ));
            }
            trimmed.to_string()
        }
    };

    let mut validated_items = Vec::with_capacity(parsed.items.len());
    for item in parsed.items {
        let id = item.id.trim();
        if id.is_empty() || id.chars().any(char::is_control) {
            return Err(ipc::AppError::invalid_input(
                "menu.sync item id must be non-empty and contain no control characters",
            ));
        }
        validated_items.push((
            id.to_string(),
            MenuItemSyncState {
                enabled: item.enabled,
                checked: item.checked,
            },
        ));
    }

    let next_repo_id = if has_repo_id_key {
        normalize_layout_repo_id(parsed.repo_id.as_deref())
    } else {
        normalize_layout_repo_id(outer_repo_id)
    };

    let mut guard = lock_mutex(shared_window_menu_contexts());
    let entry = guard.entry(window_label.clone()).or_default();

    // P1-10：拒绝 selectionEpoch 回退（或在已建立非零代次后省略 selectionEpoch）的过期同步，绝不污染当前缓存
    if let Some(current_epoch) = entry.selection_epoch {
        match parsed.selection_epoch {
            Some(incoming_epoch) if incoming_epoch < current_epoch => {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝过期 menu.sync 同步：窗口 '{window_label}' 当前 selectionEpoch={current_epoch}，收到回退代次 {incoming_epoch}"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "stale_selection_epoch",
                    "windowLabel": window_label,
                    "latestSelectionEpoch": current_epoch,
                    "incomingSelectionEpoch": incoming_epoch,
                })));
            }
            None if current_epoch > 0 => {
                return Err(ipc::AppError::stale_state(
                    format!(
                        "拒绝缺少 selectionEpoch 的 menu.sync 同步：窗口 '{window_label}' 当前 selectionEpoch={current_epoch}"
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "stale_selection_epoch",
                    "windowLabel": window_label,
                    "latestSelectionEpoch": current_epoch,
                    "incomingSelectionEpoch": serde_json::Value::Null,
                })));
            }
            _ => {}
        }
    }

    if entry.repo_id != next_repo_id {
        entry.items.clear();
    }
    entry.repo_id = next_repo_id;
    if let Some(epoch) = parsed.selection_epoch {
        entry.selection_epoch = Some(epoch);
    }
    for (id, state) in validated_items {
        entry.items.insert(id, state);
    }
    Ok((window_label, entry.clone()))
}

fn sync_tauri_menu_items_recursive(
    items: &[tauri::menu::MenuItemKind<tauri::Wry>],
    updates: &HashMap<String, MenuItemSyncState>,
) {
    for kind in items {
        match kind {
            tauri::menu::MenuItemKind::Submenu(submenu) => {
                if let Ok(children) = submenu.items() {
                    sync_tauri_menu_items_recursive(&children, updates);
                }
            }
            tauri::menu::MenuItemKind::MenuItem(item) => {
                let id: &str = item.id().as_ref();
                if let Some(state) = updates.get(id) {
                    let _ = item.set_enabled(state.enabled);
                }
            }
            tauri::menu::MenuItemKind::Check(item) => {
                let id: &str = item.id().as_ref();
                if let Some(state) = updates.get(id) {
                    let _ = item.set_enabled(state.enabled);
                    if let Some(checked) = state.checked {
                        let _ = item.set_checked(checked);
                    }
                }
            }
            _ => {}
        }
    }
}

/// 当目标窗口处于聚焦态（或当前无其他聚焦窗口）时，递归更新 `app.menu()` 下各原生菜单项的启用与勾选状态
fn apply_window_menu_state_to_app(
    app: &tauri::AppHandle,
    window_label: &str,
    ctx: &WindowMenuContext,
) {
    let windows_map = app.webview_windows();
    let any_focused = windows_map
        .values()
        .any(|win| win.is_focused().unwrap_or(false));
    let target_focused = windows_map
        .get(window_label)
        .is_some_and(|win| win.is_focused().unwrap_or(false));
    if any_focused && !target_focused && windows_map.len() > 1 {
        return;
    }

    if let Some(root_items) = app.menu().and_then(|menu| menu.items().ok()) {
        sync_tauri_menu_items_recursive(&root_items, &ctx.items);
    }
}

/// 查找当前绑定到指定 `repo_id` 的窗口标签（多窗口同仓时优先 `"main"` 并按字典序稳定兜底）
fn resolve_window_label_for_repo(repo_id: &str) -> Option<String> {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let guard = lock_mutex(shared_window_menu_contexts());
    let mut matches: Vec<&String> = guard
        .iter()
        .filter(|(_, ctx)| ctx.repo_id.as_deref() == Some(trimmed))
        .map(|(label, _)| label)
        .collect();
    if matches.is_empty() {
        return None;
    }
    if matches
        .iter()
        .any(|label| label.as_str() == DEFAULT_MAIN_WINDOW_LABEL)
    {
        return Some(DEFAULT_MAIN_WINDOW_LABEL.to_string());
    }
    matches.sort();
    matches.first().map(|label| (*label).clone())
}

/// Tauri 动作路由事件名（后端通过 `action_dispatch` 或原生菜单通知前端活动窗口执行已交付动作，不含 `.`）
pub const ACTION_DISPATCH_EVENT: &str = "turret:action";

static NEXT_ACTION_EVENT_SEQ: AtomicU64 = AtomicU64::new(1);

/// 后端发往前端窗口的 `turret:action` 事件载荷（含唯一 `invocationId`、可选目标窗口标签与选择代次）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDispatchEventPayload {
    pub action_id: String,
    pub repo_id: Option<String>,
    pub invocation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_epoch: Option<u64>,
}

/// 窗口目标聚焦态快照（用于决定定向投递至活动窗口或回退投递）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionTargetWindow {
    pub label: String,
    pub focused: bool,
}

/// 动作事件投递结果摘要（用于验证定向活动窗口、回退与完整信封契约）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDispatchDelivery {
    pub target_window_label: Option<String>,
    pub delivered_labels: Vec<String>,
    pub used_broadcast_fallback: bool,
    pub envelope: ipc::IpcEventEnvelope<ActionDispatchEventPayload>,
}

type ActionDispatchListenerCallback = Arc<
    dyn Fn(&ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String> + Send + Sync,
>;

struct RegisteredActionDispatchListener {
    id: u64,
    callback: ActionDispatchListenerCallback,
}

#[derive(Default)]
struct ActionDispatchListenerHub {
    next_id: AtomicU64,
    listeners: StdMutex<Vec<RegisteredActionDispatchListener>>,
}

impl ActionDispatchListenerHub {
    fn shared() -> &'static Self {
        static HUB: OnceLock<ActionDispatchListenerHub> = OnceLock::new();
        HUB.get_or_init(ActionDispatchListenerHub::default)
    }

    fn register<F>(&self, listener: F) -> u64
    where
        F: Fn(&ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String>
            + Send
            + Sync
            + 'static,
    {
        let id = self
            .next_id
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        let mut guard = lock_mutex(&self.listeners);
        guard.push(RegisteredActionDispatchListener {
            id,
            callback: Arc::new(listener),
        });
        id
    }

    fn unregister(&self, listener_id: u64) -> bool {
        let mut guard = lock_mutex(&self.listeners);
        let before = guard.len();
        guard.retain(|item| item.id != listener_id);
        guard.len() < before
    }

    fn notify(
        &self,
        envelope: &ipc::IpcEventEnvelope<ActionDispatchEventPayload>,
    ) -> Result<usize, ipc::AppError> {
        let callbacks: Vec<ActionDispatchListenerCallback> = {
            let guard = lock_mutex(&self.listeners);
            guard
                .iter()
                .map(|item| Arc::clone(&item.callback))
                .collect()
        };
        let count = callbacks.len();
        for callback in callbacks {
            callback(envelope).map_err(|err| {
                ipc::AppError::internal_error(format!(
                    "菜单动作事件 '{}' 下游分发失败: {err}",
                    envelope.payload.action_id
                ))
            })?;
        }
        Ok(count)
    }
}

/// 注册进程级菜单动作事件监听器（供集成测试捕获并校验完整 `IpcEventEnvelope` 与错误传播）
pub fn register_action_dispatch_listener<F>(listener: F) -> u64
where
    F: Fn(&ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String>
        + Send
        + Sync
        + 'static,
{
    ActionDispatchListenerHub::shared().register(listener)
}

/// 注销指定 ID 的菜单动作事件监听器
pub fn unregister_action_dispatch_listener(listener_id: u64) -> bool {
    ActionDispatchListenerHub::shared().unregister(listener_id)
}

/// 构造与前端 `src/lib/ipc.ts` 与 `Toolbar.svelte` 严格一致的 `IpcEventEnvelope` 完整菜单动作信封
pub fn build_action_dispatch_envelope(
    action_id: &str,
    repo_id: Option<String>,
) -> ipc::IpcEventEnvelope<ActionDispatchEventPayload> {
    build_action_dispatch_envelope_with_context(action_id, repo_id, None, None)
}

fn build_action_dispatch_envelope_with_context(
    action_id: &str,
    repo_id: Option<String>,
    window_label: Option<String>,
    selection_epoch: Option<u64>,
) -> ipc::IpcEventEnvelope<ActionDispatchEventPayload> {
    let seq = NEXT_ACTION_EVENT_SEQ.fetch_add(1, Ordering::SeqCst);
    let normalized_repo = normalize_layout_repo_id(repo_id.as_deref());
    let state_version = normalized_repo
        .as_deref()
        .and_then(|id| {
            crate::repo_manager::RepoManager::shared()
                .get_handle(id)
                .ok()
        })
        .map(|h| h.current_versions().0);
    ipc::IpcEventEnvelope {
        event_name: ACTION_DISPATCH_EVENT.to_string(),
        repo_id: normalized_repo.clone(),
        state_version,
        seq,
        payload: ActionDispatchEventPayload {
            action_id: action_id.to_string(),
            repo_id: normalized_repo,
            invocation_id: format!("act-{}", uuid::Uuid::new_v4()),
            window_label,
            selection_epoch,
        },
    }
}

fn build_envelope_for_window(
    action_id: &str,
    explicit_repo_id: Option<&str>,
    window_label: &str,
) -> (
    ipc::IpcEventEnvelope<ActionDispatchEventPayload>,
    Option<WindowMenuContext>,
) {
    let ctx = get_window_menu_context(window_label);
    let effective_repo = normalize_layout_repo_id(explicit_repo_id)
        .or_else(|| ctx.as_ref().and_then(|c| c.repo_id.clone()));
    let selection_epoch = ctx.as_ref().and_then(|c| c.selection_epoch);
    let envelope = build_action_dispatch_envelope_with_context(
        action_id,
        effective_repo,
        Some(window_label.to_string()),
        selection_epoch,
    );
    (envelope, ctx)
}

/// 将完整菜单动作信封优先定向投递到活动聚焦窗口（次优回退 `main`，最后回退全窗口广播），自动附带窗口缓存的 `windowLabel` / `repoId` / `selectionEpoch`
pub fn dispatch_action_envelope_to_targets<F>(
    action_id: &str,
    repo_id: Option<String>,
    windows: &[ActionTargetWindow],
    mut emit_to_window: F,
) -> Result<ActionDispatchDelivery, ipc::AppError>
where
    F: FnMut(&str, &ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String>,
{
    let trimmed = action_id.trim();
    if trimmed.is_empty() {
        return Err(ipc::AppError::invalid_input("action_id 不能为空"));
    }
    if windows.is_empty() {
        return Err(ipc::AppError::internal_error(format!(
            "无法投递菜单动作 '{trimmed}'：当前不存在任何活动窗口"
        )));
    }

    let explicit_repo = normalize_layout_repo_id(repo_id.as_deref());

    if let Some(focused) = windows.iter().find(|w| w.focused) {
        let (envelope, _) =
            build_envelope_for_window(trimmed, explicit_repo.as_deref(), &focused.label);
        emit_to_window(&focused.label, &envelope).map_err(|err| {
            ipc::AppError::internal_error(format!(
                "向活动窗口 '{}' 投递菜单动作 '{}' 失败: {err}",
                focused.label, trimmed
            ))
        })?;
        return Ok(ActionDispatchDelivery {
            target_window_label: Some(focused.label.clone()),
            delivered_labels: vec![focused.label.clone()],
            used_broadcast_fallback: false,
            envelope,
        });
    }

    if let Some(main_win) = windows
        .iter()
        .find(|w| w.label == DEFAULT_MAIN_WINDOW_LABEL)
    {
        let (envelope, _) =
            build_envelope_for_window(trimmed, explicit_repo.as_deref(), &main_win.label);
        emit_to_window(&main_win.label, &envelope).map_err(|err| {
            ipc::AppError::internal_error(format!(
                "向主窗口 '{}' 投递菜单动作 '{}' 失败: {err}",
                main_win.label, trimmed
            ))
        })?;
        return Ok(ActionDispatchDelivery {
            target_window_label: Some(main_win.label.clone()),
            delivered_labels: vec![main_win.label.clone()],
            used_broadcast_fallback: false,
            envelope,
        });
    }

    let mut delivered = Vec::with_capacity(windows.len());
    let mut last_envelope: Option<ipc::IpcEventEnvelope<ActionDispatchEventPayload>> = None;
    for win in windows {
        let (envelope, _) =
            build_envelope_for_window(trimmed, explicit_repo.as_deref(), &win.label);
        emit_to_window(&win.label, &envelope).map_err(|err| {
            ipc::AppError::internal_error(format!(
                "向窗口 '{}' 广播菜单动作 '{}' 失败: {err}",
                win.label, trimmed
            ))
        })?;
        delivered.push(win.label.clone());
        last_envelope = Some(envelope);
    }
    Ok(ActionDispatchDelivery {
        target_window_label: None,
        delivered_labels: delivered,
        used_broadcast_fallback: true,
        envelope: last_envelope
            .unwrap_or_else(|| build_action_dispatch_envelope(trimmed, explicit_repo)),
    })
}

/// 原生菜单事件定向投递入口：校验目标窗口的 `WindowMenuContext`，若该动作明确为 `enabled == false` 则直接忽略不派发；
/// P0-11：仅允许投递至当前聚焦窗口或主窗口 `main`，当既无焦点窗口也无 `main` 窗口时跳过派发返回 `Ok(None)`（零广播）。
pub fn dispatch_native_menu_action_to_targets<F>(
    action_id: &str,
    repo_id: Option<String>,
    windows: &[ActionTargetWindow],
    mut emit_to_window: F,
) -> Result<Option<ActionDispatchDelivery>, ipc::AppError>
where
    F: FnMut(&str, &ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String>,
{
    let trimmed = action_id.trim();
    if trimmed.is_empty() {
        return Err(ipc::AppError::invalid_input("action_id 不能为空"));
    }
    if windows.is_empty() {
        return Err(ipc::AppError::internal_error(format!(
            "无法投递菜单动作 '{trimmed}'：当前不存在任何活动窗口"
        )));
    }

    let explicit_repo = normalize_layout_repo_id(repo_id.as_deref());

    if let Some(focused) = windows.iter().find(|w| w.focused) {
        let (envelope, ctx) =
            build_envelope_for_window(trimmed, explicit_repo.as_deref(), &focused.label);
        if ctx
            .as_ref()
            .is_some_and(|c| c.is_action_explicitly_disabled(trimmed))
        {
            return Ok(None);
        }
        emit_to_window(&focused.label, &envelope).map_err(|err| {
            ipc::AppError::internal_error(format!(
                "向活动窗口 '{}' 投递菜单动作 '{}' 失败: {err}",
                focused.label, trimmed
            ))
        })?;
        return Ok(Some(ActionDispatchDelivery {
            target_window_label: Some(focused.label.clone()),
            delivered_labels: vec![focused.label.clone()],
            used_broadcast_fallback: false,
            envelope,
        }));
    }

    if let Some(main_win) = windows
        .iter()
        .find(|w| w.label == DEFAULT_MAIN_WINDOW_LABEL)
    {
        let (envelope, ctx) =
            build_envelope_for_window(trimmed, explicit_repo.as_deref(), &main_win.label);
        if ctx
            .as_ref()
            .is_some_and(|c| c.is_action_explicitly_disabled(trimmed))
        {
            return Ok(None);
        }
        emit_to_window(&main_win.label, &envelope).map_err(|err| {
            ipc::AppError::internal_error(format!(
                "向主窗口 '{}' 投递菜单动作 '{}' 失败: {err}",
                main_win.label, trimmed
            ))
        })?;
        return Ok(Some(ActionDispatchDelivery {
            target_window_label: Some(main_win.label.clone()),
            delivered_labels: vec![main_win.label.clone()],
            used_broadcast_fallback: false,
            envelope,
        }));
    }

    // P0-11：既无焦点窗口也无 `main` 窗口时跳过原生菜单派发（严禁遍历全部窗口广播兜底）
    Ok(None)
}

fn collect_sorted_action_targets(app: &tauri::AppHandle) -> Vec<ActionTargetWindow> {
    let windows_map = app.webview_windows();
    let mut targets: Vec<ActionTargetWindow> = windows_map
        .iter()
        .map(|(label, win)| ActionTargetWindow {
            label: label.clone(),
            focused: win.is_focused().unwrap_or(false),
        })
        .collect();
    targets.sort_by(|a, b| a.label.cmp(&b.label));
    targets
}

fn emit_action_dispatch_event_with_app(
    app: &tauri::AppHandle,
    action_id: &str,
    repo_id: Option<String>,
) -> Result<ActionDispatchDelivery, ipc::AppError> {
    let targets = collect_sorted_action_targets(app);

    // 严格使用 app.emit_to 单窗口定向投递，严禁广播式 win.emit(...)
    let delivery =
        dispatch_action_envelope_to_targets(action_id, repo_id, &targets, |label, envelope| {
            app.emit_to(label, ACTION_DISPATCH_EVENT, envelope.clone())
                .map_err(|err| err.to_string())
        })?;

    let _ = ActionDispatchListenerHub::shared().notify(&delivery.envelope)?;
    Ok(delivery)
}

fn dispatch_native_menu_action_with_app(
    app: &tauri::AppHandle,
    action_id: &str,
) -> Result<Option<ActionDispatchDelivery>, ipc::AppError> {
    let targets = collect_sorted_action_targets(app);

    let maybe_delivery =
        dispatch_native_menu_action_to_targets(action_id, None, &targets, |label, envelope| {
            app.emit_to(label, ACTION_DISPATCH_EVENT, envelope.clone())
                .map_err(|err| err.to_string())
        })?;

    if let Some(ref delivery) = maybe_delivery {
        let _ = ActionDispatchListenerHub::shared().notify(&delivery.envelope)?;
    }
    Ok(maybe_delivery)
}

fn emit_action_dispatch_event(
    action_id: &str,
    repo_id: Option<String>,
) -> Result<(), ipc::AppError> {
    let app_opt = lock_mutex(shared_tauri_app_handle_lock()).clone();
    if let Some(app) = app_opt {
        emit_action_dispatch_event_with_app(&app, action_id, repo_id)?;
        return Ok(());
    }

    // 非 GUI 进程内测试场景：若已同步目标窗口上下文则补齐 windowLabel 与 selectionEpoch
    let normalized_repo = normalize_layout_repo_id(repo_id.as_deref());
    let matched_label = normalized_repo
        .as_deref()
        .and_then(resolve_window_label_for_repo)
        .or_else(|| {
            get_window_menu_context(DEFAULT_MAIN_WINDOW_LABEL)
                .map(|_| DEFAULT_MAIN_WINDOW_LABEL.to_string())
        });
    let envelope = match matched_label {
        Some(ref label) => {
            let (env, _) = build_envelope_for_window(action_id, normalized_repo.as_deref(), label);
            env
        }
        None => build_action_dispatch_envelope(action_id, normalized_repo),
    };
    let _ = ActionDispatchListenerHub::shared().notify(&envelope)?;
    Ok(())
}

fn is_dispatchable_native_menu_action(action_id: &str) -> bool {
    matches!(
        action_id,
        "app.about"
            | "app.settings"
            | "repo.open_quickly"
            | "file.open_repo"
            | "file.clone_repo"
            | "view.working_copy"
            | "view.history"
            | "view.diff_unified"
            | "view.ignore_whitespace"
            | "view.toggle_sidebar"
            | "working_copy.stage_all"
            | "working_copy.unstage_all"
            | "working_copy.toggle_stage_selected"
            | "repo.refresh"
            | "repo.commit"
            | "composer.ai_generate"
            | "repo.amend_toggle"
            | "repo.operation_continue"
            | "repo.operation_skip"
            | "repo.operation_abort"
            | "branch.new"
            | "branch.checkout"
            | "remote.fetch"
            | "remote.pull"
            | "remote.push"
            | "window.bookmarks"
            | "help.documentation"
    )
}

/// 按原生菜单分发白名单过滤并定向投递到目标窗口（供 Tauri `.on_menu_event` 与回归测试同源共用）
pub fn handle_native_menu_event_to_targets<F>(
    action_id: &str,
    windows: &[ActionTargetWindow],
    emit_to_window: F,
) -> Result<Option<ActionDispatchDelivery>, ipc::AppError>
where
    F: FnMut(&str, &ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String>,
{
    if !is_dispatchable_native_menu_action(action_id) {
        return Ok(None);
    }
    dispatch_native_menu_action_to_targets(action_id, None, windows, emit_to_window)
}

/// Tauri 提交 Hook 实时脱敏输出事件名（严格符合 Tauri v2 事件命名规范，不含 `.`）
pub const REPO_COMMIT_HOOK_OUTPUT_EVENT: &str = "turret:repo-commit-hook-output";

/// `repo_commit` 实时转发的脱敏 Hook 输出事件载荷（按仓库、操作身份、单调序号、可选流类型与目标窗口标签封装）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitHookOutputEvent {
    pub repo_id: String,
    pub operation_id: String,
    pub seq: u64,
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
}

fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

type CommitHookListenerCallback = Arc<dyn Fn(CommitHookOutputEvent) + Send + Sync>;

struct RegisteredCommitHookListener {
    id: u64,
    callback: CommitHookListenerCallback,
}

/// 进程级提交 Hook 实时输出集线器（锁内仅克隆回调 Arc 列表，锁外派发，绝不跨 await 持锁）
#[derive(Default)]
struct CommitHookListenerHub {
    next_id: AtomicU64,
    listeners: StdMutex<Vec<RegisteredCommitHookListener>>,
}

impl CommitHookListenerHub {
    fn shared() -> &'static Self {
        static HUB: OnceLock<CommitHookListenerHub> = OnceLock::new();
        HUB.get_or_init(CommitHookListenerHub::default)
    }

    fn register<F>(&self, listener: F) -> u64
    where
        F: Fn(CommitHookOutputEvent) + Send + Sync + 'static,
    {
        let id = self
            .next_id
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        let mut guard = lock_mutex(&self.listeners);
        guard.push(RegisteredCommitHookListener {
            id,
            callback: Arc::new(listener),
        });
        id
    }

    fn unregister(&self, listener_id: u64) -> bool {
        let mut guard = lock_mutex(&self.listeners);
        let before = guard.len();
        guard.retain(|item| item.id != listener_id);
        guard.len() < before
    }

    fn notify(&self, event: CommitHookOutputEvent) {
        let callbacks: Vec<CommitHookListenerCallback> = {
            let guard = lock_mutex(&self.listeners);
            guard
                .iter()
                .map(|item| Arc::clone(&item.callback))
                .collect()
        };
        for callback in callbacks {
            callback(event.clone());
        }
    }
}

/// 注册进程级提交 Hook 实时脱敏输出监听器，返回用于注销的唯一 `listener_id`
pub fn register_commit_hook_listener<F>(listener: F) -> u64
where
    F: Fn(CommitHookOutputEvent) + Send + Sync + 'static,
{
    CommitHookListenerHub::shared().register(listener)
}

/// 注销指定 `listener_id` 对应的提交 Hook 实时输出监听器
pub fn unregister_commit_hook_listener(listener_id: u64) -> bool {
    CommitHookListenerHub::shared().unregister(listener_id)
}

/// 按目标窗口标签解析提交 Hook 输出事件的优先投递目标（显式标签 > 仓库关联窗口 > 聚焦窗口 > `main`）
pub fn resolve_commit_hook_target_window(
    event_window_label: Option<&str>,
    repo_id: &str,
    windows: &[ActionTargetWindow],
) -> Option<String> {
    if windows.is_empty() {
        return None;
    }
    if let Some(label) = event_window_label
        .map(str::trim)
        .filter(|s| !s.is_empty() && windows.iter().any(|w| w.label == *s))
    {
        return Some(label.to_string());
    }
    if let Some(repo_label) =
        resolve_window_label_for_repo(repo_id).filter(|lbl| windows.iter().any(|w| w.label == *lbl))
    {
        return Some(repo_label);
    }
    if let Some(focused) = windows.iter().find(|w| w.focused) {
        return Some(focused.label.clone());
    }
    if let Some(main_win) = windows
        .iter()
        .find(|w| w.label == DEFAULT_MAIN_WINDOW_LABEL)
    {
        return Some(main_win.label.clone());
    }
    None
}

/// 为单次提交请求构造真实 `HookOutputSink`，逐行脱敏并通过共享集线器与可选局部 sink 实时转发
fn build_commit_hook_sink(
    repo_id: String,
    operation_id: String,
    extra_sink: Option<git::cli_writer::HookOutputSink>,
) -> git::cli_writer::HookOutputSink {
    let target_window = resolve_window_label_for_repo(&repo_id);
    let seq = Arc::new(AtomicU64::new(0));
    Arc::new(move |raw_line: &str| {
        let sanitized = ipc::sanitize_diagnostic(raw_line);
        let next_seq = seq.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let event = CommitHookOutputEvent {
            repo_id: repo_id.clone(),
            operation_id: operation_id.clone(),
            seq: next_seq,
            line: sanitized.clone(),
            stream: None,
            window_label: target_window.clone(),
        };
        CommitHookListenerHub::shared().notify(event);
        if let Some(sink) = extra_sink.as_ref() {
            sink(&sanitized);
        }
    })
}

static TAURI_VERSION_BRIDGE_LISTENER_ID: AtomicU64 = AtomicU64::new(0);
static TAURI_COMMIT_HOOK_BRIDGE_LISTENER_ID: AtomicU64 = AtomicU64::new(0);

/// 将共享 `RepoManager` 的仓库快照版本变更广播挂载到 Tauri `AppHandle`（幂等替换旧监听，并在升版时立即失效旧图片预览租约）
pub fn install_repo_version_bridge(app: tauri::AppHandle) -> u64 {
    register_shared_tauri_app_handle(app.clone());
    let manager = crate::repo_manager::RepoManager::shared();
    let new_id = manager.register_version_listener(move |event| {
        let _ = crate::git::reader::invalidate_image_previews_for_version(
            &event.repo_id,
            event.state_version,
            event.index_version,
        );
        let _ = app.emit(REPO_SNAPSHOT_UPDATED_EVENT, event);
    });
    let prev_id = TAURI_VERSION_BRIDGE_LISTENER_ID.swap(new_id, Ordering::SeqCst);
    if prev_id != 0 {
        let _ = manager.unregister_version_listener(prev_id);
    }
    new_id
}

/// 将共享提交 Hook 实时脱敏输出流挂载到 Tauri `AppHandle`（幂等替换旧监听，优先通过 `app.emit_to` 按目标窗口定向投递）
pub fn install_commit_hook_bridge(app: tauri::AppHandle) -> u64 {
    let new_id = register_commit_hook_listener(move |event| {
        let targets = collect_sorted_action_targets(&app);
        let target_label = resolve_commit_hook_target_window(
            event.window_label.as_deref(),
            &event.repo_id,
            &targets,
        );
        let envelope = ipc::IpcEventEnvelope {
            event_name: REPO_COMMIT_HOOK_OUTPUT_EVENT.to_string(),
            repo_id: Some(event.repo_id.clone()),
            state_version: None,
            seq: event.seq,
            payload: event,
        };
        if target_label.as_deref().is_some_and(|label| {
            app.emit_to(label, REPO_COMMIT_HOOK_OUTPUT_EVENT, envelope.clone())
                .is_ok()
        }) {
            return;
        }
        let _ = app.emit(REPO_COMMIT_HOOK_OUTPUT_EVENT, envelope);
    });
    let prev_id = TAURI_COMMIT_HOOK_BRIDGE_LISTENER_ID.swap(new_id, Ordering::SeqCst);
    if prev_id != 0 {
        let _ = unregister_commit_hook_listener(prev_id);
    }
    new_id
}

/// 为指定已打开仓库启动独立的 Tauri 版本变更转发桥接任务（通过 `watch` 订阅按单调版本向前端发射事件）
pub fn attach_repo_version_bridge(
    app: tauri::AppHandle,
    repo_id: String,
) -> Result<tauri::async_runtime::JoinHandle<()>, ipc::AppError> {
    let mut rx = crate::repo_manager::RepoManager::shared().subscribe(&repo_id)?;
    let handle = tauri::async_runtime::spawn(async move {
        let mut last_emitted_version = rx.borrow().state_version;
        while rx.changed().await.is_ok() {
            let snapshot = rx.borrow_and_update().clone();
            if snapshot.state_version > last_emitted_version {
                last_emitted_version = snapshot.state_version;
                let event = RepoSnapshotUpdatedEvent::from_snapshot(snapshot);
                let _ = app.emit(REPO_SNAPSHOT_UPDATED_EVENT, event);
            }
        }
    });
    Ok(handle)
}

fn setup_tauri_app_core(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // 注入应用数据目录以持久化书签/最近记录与密钥非敏感元数据（加载过程严格 0 次读取系统钥匙串；
    // 未注入 data_dir 的无 Tauri 进程默认跳过真实宿主目录落盘，避免测试污染用户数据）
    let shared_repo_manager = crate::repo_manager::RepoManager::shared();
    shared_repo_manager
        .set_watcher_registry(Arc::clone(crate::watcher::RepoWatcherRegistry::shared()));
    if let Ok(app_data_dir) = resolve_trusted_app_data_dir(app.handle()) {
        shared_repo_manager.set_data_dir(&app_data_dir);
        let _ =
            crate::ai::keychain::KeychainManager::shared().configure_metadata_dir(&app_data_dir);
    }
    let menu = build_native_app_menu(app.handle())?;
    app.set_menu(menu)?;
    install_repo_version_bridge(app.handle().clone());
    install_commit_hook_bridge(app.handle().clone());
    Ok(())
}

/// 构造挂载完整 IPC 命令路由器、受限图片预览协议、原生菜单栏、应用状态与版本广播桥接的 Tauri Builder
pub fn create_tauri_builder() -> tauri::Builder<tauri::Wry> {
    let app_state = AppState::shared();
    tauri::Builder::default()
        .manage(app_state.env_fix.clone())
        .manage(Arc::clone(&app_state.repo_manager))
        .manage(Arc::clone(&app_state.watcher_registry))
        .manage(app_state)
        .register_uri_scheme_protocol(TURRET_PREVIEW_SCHEME, |_ctx, request| {
            handle_turret_preview_protocol_request(&request)
        })
        .on_menu_event(|app, event| {
            let action_id: &str = event.id().as_ref();
            if !is_dispatchable_native_menu_action(action_id) {
                return;
            }
            if let Err(err) = dispatch_native_menu_action_with_app(app, action_id) {
                eprintln!(
                    "[turret:menu] 原生菜单动作 '{}' 投递失败: {}",
                    action_id, err.message
                );
            }
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(true) => {
                if let Some(ctx) = get_window_menu_context(window.label()) {
                    apply_window_menu_state_to_app(window.app_handle(), window.label(), &ctx);
                }
                tauri::async_runtime::spawn(async {
                    let _ = crate::watcher::RepoWatcherRegistry::shared()
                        .on_window_focus_all()
                        .await;
                });
            }
            tauri::WindowEvent::CloseRequested { .. } => {
                // P1-06：关闭请求仍可能被前端 preventDefault() 取消或销毁失败，严禁提前释放仓库句柄、watcher 或预览资源
            }
            tauri::WindowEvent::Destroyed => {
                // P1-05 / P1-06 / 11D P1-07：不可撤销销毁阶段原子摘除会话+句柄+具体 watcher 实例，并强制取消该窗口发起的在途 Clone 任务
                let state = AppState::shared();
                let clone_ops = take_window_clone_operations(window.label());
                let closed_session = begin_release_window_resources_session(&state, window.label());
                if !clone_ops.is_empty() || closed_session.is_some() {
                    tauri::async_runtime::spawn(async move {
                        for op_id in clone_ops {
                            let _ = git::cli_writer::cancel_clone(ipc::CloneCancelRequest {
                                operation_id: op_id,
                            })
                            .await;
                        }
                        if let Some(session) = closed_session {
                            session.wait_for_watcher_stop().await;
                        }
                    });
                }
            }
            _ => {}
        })
        .setup(|app| setup_tauri_app_core(app))
        .invoke_handler(with_ipc_commands!(build_tauri_invoke_handler))
}

/// 按隔离 `app_data_dir` 缓存并复用的冒烟测试 `AppState` 注册表（有界 FIFO 上限）
const MAX_ISOLATED_SMOKE_STATES: usize = 64;

#[derive(Default)]
struct IsolatedSmokeStateCache {
    order: VecDeque<PathBuf>,
    states: HashMap<PathBuf, AppState>,
}

fn shared_isolated_smoke_states() -> &'static StdMutex<IsolatedSmokeStateCache> {
    static CACHE: OnceLock<StdMutex<IsolatedSmokeStateCache>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(IsolatedSmokeStateCache::default()))
}

fn smoke_state_cache_key(dir: &std::path::Path) -> PathBuf {
    normalize_path_lexical_and_canonical(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// 获取或创建绑定指定隔离 `app_data_dir` 的 `AppState`（P0-06：保证同一目录内全部冒烟命令复用同一隔离实例）
fn resolve_or_create_smoke_app_state(app_data_dir: &std::path::Path) -> AppState {
    let key = smoke_state_cache_key(app_data_dir);
    let mut guard = lock_mutex(shared_isolated_smoke_states());
    if let Some(existing) = guard.states.get(&key) {
        return existing.clone();
    }
    while guard.order.len() >= MAX_ISOLATED_SMOKE_STATES {
        if let Some(oldest) = guard.order.pop_front() {
            if let Some(evicted) = guard.states.remove(&oldest) {
                evicted.watcher_registry.stop_all();
            }
        } else {
            break;
        }
    }
    let state = AppState::with_data_dir(app_data_dir);
    guard.order.push_back(key.clone());
    guard.states.insert(key, state.clone());
    state
}

/// 非 GUI 双向 IPC 冒烟分发入口（P0-06）：提供 `app_data_dir` 时构造并复用同一隔离 `AppState`，绝不混用 `AppState::shared()`
pub async fn dispatch_ipc_smoke(
    command: &str,
    payload: serde_json::Value,
    app_data_dir: Option<PathBuf>,
) -> Result<serde_json::Value, ipc::AppError> {
    let state = match app_data_dir.as_deref() {
        Some(dir) => resolve_or_create_smoke_app_state(dir),
        None => AppState::shared(),
    };
    dispatch_ipc_smoke_in_state(&state, command, payload, app_data_dir).await
}

/// 在显式注入的 `AppState` 上执行非 GUI 双向 IPC 冒烟分发（所有命令与书签均走同一状态实例与异步入口）
pub async fn dispatch_ipc_smoke_in_state(
    state: &AppState,
    command: &str,
    payload: serde_json::Value,
    app_data_dir: Option<PathBuf>,
) -> Result<serde_json::Value, ipc::AppError> {
    use crate::ipc::{
        app_bootstrap_with_data_dir, ping, AiGenerateCommitRequest, AppError, CommitRequest,
        DiffRequest, LayoutSnapshot, PingRequest, StagePathsRequest, UnstagePathsRequest,
        WindowKind,
    };

    let effective_data_dir = app_data_dir.or_else(|| state.repo_manager.configured_data_dir());

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PingArgs {
        request: PingRequest,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RepoOpenArgs {
        path: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RepoGetSnapshotArgs {
        repo_id: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StagePathsArgs {
        request: StagePathsRequest,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UnstagePathsArgs {
        request: UnstagePathsRequest,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CommitArgs {
        request: CommitRequest,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DiffArgs {
        request: DiffRequest,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AiGenerateArgs {
        request: AiGenerateCommitRequest,
        on_event: serde_json::Value,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AiCancelArgs {
        request_id: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LayoutSaveArgs {
        layout: LayoutSnapshot,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LayoutLoadArgs {
        repo_id: Option<String>,
        window_kind: WindowKind,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ActionDispatchArgs {
        action_id: String,
        repo_id: Option<String>,
    }

    fn parse_args<T: serde::de::DeserializeOwned>(
        payload: serde_json::Value,
    ) -> Result<T, AppError> {
        serde_json::from_value(payload)
            .map_err(|err| AppError::serialization_error(format!("Invalid IPC payload: {err}")))
    }

    fn to_json<T: serde::Serialize>(val: T) -> Result<serde_json::Value, AppError> {
        serde_json::to_value(val)
            .map_err(|err| AppError::serialization_error(format!("Failed to serialize IPC: {err}")))
    }

    /// 严格校验流式命令 `onEvent` 通道参数：必须存在且为非空无控制字符字符串或非空对象通道标识
    fn validate_smoke_on_event_payload(
        command: &str,
        payload: &serde_json::Value,
    ) -> Result<(), AppError> {
        let Some(obj) = payload.as_object() else {
            return Err(AppError::invalid_input(format!(
                "{command} 参数载体必须为 JSON 对象"
            )));
        };
        let Some(on_event) = obj.get("onEvent") else {
            return Err(AppError::invalid_input(format!(
                "{command} 缺少必填流式通道参数 onEvent"
            )));
        };
        match on_event {
            serde_json::Value::String(raw) => {
                if raw.trim().is_empty() || raw.chars().any(char::is_control) {
                    return Err(AppError::invalid_input(format!(
                        "{command} 的 onEvent 字符串通道标识不能为空、纯空白或包含控制字符"
                    )));
                }
                Ok(())
            }
            serde_json::Value::Object(map) => {
                if map.is_empty() {
                    return Err(AppError::invalid_input(format!(
                        "{command} 的 onEvent 对象通道标识不能为空对象"
                    )));
                }
                for key in ["id", "channelId"] {
                    if let Some(val) = map.get(key) {
                        match val {
                            serde_json::Value::Null => {
                                return Err(AppError::invalid_input(format!(
                                    "{command} 的 onEvent.{key} 不能为 null"
                                )));
                            }
                            serde_json::Value::String(s)
                                if s.trim().is_empty() || s.chars().any(char::is_control) =>
                            {
                                return Err(AppError::invalid_input(format!(
                                    "{command} 的 onEvent.{key} 不能为空、纯空白或包含控制字符"
                                )));
                            }
                            _ => {}
                        }
                    }
                }
                Ok(())
            }
            _ => Err(AppError::invalid_input(format!(
                "{command} 的 onEvent 必须为非空字符串通道标识或非空对象通道标识"
            ))),
        }
    }

    match command {
        "ping" => {
            let args: PingArgs = parse_args(payload)?;
            to_json(ping(args.request)?)
        }
        "app_bootstrap" => {
            let dir_result = effective_data_dir.ok_or_else(|| {
                "Application data directory is unavailable in smoke context".to_string()
            });
            let response = app_bootstrap_with_data_dir(dir_result).await?;
            to_json(response)
        }
        "repo_open" => {
            let args: RepoOpenArgs = parse_args(payload)?;
            to_json(Box::pin(commands::repo_open_in_state(state, args.path, None, None)).await?)
        }
        "repo_get_snapshot" => {
            let args: RepoGetSnapshotArgs = parse_args(payload)?;
            to_json(Box::pin(commands::repo_get_snapshot_in_state(state, args.repo_id)).await?)
        }
        "repo_stage_paths" => {
            let args: StagePathsArgs = parse_args(payload)?;
            to_json(Box::pin(commands::repo_stage_paths_in_state(state, args.request)).await?)
        }
        "repo_unstage_paths" => {
            let args: UnstagePathsArgs = parse_args(payload)?;
            to_json(Box::pin(commands::repo_unstage_paths_in_state(state, args.request)).await?)
        }
        "repo_commit" => {
            let args: CommitArgs = parse_args(payload)?;
            to_json(Box::pin(commands::repo_commit_in_state(state, args.request)).await?)
        }
        "repo_get_diff" => {
            let args: DiffArgs = parse_args(payload)?;
            ipc::validate_commit_diff_request(&args.request)?;
            to_json(Box::pin(commands::repo_get_diff_in_state(state, args.request)).await?)
        }
        "ai_generate_commit_message" => {
            let args: AiGenerateArgs = parse_args(payload)?;
            let _ = args.on_event;
            let _ = state.repo_manager.get_handle(&args.request.repo_id)?;
            Box::pin(commands::ai_generate_commit_message_impl(args.request)).await?;
            Ok(serde_json::Value::Null)
        }
        "ai_cancel_generation" => {
            let args: AiCancelArgs = parse_args(payload)?;
            commands::ai_cancel_generation(args.request_id)?;
            Ok(serde_json::Value::Null)
        }
        "layout_save" => {
            let args: LayoutSaveArgs = parse_args(payload)?;
            let dir = effective_data_dir.ok_or_else(|| {
                AppError::io_error("Application data directory is unavailable in smoke context")
            })?;
            layout_save_in_dir(&dir, args.layout)?;
            Ok(serde_json::Value::Null)
        }
        "layout_load" => {
            let args: LayoutLoadArgs = parse_args(payload)?;
            let dir = effective_data_dir.ok_or_else(|| {
                AppError::io_error("Application data directory is unavailable in smoke context")
            })?;
            let loaded = layout_load_in_dir(&dir, args.repo_id, args.window_kind)?;
            to_json(loaded)
        }
        "action_dispatch" => {
            let args: ActionDispatchArgs = parse_args(payload)?;
            let result = Box::pin(commands::action_dispatch_in_state(
                state,
                args.action_id,
                args.repo_id,
                None,
                None,
            ))
            .await?;
            Ok(result.unwrap_or(serde_json::Value::Null))
        }
        "repo_close" => {
            let args: RepoGetSnapshotArgs = parse_args(payload)?;
            to_json(Box::pin(commands::repo_close_in_state(state, args.repo_id)).await?)
        }
        "bookmarks_list" => to_json(Box::pin(commands::bookmarks_list_in_state(state)).await?),
        "bookmarks_mutate" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::BookmarkMutationRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::bookmarks_mutate_in_state(state, args.request)).await?)
        }
        "window_focus_or_open_repo" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::WindowFocusRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::window_focus_or_open_repo_in_state(
                    state,
                    args.request,
                    None,
                ))
                .await?,
            )
        }
        "repo_list_refs" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::ListRefsRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_list_refs_in_state(state, args.request)).await?)
        }
        "repo_list_history" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::CommitHistoryRequest,
            }
            let args: Args = parse_args(payload)?;
            ipc::validate_history_request(&args.request)?;
            to_json(Box::pin(commands::repo_list_history_in_state(state, args.request)).await?)
        }
        "repo_get_commit_detail" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::CommitDetailRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_get_commit_detail_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_get_amend_baseline" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::AmendBaselineRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_get_amend_baseline_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_init" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::InitRepoRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_init_in_state(state, args.request)).await?)
        }
        "repo_clone" => {
            validate_smoke_on_event_payload("repo_clone", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::CloneRepoRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_clone_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(Box::pin(commands::repo_clone_in_state(state, args.request, channel)).await?)
        }
        "repo_clone_cancel" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::CloneCancelRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_clone_cancel(args.request)).await?)
        }
        "repo_fetch" => {
            validate_smoke_on_event_payload("repo_fetch", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::FetchRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_fetch_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(Box::pin(commands::repo_fetch_in_state(state, args.request, channel)).await?)
        }
        "repo_pull" => {
            validate_smoke_on_event_payload("repo_pull", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::PullRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_pull_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(Box::pin(commands::repo_pull_in_state(state, args.request, channel)).await?)
        }
        "repo_push" => {
            validate_smoke_on_event_payload("repo_push", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::PushRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_push_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(Box::pin(commands::repo_push_in_state(state, args.request, channel)).await?)
        }
        "repo_branch_create" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::BranchCreateRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_branch_create_in_state(state, args.request)).await?)
        }
        "repo_branch_rename" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::BranchRenameRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_branch_rename_in_state(state, args.request)).await?)
        }
        "repo_branch_delete" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::BranchDeleteRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_branch_delete_in_state(state, args.request)).await?)
        }
        "repo_checkout_ref" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::CheckoutRefRequest,
            }
            let args: Args = parse_args(payload)?;
            ipc::validate_checkout_ref_request(&args.request)?;
            to_json(Box::pin(commands::repo_checkout_ref_in_state(state, args.request)).await?)
        }
        "repo_merge_branch" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::MergeBranchRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_merge_branch_in_state(state, args.request)).await?)
        }
        "repo_rebase_branch" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RebaseBranchRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_rebase_branch_in_state(state, args.request)).await?)
        }
        "repo_get_identity" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RepoIdentityRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_get_identity_in_state(state, args.request)).await?)
        }
        "repo_set_identity" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RepoIdentityUpdateRequest,
            }
            let args: Args = parse_args(payload)?;
            ipc::validate_repo_identity_update_request(&args.request)?;
            to_json(Box::pin(commands::repo_set_identity_in_state(state, args.request)).await?)
        }
        unknown => Err(AppError::not_implemented(unknown, "unregistered")),
    }
}

/// 双向 IPC 冒烟测试结构化报告（供真实 Tauri 运行时 `TURRET_IPC_SMOKE=1` 与验收测试共用）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcSmokeReport {
    pub mode: String,
    pub registered_command_count: usize,
    pub registered_commands: Vec<String>,
    pub main_window_label: Option<String>,
    pub ping: ipc::PingResponse,
    pub bootstrap: ipc::AppBootstrapResponse,
    pub layout_900px: ipc::LayoutColumnWidths,
    pub repo_commit_error_code: ipc::AppErrorCode,
    pub ai_generate_error_code: ipc::AppErrorCode,
    pub passed: bool,
}

/// 执行共享双向 IPC 冒烟校验并返回结构化报告
pub async fn execute_ipc_smoke_report(
    app_data_dir: Result<PathBuf, String>,
    main_window_label: Option<String>,
    mode: &str,
) -> Result<IpcSmokeReport, ipc::AppError> {
    use crate::ipc::{
        AiCommitMode, AiGenerateCommitRequest, AppBootstrapResponse, AppError, AppErrorCode,
        CommitRequest, PingResponse, MIN_WINDOW_WIDTH,
    };

    let ping_val = dispatch_ipc_smoke(
        "ping",
        serde_json::json!({ "request": { "nonce": "tauri-smoke-10p" } }),
        None,
    )
    .await?;
    let ping: PingResponse = serde_json::from_value(ping_val)
        .map_err(|err| AppError::serialization_error(format!("Invalid ping response: {err}")))?;
    if ping.pong != "pong" || ping.nonce != "tauri-smoke-10p" {
        return Err(AppError::internal_error(
            "Ping smoke response failed nonce/pong verification",
        ));
    }

    let resolved_dir = app_data_dir.map_err(|err| {
        AppError::io_error(format!(
            "Failed to resolve application data directory in smoke: {err}"
        ))
    })?;
    let bootstrap_val =
        dispatch_ipc_smoke("app_bootstrap", serde_json::json!({}), Some(resolved_dir)).await?;
    let bootstrap: AppBootstrapResponse = serde_json::from_value(bootstrap_val).map_err(|err| {
        AppError::serialization_error(format!("Invalid bootstrap response: {err}"))
    })?;
    if bootstrap.app_name != "Turret" || !bootstrap.default_layout.has_valid_column_ratios() {
        return Err(AppError::internal_error(
            "Bootstrap smoke response failed appName or column ratio verification",
        ));
    }

    let layout_900px = bootstrap
        .default_layout
        .resolve_column_widths(MIN_WINDOW_WIDTH);
    if layout_900px.sidebar_width
        + layout_900px.middle_width
        + layout_900px.right_width
        + layout_900px.splitter_width
        != MIN_WINDOW_WIDTH
    {
        return Err(AppError::internal_error(
            "900px layout resolution overflowed viewport width",
        ));
    }

    let commit_req = CommitRequest {
        repo_id: "smoke-repo".to_string(),
        subject: "smoke: verify ipc".to_string(),
        body: String::new(),
        amend: false,
        no_verify: false,
        operation_id: "smoke-op-commit".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    let repo_commit_err = match dispatch_ipc_smoke(
        "repo_commit",
        serde_json::json!({ "request": commit_req }),
        None,
    )
    .await
    {
        Ok(_) => {
            return Err(AppError::internal_error(
                "repo_commit unexpectedly succeeded for unregistered smoke repo",
            ))
        }
        Err(err) => err,
    };
    if repo_commit_err.code != AppErrorCode::InvalidInput {
        return Err(repo_commit_err);
    }

    let ai_req = AiGenerateCommitRequest {
        repo_id: "smoke-repo".to_string(),
        request_id: "smoke-ai-req".to_string(),
        operation_id: "smoke-op-ai".to_string(),
        index_version: 1,
        commit_mode: AiCommitMode::Normal,
        base_oid: None,
        draft_revision: 1,
        config_version: None,
        expected_base_url: None,
        expected_model: None,
    };
    let ai_err = match dispatch_ipc_smoke(
        "ai_generate_commit_message",
        serde_json::json!({ "request": ai_req, "onEvent": { "kind": "channel" } }),
        None,
    )
    .await
    {
        Ok(_) => {
            return Err(AppError::internal_error(
                "ai_generate_commit_message unexpectedly succeeded for unregistered smoke repo",
            ))
        }
        Err(err) => err,
    };
    if ai_err.code != AppErrorCode::InvalidInput {
        return Err(ai_err);
    }

    Ok(IpcSmokeReport {
        mode: mode.to_string(),
        registered_command_count: REGISTERED_IPC_COMMANDS.len(),
        registered_commands: REGISTERED_IPC_COMMANDS
            .iter()
            .map(|cmd| (*cmd).to_string())
            .collect(),
        main_window_label,
        ping,
        bootstrap,
        layout_900px,
        repo_commit_error_code: repo_commit_err.code,
        ai_generate_error_code: ai_err.code,
        passed: REGISTERED_IPC_COMMANDS.len() == 35,
    })
}

async fn run_real_tauri_ipc_smoke(app_handle: tauri::AppHandle) {
    let result: Result<IpcSmokeReport, ipc::AppError> = async {
        let main_window = app_handle.get_webview_window("main").ok_or_else(|| {
            ipc::AppError::internal_error("Main WebviewWindow ('main') was not created")
        })?;
        let main_label = main_window.label().to_string();

        // 直接调用真实 Tauri 命令入口并使用真实 AppHandle 解析 app_data_dir
        let direct_ping = commands::ping(ipc::PingRequest {
            nonce: "tauri-smoke-10p".to_string(),
        })?;
        if direct_ping.pong != "pong" || direct_ping.nonce != "tauri-smoke-10p" {
            return Err(ipc::AppError::internal_error(
                "Direct Tauri commands::ping check failed",
            ));
        }

        let direct_bootstrap = commands::app_bootstrap(app_handle.clone()).await?;
        if direct_bootstrap.app_name != "Turret" {
            return Err(ipc::AppError::internal_error(
                "Direct Tauri commands::app_bootstrap check failed",
            ));
        }

        let direct_commit = commands::repo_commit(ipc::CommitRequest {
            repo_id: "smoke-repo".to_string(),
            subject: "smoke: direct".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: "smoke-op-direct".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        })
        .await;
        match direct_commit {
            Err(err) if err.code == ipc::AppErrorCode::InvalidInput => {}
            Err(err) => return Err(err),
            Ok(_) => {
                return Err(ipc::AppError::internal_error(
                    "Direct commands::repo_commit unexpectedly succeeded",
                ))
            }
        }

        let app_data_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(|err| err.to_string());
        execute_ipc_smoke_report(app_data_dir, Some(main_label), "tauri-desktop-runtime").await
    }
    .await;

    match result {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(json_text) => {
                println!("{json_text}");
                let _ = std::io::stdout().flush();
                app_handle.exit(0);
            }
            Err(err) => {
                eprintln!("TURRET_IPC_SMOKE failed to serialize report: {err}");
                let _ = std::io::stderr().flush();
                app_handle.exit(1);
            }
        },
        Err(err) => {
            eprintln!("TURRET_IPC_SMOKE failed: {err}");
            let _ = std::io::stderr().flush();
            app_handle.exit(1);
        }
    }
}

/// 启动 Turret Tauri 桌面应用运行时（支持 `TURRET_IPC_SMOKE=1` 触发真实 Tauri 双向 IPC 冒烟并退出）
pub fn run() {
    let smoke_enabled = std::env::var("TURRET_IPC_SMOKE").as_deref() == Ok("1");
    let context = tauri::generate_context!();
    if smoke_enabled {
        let triggered = Arc::new(AtomicBool::new(false));
        let builder = create_tauri_builder().setup(|app| {
            setup_tauri_app_core(app)?;
            crate::env_fix::EnvFixState::shared()
                .ensure_background_refresh(std::time::Duration::from_secs(5));
            if app.get_webview_window("main").is_none() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Main WebviewWindow ('main') missing during setup",
                )
                .into());
            }
            Ok(())
        });
        let app = builder
            .build(context)
            .expect("error while building tauri application");
        app.run(move |app_handle, event| match event {
            tauri::RunEvent::Ready => {
                if !triggered.swap(true, Ordering::SeqCst) {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        run_real_tauri_ipc_smoke(handle).await;
                    });
                }
            }
            tauri::RunEvent::Exit => {
                crate::watcher::RepoWatcherRegistry::shared().stop_all();
            }
            _ => {}
        });
    } else {
        let app = create_tauri_builder()
            .setup(|app| {
                setup_tauri_app_core(app)?;
                crate::env_fix::EnvFixState::shared()
                    .ensure_background_refresh(std::time::Duration::from_secs(5));
                Ok(())
            })
            .build(context)
            .expect("error while building tauri application");
        app.run(|_app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                crate::watcher::RepoWatcherRegistry::shared().stop_all();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::path::Path;
    use std::process::Command;

    fn run_test_git(cwd: &Path, args: &[&str]) {
        let env_state = crate::env_fix::EnvFixState::new();
        let program = env_state.resolve_git_program(None);
        let null_cfg = if std::env::consts::OS == "windows" {
            "NUL"
        } else {
            "/dev/null"
        };
        let mut cmd = Command::new(program);
        crate::platform::strip_inherited_git_env(&mut cmd);
        cmd.current_dir(cwd)
            .args(args)
            .env("PATH", env_state.merged_path_env())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", null_cfg)
            .env("GIT_CONFIG_SYSTEM", null_cfg)
            .env("GIT_AUTHOR_NAME", "Turret Test")
            .env("GIT_AUTHOR_EMAIL", "test@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Turret Test")
            .env("GIT_COMMITTER_EMAIL", "test@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        let output = cmd.output().expect("spawn git helper");
        assert!(
            output.status.success(),
            "git {args:?} failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn tauri_builder_compiles_with_all_35_registered_commands() {
        assert_eq!(REGISTERED_IPC_COMMANDS.len(), 35);
        let unique: HashSet<&str> = REGISTERED_IPC_COMMANDS.iter().copied().collect();
        assert_eq!(
            unique.len(),
            35,
            "REGISTERED_IPC_COMMANDS must not contain duplicates"
        );
        for expected in [
            "ping",
            "app_bootstrap",
            "repo_open",
            "repo_get_snapshot",
            "repo_stage_paths",
            "repo_unstage_paths",
            "repo_commit",
            "repo_get_diff",
            "ai_generate_commit_message",
            "ai_cancel_generation",
            "layout_save",
            "layout_load",
            "action_dispatch",
            "repo_close",
            "bookmarks_list",
            "bookmarks_mutate",
            "window_focus_or_open_repo",
            "repo_list_refs",
            "repo_list_history",
            "repo_get_commit_detail",
            "repo_get_amend_baseline",
            "repo_init",
            "repo_clone",
            "repo_clone_cancel",
            "repo_fetch",
            "repo_pull",
            "repo_push",
            "repo_branch_create",
            "repo_branch_rename",
            "repo_branch_delete",
            "repo_checkout_ref",
            "repo_merge_branch",
            "repo_rebase_branch",
            "repo_get_identity",
            "repo_set_identity",
        ] {
            assert!(
                unique.contains(expected),
                "Missing expected IPC command '{expected}' in REGISTERED_IPC_COMMANDS"
            );
        }
        let _builder = create_tauri_builder();
    }

    #[test]
    fn repo_snapshot_updated_event_contract_is_tauri_v2_safe() {
        assert_eq!(REPO_SNAPSHOT_UPDATED_EVENT, "turret:repo-snapshot-updated");
        assert!(!REPO_SNAPSHOT_UPDATED_EVENT.contains('.'));
        assert!(REPO_SNAPSHOT_UPDATED_EVENT
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '/' | ':' | '_')));
    }

    #[test]
    fn repo_open_and_repo_close_wire_watcher_registry_lifecycle() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-watcher-lifecycle")
            .expect("create temp dir");
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        run_test_git(&repo_dir, &["init", "-b", "main"]);
        run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
        run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
        fs::write(repo_dir.join("README.md"), "hello turret\n").expect("write README.md");
        run_test_git(&repo_dir, &["add", "README.md"]);
        run_test_git(&repo_dir, &["commit", "-m", "init"]);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        rt.block_on(async {
            // 1. 通过生产入口 `commands::repo_open` 打开仓库应自动在 `RepoWatcherRegistry` 注册并启动监听
            let snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
                .await
                .expect("commands::repo_open should succeed");
            let watcher = RepoWatcherRegistry::shared()
                .get_watcher(&snap.repo_id)
                .expect("repo_open must register and start RepoWatcher");
            assert!(watcher.is_running());
            assert!(crate::repo_manager::RepoManager::shared()
                .get_handle(&snap.repo_id)
                .is_ok());

            // 2. 通过 `commands::repo_close` 关闭仓库应调用 `stop_and_wait` 彻底停止并移除监听器与句柄
            let closed = commands::repo_close(snap.repo_id.clone())
                .await
                .expect("commands::repo_close should succeed");
            assert!(closed);
            assert!(!watcher.is_running());
            assert!(RepoWatcherRegistry::shared()
                .get_watcher(&snap.repo_id)
                .is_none());
            assert!(crate::repo_manager::RepoManager::shared()
                .get_handle(&snap.repo_id)
                .is_err());

            // 3. 重复关闭幂等返回 false，空 repo_id 返回 InvalidInput
            assert!(!commands::repo_close(snap.repo_id)
                .await
                .expect("idempotent repo_close"));
            let empty_err = commands::repo_close("   ".to_string())
                .await
                .expect_err("empty repo_id must fail");
            assert_eq!(empty_err.code, ipc::AppErrorCode::InvalidInput);

            // 4. 隔离 `AppState::new` 也具备完整打开/监听/关闭生命周期
            let isolated = AppState::new(crate::env_fix::EnvFixState::new());
            let iso_snap = isolated
                .open_repo(&repo_dir)
                .await
                .expect("isolated open_repo");
            let iso_watcher = isolated
                .watcher_registry
                .get_watcher(&iso_snap.repo_id)
                .expect("isolated watcher registered");
            assert!(iso_watcher.is_running());
            assert!(isolated
                .close_repo(&iso_snap.repo_id)
                .await
                .expect("isolated close_repo"));
            assert!(!iso_watcher.is_running());
            assert!(isolated
                .watcher_registry
                .get_watcher(&iso_snap.repo_id)
                .is_none());
        });
    }

    #[test]
    fn repo_commit_command_rejects_unregistered_and_commits_staged_file() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-repo-commit")
            .expect("create temp dir");
        let repo_dir = tmp.path().join("repo");
        let hooks_dir = tmp.path().join("empty-hooks");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        fs::create_dir_all(&hooks_dir).expect("create empty hooks dir");

        run_test_git(&repo_dir, &["init", "-b", "main"]);
        run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
        run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
        run_test_git(&repo_dir, &["config", "commit.gpgsign", "false"]);
        let hooks_dir_str = hooks_dir.to_string_lossy().into_owned();
        run_test_git(&repo_dir, &["config", "core.hooksPath", &hooks_dir_str]);
        fs::write(repo_dir.join("README.md"), "hello turret\n").expect("write README.md");
        run_test_git(&repo_dir, &["add", "README.md"]);
        run_test_git(&repo_dir, &["commit", "-m", "init"]);
        fs::write(repo_dir.join("notes.txt"), "staged via ipc\n").expect("write notes.txt");

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        rt.block_on(async {
            // 1. 未注册 repoId 必须返回 InvalidInput（而非 NotImplemented）
            let missing_err = commands::repo_commit(ipc::CommitRequest {
                repo_id: "unregistered-repo-10d2".to_string(),
                subject: "feat: should fail".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-missing".to_string(),
                expected_state_version: 1,
                expected_index_version: 1,
            })
            .await
            .expect_err("unregistered repo_id must fail with InvalidInput");
            assert_eq!(missing_err.code, ipc::AppErrorCode::InvalidInput);

            // 2. 通过生产命令打开仓库 -> 暂存文件 -> 提交并返回最新快照
            let open_snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
                .await
                .expect("commands::repo_open should succeed");
            let staged_snap = commands::repo_stage_paths(ipc::StagePathsRequest {
                repo_id: open_snap.repo_id.clone(),
                paths: vec!["notes.txt".to_string()],
                operation_id: "op-stage-10d2".to_string(),
                expected_state_version: open_snap.state_version,
                expected_index_version: open_snap.index_version,
            })
            .await
            .expect("commands::repo_stage_paths should succeed");
            assert!(staged_snap.allowed_actions.can_commit);

            let committed_snap = commands::repo_commit(ipc::CommitRequest {
                repo_id: open_snap.repo_id.clone(),
                subject: "feat(composer): wire repo_commit command".to_string(),
                body: "Keep commit flow serial and versioned.".to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-10d2".to_string(),
                expected_state_version: staged_snap.state_version,
                expected_index_version: staged_snap.index_version,
            })
            .await
            .expect("commands::repo_commit should succeed");

            assert!(committed_snap.state_version > staged_snap.state_version);
            assert_ne!(committed_snap.head_oid, staged_snap.head_oid);
            assert!(committed_snap.files.is_empty());

            let closed = commands::repo_close(open_snap.repo_id)
                .await
                .expect("commands::repo_close should succeed");
            assert!(closed);
        });
    }

    #[test]
    fn repo_commit_hook_output_event_contract_is_tauri_v2_safe() {
        assert_eq!(
            REPO_COMMIT_HOOK_OUTPUT_EVENT,
            "turret:repo-commit-hook-output"
        );
        assert!(!REPO_COMMIT_HOOK_OUTPUT_EVENT.contains('.'));
        assert!(REPO_COMMIT_HOOK_OUTPUT_EVENT
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '/' | ':' | '_')));
    }

    #[test]
    fn repo_commit_streams_real_sanitized_hook_output_in_realtime_on_success_and_failure() {
        use std::time::{Duration, Instant};

        struct HookListenerGuard(u64);
        impl Drop for HookListenerGuard {
            fn drop(&mut self) {
                let _ = unregister_commit_hook_listener(self.0);
            }
        }

        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-repo-commit-hook-stream")
            .expect("create temp dir");
        let repo_dir = tmp.path().join("repo");
        let hooks_dir = tmp.path().join("hooks");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        fs::create_dir_all(&hooks_dir).expect("create hooks dir");

        run_test_git(&repo_dir, &["init", "-b", "main"]);
        run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
        run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
        run_test_git(&repo_dir, &["config", "commit.gpgsign", "false"]);
        let hooks_dir_str = hooks_dir.to_string_lossy().into_owned();
        run_test_git(&repo_dir, &["config", "core.hooksPath", &hooks_dir_str]);

        fs::write(repo_dir.join("README.md"), "hello hook stream\n").expect("write README.md");
        run_test_git(&repo_dir, &["add", "README.md"]);
        run_test_git(&repo_dir, &["commit", "-m", "init"]);

        // 构造真实延迟 pre-commit Hook：立即输出首行（含模拟敏感凭据）-> 休眠 1 秒 -> 输出第二行 -> 按 fail.flag 决定成功或失败
        let hook_path = hooks_dir.join("pre-commit");
        fs::write(
            &hook_path,
            "#!/bin/sh\necho 'hook-step-1 Bearer secret_hook_tok_987654'\nsleep 1\necho 'hook-step-2 token=another_secret_42' >&2\nif [ -f fail.flag ]; then\n  exit 1\nfi\nexit 0\n",
        )
        .expect("write pre-commit hook");
        crate::platform::set_executable_permissions(&hook_path)
            .expect("set executable permission on pre-commit hook");

        let observed = Arc::new(StdMutex::new(Vec::<(Instant, CommitHookOutputEvent)>::new()));
        let observed_ref = Arc::clone(&observed);
        let _listener_guard = HookListenerGuard(register_commit_hook_listener(move |event| {
            lock_mutex(&observed_ref).push((Instant::now(), event));
        }));

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        rt.block_on(async {
            let open_snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
                .await
                .expect("commands::repo_open should succeed");

            // 1. 成功路径：首行必须在 commit 完成之前实时到达，且成功退出后输出完整保留并脱敏
            fs::write(repo_dir.join("ok.txt"), "pass hook\n").expect("write ok.txt");
            let refreshed = commands::repo_get_snapshot(open_snap.repo_id.clone())
                .await
                .expect("refresh snapshot before stage");
            let staged_ok = commands::repo_stage_paths(ipc::StagePathsRequest {
                repo_id: open_snap.repo_id.clone(),
                paths: vec!["ok.txt".to_string()],
                operation_id: "op-stage-hook-ok".to_string(),
                expected_state_version: refreshed.state_version,
                expected_index_version: refreshed.index_version,
            })
            .await
            .expect("stage ok.txt");

            let op_ok = "op-commit-hook-stream-ok";
            let committed_snap = commands::repo_commit(ipc::CommitRequest {
                repo_id: open_snap.repo_id.clone(),
                subject: "feat(hooks): stream output on success".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: op_ok.to_string(),
                expected_state_version: staged_ok.state_version,
                expected_index_version: staged_ok.index_version,
            })
            .await
            .expect("commands::repo_commit should succeed with passing hook");
            let ok_finished_at = Instant::now();
            assert!(committed_snap.state_version > staged_ok.state_version);

            let ok_events: Vec<(Instant, CommitHookOutputEvent)> = lock_mutex(&observed)
                .iter()
                .filter(|(_, ev)| ev.operation_id == op_ok && ev.repo_id == open_snap.repo_id)
                .cloned()
                .collect();
            assert!(
                ok_events.len() >= 2,
                "expected >=2 streamed hook events on success, got {ok_events:?}"
            );
            let mut prev_seq = 0;
            for (_, ev) in &ok_events {
                assert!(ev.seq > prev_seq, "hook event seq must strictly increase");
                prev_seq = ev.seq;
                assert!(
                    !ev.line.contains("secret_hook_tok_987654"),
                    "Bearer secret leaked in hook event: {}",
                    ev.line
                );
                assert!(
                    !ev.line.contains("another_secret_42"),
                    "token secret leaked in hook event: {}",
                    ev.line
                );
            }
            let first_step_time = ok_events
                .iter()
                .find(|(_, ev)| ev.line.contains("hook-step-1"))
                .map(|(ts, _)| *ts)
                .expect("hook-step-1 must be streamed");
            assert!(
                ok_events
                    .iter()
                    .any(|(_, ev)| ev.line.contains("hook-step-2")),
                "hook-step-2 must be streamed"
            );
            assert!(
                ok_finished_at.saturating_duration_since(first_step_time)
                    >= Duration::from_millis(200),
                "first hook output line must arrive in real time before commit finishes"
            );

            // 2. 失败路径 + 附加局部 sink：同样实时转发并脱敏，同时返回 HookFailed
            fs::write(repo_dir.join("fail.flag"), "1\n").expect("write fail.flag");
            fs::write(repo_dir.join("fail.txt"), "fail hook\n").expect("write fail.txt");
            let refreshed_fail = commands::repo_get_snapshot(open_snap.repo_id.clone())
                .await
                .expect("refresh snapshot before fail stage");
            let staged_fail = commands::repo_stage_paths(ipc::StagePathsRequest {
                repo_id: open_snap.repo_id.clone(),
                paths: vec!["fail.txt".to_string()],
                operation_id: "op-stage-hook-fail".to_string(),
                expected_state_version: refreshed_fail.state_version,
                expected_index_version: refreshed_fail.index_version,
            })
            .await
            .expect("stage fail.txt");

            let local_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let local_capture = Arc::clone(&local_lines);
            let extra_sink: git::cli_writer::HookOutputSink = Arc::new(move |line: &str| {
                lock_mutex(&local_capture).push(line.to_string());
            });

            let op_fail = "op-commit-hook-stream-fail";
            let fail_err = commands::repo_commit_with_hook_sink(
                ipc::CommitRequest {
                    repo_id: open_snap.repo_id.clone(),
                    subject: "feat(hooks): stream output on failure".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: op_fail.to_string(),
                    expected_state_version: staged_fail.state_version,
                    expected_index_version: staged_fail.index_version,
                },
                Some(extra_sink),
            )
            .await
            .expect_err("failing pre-commit hook must return HookFailed");
            assert_eq!(fail_err.code, ipc::AppErrorCode::HookFailed);
            assert!(!fail_err.message.contains("another_secret_42"));

            let fail_events: Vec<CommitHookOutputEvent> = lock_mutex(&observed)
                .iter()
                .filter(|(_, ev)| ev.operation_id == op_fail && ev.repo_id == open_snap.repo_id)
                .map(|(_, ev)| ev.clone())
                .collect();
            assert!(fail_events.iter().any(|ev| ev.line.contains("hook-step-1")));
            assert!(fail_events.iter().any(|ev| ev.line.contains("hook-step-2")));

            let local_captured = lock_mutex(&local_lines).clone();
            assert!(local_captured.iter().any(|l| l.contains("hook-step-1")));
            assert!(local_captured.iter().any(|l| l.contains("hook-step-2")));
            for line in &local_captured {
                assert!(!line.contains("secret_hook_tok_987654"));
                assert!(!line.contains("another_secret_42"));
            }

            let closed = commands::repo_close(open_snap.repo_id)
                .await
                .expect("commands::repo_close should succeed");
            assert!(closed);
        });
    }

    #[test]
    fn layout_save_and_load_in_dir_roundtrip_isolation_and_corruption_fallback() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-store")
            .expect("create temp dir");
        let app_data_dir = tmp.path().join("app-data");
        let repo_dir = tmp.path().join("repo-untouched");
        fs::create_dir_all(&repo_dir).expect("create repo dir");

        // 1. 首次读取（文件尚不存在）应安全回退默认布局，并保留请求的 repo_id 与 window_kind
        let initial_repo_a = layout_load_in_dir(
            &app_data_dir,
            Some("repo-a".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("missing store must fallback safely");
        assert_eq!(initial_repo_a.repo_id.as_deref(), Some("repo-a"));
        assert_eq!(initial_repo_a.window_kind, ipc::WindowKind::Main);
        assert_eq!(initial_repo_a.sidebar_ratio, ipc::DEFAULT_SIDEBAR_RATIO);
        assert_eq!(
            initial_repo_a.working_copy_composer_ratio,
            ipc::DEFAULT_WORKING_COPY_COMPOSER_RATIO
        );

        let initial_bookmarks = layout_load_in_dir(&app_data_dir, None, ipc::WindowKind::Bookmarks)
            .expect("missing bookmarks layout must fallback safely");
        assert_eq!(initial_bookmarks.repo_id, None);
        assert_eq!(initial_bookmarks.window_kind, ipc::WindowKind::Bookmarks);

        // 2. 分别保存 Repo A、Repo B、全局主窗口与 Bookmarks 窗口布局，验证严格往返与分键隔离
        let mut layout_a = ipc::LayoutSnapshot::default_main();
        layout_a.repo_id = Some("repo-a".to_string());
        layout_a.display_id = Some("display-1".to_string());
        layout_a.x = 120;
        layout_a.y = 80;
        layout_a.width = 1440;
        layout_a.height = 900;
        layout_a.sidebar_width = 230;
        layout_a.right_panel_width = 500;
        layout_a.sidebar_ratio = 0.20;
        layout_a.middle_ratio = 0.45;
        layout_a.right_ratio = 0.35;
        layout_a.working_copy_composer_ratio = 0.34;

        let mut layout_b = ipc::LayoutSnapshot::default_main();
        layout_b.repo_id = Some("repo-b".to_string());
        layout_b.display_id = Some("display-2".to_string());
        layout_b.x = -1280;
        layout_b.y = 40;
        layout_b.width = 1280;
        layout_b.height = 820;
        layout_b.sidebar_width = 280;
        layout_b.right_panel_width = 460;
        layout_b.sidebar_ratio = 0.25;
        layout_b.middle_ratio = 0.39;
        layout_b.right_ratio = 0.36;
        layout_b.working_copy_composer_ratio = 0.52;

        let mut layout_bookmarks = ipc::LayoutSnapshot::default_main();
        layout_bookmarks.repo_id = None;
        layout_bookmarks.window_kind = ipc::WindowKind::Bookmarks;
        layout_bookmarks.width = 960;
        layout_bookmarks.height = 640;
        layout_bookmarks.working_copy_composer_ratio = 0.22;

        layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("save layout_a");
        layout_save_in_dir(&app_data_dir, layout_b.clone()).expect("save layout_b");
        layout_save_in_dir(&app_data_dir, layout_bookmarks.clone()).expect("save bookmarks layout");

        let loaded_a = layout_load_in_dir(
            &app_data_dir,
            Some("repo-a".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("load layout_a");
        let loaded_b = layout_load_in_dir(
            &app_data_dir,
            Some("repo-b".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("load layout_b");
        let loaded_bookmarks = layout_load_in_dir(&app_data_dir, None, ipc::WindowKind::Bookmarks)
            .expect("load bookmarks layout");
        let loaded_global_main = layout_load_in_dir(&app_data_dir, None, ipc::WindowKind::Main)
            .expect("load unset global main layout");

        assert_eq!(loaded_a, layout_a);
        assert_eq!(loaded_b, layout_b);
        assert_eq!(loaded_bookmarks, layout_bookmarks);
        assert_eq!(loaded_global_main, ipc::LayoutSnapshot::default_main());

        // 确认仅写入应用数据目录且不留临时文件，Git 仓库目录零污染
        assert!(app_data_dir.join(LAYOUT_STORE_FILE_NAME).is_file());
        let leftover_tmps = fs::read_dir(&app_data_dir)
            .expect("read app_data_dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftover_tmps, 0);
        assert_eq!(fs::read_dir(&repo_dir).expect("read repo_dir").count(), 0);

        // 3. 保存严格校验：非法比例、窗口过窄、高度为 0、上下比例越界、栏宽过窄均返回 InvalidInput
        let mut bad_ratios = layout_a.clone();
        bad_ratios.sidebar_ratio = 0.5;
        bad_ratios.middle_ratio = 0.5;
        bad_ratios.right_ratio = 0.5;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_ratios)
                .expect_err("sum != 1.0 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_nan = layout_a.clone();
        bad_nan.sidebar_ratio = f64::NAN;
        assert_eq!(
            validate_layout_snapshot_for_save(&bad_nan)
                .expect_err("NaN ratio must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_width = layout_a.clone();
        bad_width.width = ipc::MIN_WINDOW_WIDTH - 1;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_width)
                .expect_err("width < MIN_WINDOW_WIDTH must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_height = layout_a.clone();
        bad_height.height = 0;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_height)
                .expect_err("height == 0 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_composer_low = layout_a.clone();
        bad_composer_low.working_copy_composer_ratio = 0.14;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_composer_low)
                .expect_err("composer ratio < 0.15 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_composer_high = layout_a.clone();
        bad_composer_high.working_copy_composer_ratio = 0.76;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_composer_high)
                .expect_err("composer ratio > 0.75 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_sidebar = layout_a.clone();
        bad_sidebar.sidebar_width = ipc::MIN_SIDEBAR_WIDTH - 1;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_sidebar)
                .expect_err("sidebar_width < MIN_SIDEBAR_WIDTH must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut bad_right = layout_a.clone();
        bad_right.right_panel_width = ipc::MIN_RIGHT_PANEL_WIDTH - 1;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, bad_right)
                .expect_err("right_panel_width < MIN_RIGHT_PANEL_WIDTH must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        // 4. sanitize_loaded_layout 对非法值安全回退并保留请求的 repo_id / window_kind
        let mut corrupt_loaded = layout_a.clone();
        corrupt_loaded.working_copy_composer_ratio = f64::INFINITY;
        let sanitized = sanitize_loaded_layout(
            corrupt_loaded,
            Some("repo-fallback".to_string()),
            ipc::WindowKind::Bookmarks,
        );
        assert_eq!(sanitized.repo_id.as_deref(), Some("repo-fallback"));
        assert_eq!(sanitized.window_kind, ipc::WindowKind::Bookmarks);
        assert_eq!(
            sanitized.working_copy_composer_ratio,
            ipc::DEFAULT_WORKING_COPY_COMPOSER_RATIO
        );

        // 5. 坏 JSON 文件安全回退默认布局，且后续重新保存可自愈恢复
        fs::write(
            app_data_dir.join(LAYOUT_STORE_FILE_NAME),
            "{ corrupted json payload",
        )
        .expect("write corrupt layout json");
        let after_corrupt = layout_load_in_dir(
            &app_data_dir,
            Some("repo-a".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("corrupt json must fallback safely");
        assert_eq!(after_corrupt.repo_id.as_deref(), Some("repo-a"));
        assert_eq!(after_corrupt.window_kind, ipc::WindowKind::Main);
        assert_eq!(after_corrupt.sidebar_ratio, ipc::DEFAULT_SIDEBAR_RATIO);

        layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("self-heal save after corrupt");
        let after_heal = layout_load_in_dir(
            &app_data_dir,
            Some("repo-a".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("load after self-heal");
        assert_eq!(after_heal, layout_a);
    }

    #[test]
    fn action_dispatch_media_release_validates_and_releases_handle() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");

        rt.block_on(async {
            let empty_err = commands::action_dispatch("media.release:".to_string(), None)
                .await
                .expect_err("empty media.release handle must return InvalidInput");
            assert_eq!(empty_err.code, ipc::AppErrorCode::InvalidInput);

            let blank_err = commands::action_dispatch("media.release:   ".to_string(), None)
                .await
                .expect_err("blank media.release handle must return InvalidInput");
            assert_eq!(blank_err.code, ipc::AppErrorCode::InvalidInput);

            commands::action_dispatch(
                "media.release:preview://repo-media/v1-1/new/42".to_string(),
                Some("repo-media".to_string()),
            )
            .await
            .expect("non-empty media.release handle must succeed idempotently");
        });
    }

    fn percent_encode_test_query_value(raw: &str) -> String {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(raw.len());
        for &b in raw.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn build_test_preview_uri(
        base: &str,
        handle: &str,
        repo_id: &str,
        basis: &str,
        state_version: u64,
        index_version: u64,
        side: &str,
        fingerprint: &str,
    ) -> String {
        format!(
            "{base}?handle={}&repoId={}&basis={}&stateVersion={state_version}&indexVersion={index_version}&side={}&fingerprint={}",
            percent_encode_test_query_value(handle),
            percent_encode_test_query_value(repo_id),
            percent_encode_test_query_value(basis),
            percent_encode_test_query_value(side),
            percent_encode_test_query_value(fingerprint),
        )
    }

    fn response_header<'a>(resp: &'a PreviewProtocolResponse, name: &str) -> Option<&'a str> {
        resp.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn turret_preview_protocol_validates_origin_params_identity_headers_and_lifecycle() {
        const MINIMAL_1X1_PNG: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
        ];

        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-preview-protocol")
            .expect("create temp dir");
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        run_test_git(&repo_dir, &["init", "-b", "main"]);
        run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
        run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
        fs::write(repo_dir.join("README.md"), "init\n").expect("write README.md");
        run_test_git(&repo_dir, &["add", "README.md"]);
        run_test_git(&repo_dir, &["commit", "-m", "init"]);
        fs::write(repo_dir.join("dot.png"), MINIMAL_1X1_PNG).expect("write dot.png");
        run_test_git(&repo_dir, &["add", "dot.png"]);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        rt.block_on(async {
            let snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
                .await
                .expect("open repo for preview protocol test");
            let diff = commands::repo_get_diff(ipc::DiffRequest {
                repo_id: snap.repo_id.clone(),
                repo_path: "dot.png".to_string(),
                basis: ipc::DiffBasis::Staged,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("req-preview-proto".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            })
            .await
            .expect("staged image diff must succeed");
            assert_eq!(diff.kind, ipc::DiffKind::Image);
            let new_side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("new_side metadata");
            let handle = new_side
                .preview_handle
                .as_deref()
                .expect("preview handle must be issued");

            // 1. macOS 协议 URL + 受信任 Origin -> 200 与完整安全响应头
            let mac_uri = build_test_preview_uri(
                "turret-preview://localhost/image",
                handle,
                &snap.repo_id,
                "Staged",
                snap.state_version,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            );
            let ok_resp = resolve_turret_preview_uri("GET", &mac_uri, Some("tauri://localhost"));
            assert_eq!(ok_resp.status, 200);
            assert_eq!(ok_resp.content_type, "image/png");
            assert_eq!(ok_resp.body, MINIMAL_1X1_PNG);
            assert_eq!(
                response_header(&ok_resp, "X-Content-Type-Options"),
                Some("nosniff")
            );
            assert_eq!(response_header(&ok_resp, "Cache-Control"), Some("no-store"));
            assert_eq!(
                response_header(&ok_resp, "Content-Security-Policy"),
                Some("default-src 'none'; sandbox")
            );
            assert_eq!(
                response_header(&ok_resp, "Access-Control-Allow-Origin"),
                Some("tauri://localhost")
            );

            // 2. Windows WebView2 映射 URL + 受信任 Origin -> 200
            let win_uri = build_test_preview_uri(
                "http://turret-preview.localhost/image",
                handle,
                &snap.repo_id,
                "Staged",
                snap.state_version,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            );
            let win_resp =
                resolve_turret_preview_uri("GET", &win_uri, Some("http://tauri.localhost"));
            assert_eq!(win_resp.status, 200);
            assert_eq!(win_resp.body, MINIMAL_1X1_PNG);

            // 3. 非受信任 Origin -> 403
            let evil_origin =
                resolve_turret_preview_uri("GET", &mac_uri, Some("https://evil.example"));
            assert_eq!(evil_origin.status, 403);
            assert!(response_header(&evil_origin, "Access-Control-Allow-Origin").is_none());

            // 4. 非法方法/路径/缺失参数 -> 400
            assert_eq!(
                resolve_turret_preview_uri("POST", &mac_uri, Some("tauri://localhost")).status,
                400
            );
            assert_eq!(
                resolve_turret_preview_uri(
                    "GET",
                    "turret-preview://localhost/secret?handle=preview://a",
                    None,
                )
                .status,
                400
            );
            assert_eq!(
                resolve_turret_preview_uri(
                    "GET",
                    "turret-preview://localhost/image?handle=preview://a",
                    None,
                )
                .status,
                400
            );

            // 5. 跨仓 / 跨基准 / 跨侧 / 指纹错配 -> 403
            let wrong_repo = build_test_preview_uri(
                "turret-preview://localhost/image",
                handle,
                "other-repo-id",
                "Staged",
                snap.state_version,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            );
            assert_eq!(
                resolve_turret_preview_uri("GET", &wrong_repo, None).status,
                403
            );

            let wrong_basis = build_test_preview_uri(
                "turret-preview://localhost/image",
                handle,
                &snap.repo_id,
                "Unstaged",
                snap.state_version,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            );
            assert_eq!(
                resolve_turret_preview_uri("GET", &wrong_basis, None).status,
                403
            );

            let wrong_side = build_test_preview_uri(
                "turret-preview://localhost/image",
                handle,
                &snap.repo_id,
                "Staged",
                snap.state_version,
                snap.index_version,
                "old",
                &new_side.fingerprint,
            );
            assert_eq!(
                resolve_turret_preview_uri("GET", &wrong_side, None).status,
                403
            );

            let wrong_fp = build_test_preview_uri(
                "turret-preview://localhost/image",
                handle,
                &snap.repo_id,
                "Staged",
                snap.state_version,
                snap.index_version,
                "new",
                "sha256:tampered-fingerprint",
            );
            assert_eq!(
                resolve_turret_preview_uri("GET", &wrong_fp, None).status,
                403
            );

            // 6. 版本错配与显式释放后均返回 404
            let wrong_ver = build_test_preview_uri(
                "turret-preview://localhost/image",
                handle,
                &snap.repo_id,
                "Staged",
                snap.state_version + 1,
                snap.index_version,
                "new",
                &new_side.fingerprint,
            );
            assert_eq!(
                resolve_turret_preview_uri("GET", &wrong_ver, None).status,
                404
            );

            commands::action_dispatch(
                format!("media.release:{handle}"),
                Some(snap.repo_id.clone()),
            )
            .await
            .expect("release preview handle");
            assert_eq!(
                resolve_turret_preview_uri("GET", &mac_uri, None).status,
                404
            );

            assert!(commands::repo_close(snap.repo_id)
                .await
                .expect("close repo after preview protocol test"));
        });
    }

    #[test]
    fn layout_write_sequence_prevents_stale_overwrite_and_rejects_git_repo_paths() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-seq-boundary")
            .expect("create temp dir");
        let app_data_dir = tmp.path().join("app-data");
        let repo_dir = tmp.path().join("git-repo");
        fs::create_dir_all(&repo_dir).expect("create git repo dir");
        run_test_git(&repo_dir, &["init", "-b", "main"]);

        // 1. 单调写入序号防乱序旧覆盖新
        let mut seq1 = ipc::LayoutSnapshot::default_main();
        seq1.repo_id = Some("repo-seq".to_string());
        seq1.width = 1200;
        seq1.write_sequence = Some(1);
        layout_save_in_dir(&app_data_dir, seq1).expect("write seq=1 must succeed");

        let mut seq2 = ipc::LayoutSnapshot::default_main();
        seq2.repo_id = Some("repo-seq".to_string());
        seq2.width = 1440;
        seq2.write_sequence = Some(2);
        seq2.expected_base_sequence = Some(1);
        layout_save_in_dir(&app_data_dir, seq2).expect("write seq=2 must succeed");

        // 落后序号、重复序号、无序号旧调用一律返回 StaleState
        let mut stale_seq1 = ipc::LayoutSnapshot::default_main();
        stale_seq1.repo_id = Some("repo-seq".to_string());
        stale_seq1.width = 1000;
        stale_seq1.write_sequence = Some(1);
        let err_stale = layout_save_in_dir(&app_data_dir, stale_seq1)
            .expect_err("stale seq=1 must be rejected");
        assert_eq!(err_stale.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            err_stale
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("stale_write_sequence")
        );

        let mut dup_seq2 = ipc::LayoutSnapshot::default_main();
        dup_seq2.repo_id = Some("repo-seq".to_string());
        dup_seq2.width = 1100;
        dup_seq2.write_sequence = Some(2);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, dup_seq2)
                .expect_err("duplicate seq=2 must be rejected")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let mut unsequenced = ipc::LayoutSnapshot::default_main();
        unsequenced.repo_id = Some("repo-seq".to_string());
        unsequenced.width = 980;
        unsequenced.write_sequence = None;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, unsequenced)
                .expect_err("unsequenced save must not overwrite sequenced entry")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let mut zero_seq = ipc::LayoutSnapshot::default_main();
        zero_seq.repo_id = Some("repo-seq".to_string());
        zero_seq.write_sequence = Some(0);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, zero_seq)
                .expect_err("writeSequence == 0 must be rejected as InvalidInput")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let loaded = layout_load_in_dir(
            &app_data_dir,
            Some("repo-seq".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("load latest layout");
        assert_eq!(loaded.width, 1440);
        assert_eq!(loaded.write_sequence, Some(2));

        // 2. 应用数据目录安全边界：拒绝 Git 仓库工作区、子目录、.git 目录、相对路径与 .. 穿越
        assert_eq!(
            validate_layout_app_data_dir(&repo_dir)
                .expect_err("git worktree root must be rejected")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_layout_app_data_dir(&repo_dir.join("nested").join("subdir"))
                .expect_err("subdir inside git worktree must be rejected")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_layout_app_data_dir(&repo_dir.join(".git"))
                .expect_err(".git dir must be rejected")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_layout_app_data_dir(Path::new("relative/app-data"))
                .expect_err("relative app_data_dir must be rejected")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_layout_app_data_dir(&app_data_dir.join("..").join("escape"))
                .expect_err("parent traversal '..' must be rejected")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
    }

    #[test]
    fn layout_load_rejects_ownership_mismatch_and_preserves_file_on_io_error() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-ownership-io")
            .expect("create temp dir");
        let app_data_dir = tmp.path().join("app-data");

        let mut layout_a = ipc::LayoutSnapshot::default_main();
        layout_a.repo_id = Some("repo-a".to_string());
        layout_a.width = 1360;
        let mut layout_b = ipc::LayoutSnapshot::default_main();
        layout_b.repo_id = Some("repo-b".to_string());
        layout_b.width = 1520;
        layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("save repo-a");
        layout_save_in_dir(&app_data_dir, layout_b).expect("save repo-b");

        // 篡改 main::repo:repo-b 条目内嵌 repoId 为 repo-a（验证 P1-02 归属校验拒绝静默改写）
        let store_path = app_data_dir.join(LAYOUT_STORE_FILE_NAME);
        let mut raw_store: serde_json::Value =
            serde_json::from_slice(&fs::read(&store_path).expect("read layout store"))
                .expect("parse store json");
        raw_store["entries"]["main::repo:repo-b"]["repoId"] = serde_json::json!("repo-a");
        fs::write(
            &store_path,
            serde_json::to_vec_pretty(&raw_store).expect("encode tampered store"),
        )
        .expect("write tampered store");

        let loaded_b = layout_load_in_dir(
            &app_data_dir,
            Some("repo-b".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("mismatched ownership must fallback safely for current entry only");
        assert_eq!(loaded_b.repo_id.as_deref(), Some("repo-b"));
        assert_eq!(loaded_b.width, ipc::DEFAULT_LAYOUT_WIDTH);

        let loaded_a = layout_load_in_dir(
            &app_data_dir,
            Some("repo-a".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("healthy sibling repo-a must stay intact");
        assert_eq!(loaded_a, layout_a);

        // 构造非 NotFound I/O 错误（将 layout-store.json 建为目录），验证读写均报错且不删除原路径
        let io_err_dir = tmp.path().join("app-data-io-err");
        let blocking_dir = io_err_dir.join(LAYOUT_STORE_FILE_NAME);
        fs::create_dir_all(&blocking_dir).expect("create blocking directory at layout-store.json");

        let load_io_err = layout_load_in_dir(&io_err_dir, None, ipc::WindowKind::Main)
            .expect_err("non-NotFound read error must fail with IoError");
        assert_eq!(load_io_err.code, ipc::AppErrorCode::IoError);
        assert!(blocking_dir.is_dir(), "original path must be preserved");

        let save_io_err = layout_save_in_dir(&io_err_dir, ipc::LayoutSnapshot::default_main())
            .expect_err("non-NotFound read error before save must fail with IoError");
        assert_eq!(save_io_err.code, ipc::AppErrorCode::IoError);
        assert!(blocking_dir.is_dir(), "original path must be preserved");
    }

    #[test]
    fn native_menu_spec_covers_all_43_actions_and_action_envelope_targets_focused_window() {
        for target in [
            crate::platform::PlatformTarget::MacOs,
            crate::platform::PlatformTarget::Windows,
        ] {
            let spec = build_native_menu_spec(target);
            let ids = spec.collect_action_ids();
            let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
            assert_eq!(
                ids.len(),
                43,
                "native menu for {target:?} must contain 43 action entries"
            );
            assert_eq!(
                unique.len(),
                43,
                "native menu for {target:?} must not duplicate action IDs"
            );
            assert!(unique.contains("view.toggle_sidebar"));
            assert!(unique.contains("repo.operation_continue"));

            // 确认 Space 未绑定到全局原生菜单加速器以免劫持文本输入空格键
            let repo_group = spec
                .groups
                .iter()
                .find(|g| g.title == "Repository")
                .expect("Repository menu group");
            let toggle_stage = repo_group
                .entries
                .iter()
                .find(|e| e.id.as_deref() == Some("working_copy.toggle_stage_selected"))
                .expect("toggle_stage_selected entry");
            assert_eq!(toggle_stage.accelerator, None);
        }

        // 定向投递到聚焦窗口
        let windows = [
            ActionTargetWindow {
                label: "main".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "repo-2".to_string(),
                focused: true,
            },
        ];
        let mut received: Vec<(String, ipc::IpcEventEnvelope<ActionDispatchEventPayload>)> =
            Vec::new();
        let delivery = dispatch_action_envelope_to_targets(
            "view.toggle_sidebar",
            None,
            &windows,
            |label, env| {
                received.push((label.to_string(), env.clone()));
                Ok(())
            },
        )
        .expect("focused window delivery must succeed");
        assert_eq!(delivery.target_window_label.as_deref(), Some("repo-2"));
        assert_eq!(delivery.delivered_labels, vec!["repo-2".to_string()]);
        assert!(!delivery.used_broadcast_fallback);
        assert_eq!(delivery.envelope.event_name, ACTION_DISPATCH_EVENT);
        assert!(delivery.envelope.seq > 0);
        assert_eq!(delivery.envelope.payload.action_id, "view.toggle_sidebar");
        assert!(!delivery.envelope.payload.invocation_id.is_empty());
        assert_eq!(received.len(), 1);

        // 无聚焦窗口时优先回退 main；无 main 时回退广播；无任何窗口或 emit 报错一律传播错误
        let unfocused_with_main = [
            ActionTargetWindow {
                label: "aux".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "main".to_string(),
                focused: false,
            },
        ];
        let main_fallback = dispatch_action_envelope_to_targets(
            "app.settings",
            None,
            &unfocused_with_main,
            |_label, _env| Ok(()),
        )
        .expect("main fallback must succeed");
        assert_eq!(main_fallback.target_window_label.as_deref(), Some("main"));
        assert!(!main_fallback.used_broadcast_fallback);

        let unfocused_no_main = [
            ActionTargetWindow {
                label: "win-1".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "win-2".to_string(),
                focused: false,
            },
        ];
        let broadcast = dispatch_action_envelope_to_targets(
            "app.about",
            None,
            &unfocused_no_main,
            |_label, _env| Ok(()),
        )
        .expect("broadcast fallback must succeed");
        assert!(broadcast.used_broadcast_fallback);
        assert_eq!(
            broadcast.delivered_labels,
            vec!["win-1".to_string(), "win-2".to_string()]
        );

        let no_win_err = dispatch_action_envelope_to_targets("app.about", None, &[], |_, _| Ok(()))
            .expect_err("zero target windows must return error");
        assert_eq!(no_win_err.code, ipc::AppErrorCode::Internal);

        let emit_err = dispatch_action_envelope_to_targets("app.about", None, &windows, |_, _| {
            Err("mock webview emit failure".to_string())
        })
        .expect_err("emit failure must propagate error");
        assert_eq!(emit_err.code, ipc::AppErrorCode::Internal);
        assert!(emit_err.message.contains("mock webview emit failure"));

        // 通过进程内监听器验证 action_dispatch("view.toggle_sidebar") 与错误传播
        struct ActionListenerGuard(u64);
        impl Drop for ActionListenerGuard {
            fn drop(&mut self) {
                let _ = unregister_action_dispatch_listener(self.0);
            }
        }
        let captured = Arc::new(StdMutex::new(Vec::<String>::new()));
        let captured_ref = Arc::clone(&captured);
        let _guard = ActionListenerGuard(register_action_dispatch_listener(move |env| {
            if env.payload.action_id == "view.toggle_sidebar" {
                lock_mutex(&captured_ref).push(env.payload.action_id.clone());
            }
            Ok(())
        }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        rt.block_on(async {
            commands::action_dispatch("view.toggle_sidebar".to_string(), None)
                .await
                .expect("view.toggle_sidebar must dispatch");
            assert!(lock_mutex(&captured)
                .iter()
                .any(|id| id == "view.toggle_sidebar"));

            let bad_exit_err = commands::action_dispatch(
                "operation.exit:unknown:op-bad".to_string(),
                Some("repo-1".to_string()),
            )
            .await
            .expect_err("unknown operation.exit verb must return InvalidInput");
            assert_eq!(bad_exit_err.code, ipc::AppErrorCode::InvalidInput);
        });
    }

    fn shared_ai_config_unit_test_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    #[test]
    fn ai_secret_routes_and_config_version_sync_enforce_security_and_monotonicity() {
        use crate::ai::keychain::{
            KeychainBackend, KeychainBackendError, KeychainManager, SecretString,
            DEFAULT_SECRET_CACHE_TTL, KEYCHAIN_SERVICE,
        };

        struct MockSecretBackend {
            entries: StdMutex<HashMap<(String, String), SecretString>>,
            get_calls: AtomicU64,
        }

        impl MockSecretBackend {
            fn new() -> Self {
                Self {
                    entries: StdMutex::new(HashMap::new()),
                    get_calls: AtomicU64::new(0),
                }
            }
        }

        impl KeychainBackend for MockSecretBackend {
            fn set_secret(
                &self,
                service: &str,
                account: &str,
                secret: &SecretString,
            ) -> Result<(), KeychainBackendError> {
                lock_mutex(&self.entries)
                    .insert((service.to_string(), account.to_string()), secret.clone());
                Ok(())
            }

            fn get_secret(
                &self,
                service: &str,
                account: &str,
            ) -> Result<SecretString, KeychainBackendError> {
                self.get_calls.fetch_add(1, Ordering::SeqCst);
                lock_mutex(&self.entries)
                    .get(&(service.to_string(), account.to_string()))
                    .cloned()
                    .ok_or(KeychainBackendError::NotFound)
            }

            fn delete_secret(
                &self,
                service: &str,
                account: &str,
            ) -> Result<(), KeychainBackendError> {
                lock_mutex(&self.entries)
                    .remove(&(service.to_string(), account.to_string()))
                    .map(|_| ())
                    .ok_or(KeychainBackendError::NotFound)
            }
        }

        struct AiConfigCleanupGuard;
        impl Drop for AiConfigCleanupGuard {
            fn drop(&mut self) {
                clear_ai_runtime_config();
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        rt.block_on(async {
            let _cfg_lock = shared_ai_config_unit_test_lock().lock().await;
            reset_ai_runtime_config_state_for_test();
            let _cleanup = AiConfigCleanupGuard;

            let tmp_meta = crate::platform::ExclusiveTempDir::new("turret-lib-ai-secret-meta")
                .expect("create temp metadata dir");
            let meta_dir = tmp_meta.path().join("app-data");

            let backend = Arc::new(MockSecretBackend::new());
            let keychain = KeychainManager::with_backend_and_app_data_dir(
                Arc::clone(&backend) as Arc<dyn KeychainBackend>,
                DEFAULT_SECRET_CACHE_TTL,
                &meta_dir,
            );
            assert_eq!(
                backend.get_calls.load(Ordering::SeqCst),
                0,
                "constructing KeychainManager must remain zero-read"
            );

            // 0. P0-07 水位为 0 时：ai.config.sync 仍严格要求正整数 configVersion >= 1；裸 ai.config.clear 仅在水位 0 且无 active 时允许幂等
            for invalid_zero_wm_sync in [
                serde_json::json!({
                    "baseUrl": "https://api.example.com/v1",
                    "model": "gpt-4o-mini"
                }),
                serde_json::json!({
                    "configVersion": serde_json::Value::Null,
                    "baseUrl": "https://api.example.com/v1",
                    "model": "gpt-4o-mini"
                }),
                serde_json::json!({
                    "configVersion": 0,
                    "baseUrl": "https://api.example.com/v1",
                    "model": "gpt-4o-mini"
                }),
                serde_json::json!({
                    "configVersion": "1",
                    "baseUrl": "https://api.example.com/v1",
                    "model": "gpt-4o-mini"
                }),
            ] {
                let err = commands::action_dispatch(
                    format!("ai.config.sync:{invalid_zero_wm_sync}"),
                    None,
                )
                .await
                .expect_err("watermark=0 sync without positive integer configVersion must fail");
                assert_eq!(err.code, ipc::AppErrorCode::InvalidInput);
                assert!(!is_ai_runtime_configured());
                assert_eq!(get_confirmed_ai_config_version(), 0);
            }
            let bare_clear_res = commands::action_dispatch("ai.config.clear".to_string(), None)
                .await
                .expect("bare ai.config.clear is idempotent when watermark == 0 and inactive");
            assert_eq!(
                bare_clear_res,
                Some(serde_json::json!({
                    "confirmedConfigVersion": 0,
                    "activeConfigVersion": serde_json::Value::Null
                }))
            );
            assert_eq!(
                commands::action_dispatch(
                    r#"ai.config.clear:{"configVersion":0}"#.to_string(),
                    None,
                )
                .await
                .expect_err("configVersion=0 clear at watermark 0 must fail")
                .code,
                ipc::AppErrorCode::InvalidInput
            );

            let v1 = 1_u64;
            let v2 = 2_u64;
            let v3 = 3_u64;
            let v4 = 4_u64;
            let v5 = 5_u64;

            // 1. R2-NEW-P1-01：ai.secret.status 纯查非敏感元数据，未配置明确返回 configured: false，严格 0 次调用 get_secret()
            let status_missing = handle_ai_secret_status_with_keychain(&keychain)
                .expect("unconfigured metadata status must return structured Ok with configured=false");
            assert_eq!(status_missing["configured"], serde_json::json!(false));
            assert_eq!(status_missing["hasBoundEndpoint"], serde_json::json!(false));
            assert_eq!(
                status_missing["endpointBindingRequired"],
                serde_json::json!(false)
            );
            assert_eq!(
                status_missing["boundEndpointFingerprint"],
                serde_json::Value::Null
            );
            assert_eq!(
                status_missing["confirmedConfigVersion"],
                serde_json::json!(0)
            );
            assert_eq!(
                status_missing["activeConfigVersion"],
                serde_json::Value::Null
            );
            assert_eq!(
                status_missing["details"]["confirmedConfigVersion"],
                serde_json::json!(0)
            );
            assert_eq!(
                status_missing["details"]["activeConfigVersion"],
                serde_json::Value::Null
            );
            assert_eq!(
                status_missing["details"]["endpointBindingRequired"],
                serde_json::json!(false)
            );
            assert_eq!(
                backend.get_calls.load(Ordering::SeqCst),
                0,
                "ai.secret.status must make 0 OS keychain get_secret calls"
            );

            // 2. ai.secret.set 拒绝空密钥、控制字符、非法 baseUrl 与坏 JSON，且错误消息零明文泄露
            assert_eq!(
                handle_ai_secret_set_with_keychain(r#"{"apiKey":"   "}"#, &keychain)
                    .expect_err("blank key must fail")
                    .code,
                ipc::AppErrorCode::InvalidInput
            );
            assert_eq!(
                handle_ai_secret_set_with_keychain("{\"apiKey\":\"sk-bad\\nctrl\"}", &keychain)
                    .expect_err("control char key must fail")
                    .code,
                ipc::AppErrorCode::InvalidInput
            );
            assert_eq!(
                handle_ai_secret_set_with_keychain(
                    r#"{"apiKey":"sk-valid-key-999","baseUrl":"http://remote.insecure.example/v1"}"#,
                    &keychain,
                )
                .expect_err("insecure remote baseUrl in ai.secret.set must fail")
                .code,
                ipc::AppErrorCode::InvalidInput
            );
            let leaked_probe = "sk-never-echo-malformed-998877";
            let malformed_err = handle_ai_secret_set_with_keychain(
                &format!("{{\"apiKey\": {leaked_probe}}}"),
                &keychain,
            )
            .expect_err("malformed json must fail");
            assert_eq!(malformed_err.code, ipc::AppErrorCode::InvalidInput);
            assert!(!malformed_err.message.contains(leaked_probe));

            // 3. 无已确认 active 配置且未传 baseUrl 时保存密钥：忽略 account/service 绕过，绝不盲目绑定默认端点
            handle_ai_secret_set_with_keychain(
                r#"{"apiKey":"sk-valid-secret-123456","account":"attacker","service":"evil.svc"}"#,
                &keychain,
            )
            .expect("valid ai.secret.set must succeed");
            {
                let entries = lock_mutex(&backend.entries);
                assert!(
                    entries.contains_key(&(KEYCHAIN_SERVICE.to_string(), "default".to_string()))
                );
                assert!(
                    !entries.contains_key(&(KEYCHAIN_SERVICE.to_string(), "attacker".to_string()))
                );
                assert!(!entries.contains_key(&("evil.svc".to_string(), "attacker".to_string())));
            }
            let status_unbound = handle_ai_secret_status_with_keychain(&keychain)
                .expect("configured unbound status");
            assert_eq!(status_unbound["configured"], serde_json::json!(true));
            assert_eq!(status_unbound["hasBoundEndpoint"], serde_json::json!(false));
            assert_eq!(
                status_unbound["endpointBindingRequired"],
                serde_json::json!(true)
            );
            assert_eq!(
                status_unbound["boundEndpointFingerprint"],
                serde_json::Value::Null
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // R2-NEW-P0-01：已配置但未绑定端点的凭据必须被生产配置校验拒绝生成（0 次 get_secret()）
            let sync_v1_unbound_check = serde_json::json!({
                "configVersion": v1,
                "baseUrl": "https://api.openai.com/v1",
                "model": "gpt-4o-mini"
            });
            let sync_v1_res =
                commands::action_dispatch(format!("ai.config.sync:{sync_v1_unbound_check}"), None)
                    .await
                    .expect("sync v1 for unbound credential rejection check");
            assert_eq!(
                sync_v1_res,
                Some(serde_json::json!({
                    "confirmedConfigVersion": v1,
                    "activeConfigVersion": v1
                }))
            );
            let unbound_gen_err = resolve_production_ai_runtime_config(
                &ipc::AiGenerateCommitRequest {
                    repo_id: "repo-unit-unbound".to_string(),
                    request_id: "req-unit-unbound".to_string(),
                    operation_id: "op-unit-unbound".to_string(),
                    index_version: 1,
                    commit_mode: ipc::AiCommitMode::Normal,
                    base_oid: None,
                    draft_revision: 1,
                    config_version: Some(v1),
                    expected_base_url: Some("https://api.openai.com/v1".to_string()),
                    expected_model: Some("gpt-4o-mini".to_string()),
                },
                &keychain,
            )
            .expect_err("configured but unbound secret must reject production generation");
            assert_eq!(unbound_gen_err.code, ipc::AppErrorCode::AuthFailed);
            assert!(!unbound_gen_err.retryable);
            assert_eq!(
                unbound_gen_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("ai_endpoint_binding_missing")
            );
            assert_eq!(
                unbound_gen_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("configured"))
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                unbound_gen_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("hasBoundEndpoint"))
                    .and_then(serde_json::Value::as_bool),
                Some(false)
            );
            assert_eq!(
                unbound_gen_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("confirmedConfigVersion"))
                    .and_then(serde_json::Value::as_u64),
                Some(v1)
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // 显式携带私有 baseUrl 保存密钥并持久化端点绑定元数据；重启新建 KeychainManager 通过非敏感元数据恢复且 0 次调用 get_secret()
            handle_ai_secret_set_with_keychain(
                r#"{"apiKey":"sk-private-bound-123456","baseUrl":"https://private.example.com/v1"}"#,
                &keychain,
            )
            .expect("ai.secret.set with explicit baseUrl must persist binding");
            let expected_private_fp =
                crate::ai::client::normalize_endpoint_fingerprint("https://private.example.com/v1")
                    .expect("normalize private fingerprint");

            let restarted_keychain = KeychainManager::with_backend_and_app_data_dir(
                Arc::clone(&backend) as Arc<dyn KeychainBackend>,
                DEFAULT_SECRET_CACHE_TTL,
                &meta_dir,
            );
            let restarted_status = handle_ai_secret_status_with_keychain(&restarted_keychain)
                .expect("restarted instance must recover non-sensitive metadata");
            assert_eq!(restarted_status["configured"], serde_json::json!(true));
            assert_eq!(restarted_status["hasBoundEndpoint"], serde_json::json!(true));
            assert_eq!(
                restarted_status["endpointBindingRequired"],
                serde_json::json!(false)
            );
            assert_eq!(
                restarted_status["boundEndpointFingerprint"],
                serde_json::json!(expected_private_fp)
            );
            assert_eq!(
                backend.get_calls.load(Ordering::SeqCst),
                0,
                "restart metadata recovery and status queries must perform 0 OS keychain get_secret calls"
            );

            // 4. ai.secret.clear 幂等清除凭据与元数据（同样 0 次 get_secret）
            handle_ai_secret_clear_with_keychain(&keychain).expect("first clear must succeed");
            handle_ai_secret_clear_with_keychain(&keychain)
                .expect("second clear must be idempotent");
            let status_after_secret_clear = handle_ai_secret_status_with_keychain(&keychain)
                .expect("status after clear returns configured=false");
            assert_eq!(
                status_after_secret_clear["configured"],
                serde_json::json!(false)
            );
            assert_eq!(
                status_after_secret_clear["hasBoundEndpoint"],
                serde_json::json!(false)
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // 5. ai.config.sync 强制固定安全策略、忽略 apiKeyConfigured 伪造并校验单调 configVersion
            let sync_v2 = serde_json::json!({
                "configVersion": v2,
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4o-mini",
                "keychainAccount": "bypass-acct",
                "allowInsecureRemoteHttp": true,
                "apiKeyConfigured": true,
                "charBudget": 8000,
                "includeRecentTitles": true,
                "recentTitleLimit": 5
            });
            commands::action_dispatch(format!("ai.config.sync:{sync_v2}"), None)
                .await
                .expect("ai.config.sync v2 must succeed");
            assert_eq!(get_confirmed_ai_config_version(), v2);
            assert_eq!(get_active_ai_config_version(), Some(v2));

            let stored_cfg =
                get_configured_ai_runtime_config().expect("active runtime config must exist");
            assert_eq!(stored_cfg.client_config.keychain_account, "default");
            assert!(!stored_cfg.client_config.allow_insecure_remote_http);

            let make_prod_req = |cfg_ver: Option<u64>, exp_url: Option<&str>, exp_model: Option<&str>| {
                ipc::AiGenerateCommitRequest {
                    repo_id: "repo-unit-cfg".to_string(),
                    request_id: "req-unit-cfg".to_string(),
                    operation_id: "op-unit-cfg".to_string(),
                    index_version: 1,
                    commit_mode: ipc::AiCommitMode::Normal,
                    base_oid: None,
                    draft_revision: 1,
                    config_version: cfg_ver,
                    expected_base_url: exp_url.map(ToString::to_string),
                    expected_model: exp_model.map(ToString::to_string),
                }
            };

            // 未配置密钥时 ai.secret.status 携带最新 confirmedConfigVersion == v2 且 0 次读钥匙串
            let status_missing_v2 = handle_ai_secret_status_with_keychain(&keychain)
                .expect("status at v2 with missing key");
            assert_eq!(status_missing_v2["configured"], serde_json::json!(false));
            assert_eq!(
                status_missing_v2["details"]["confirmedConfigVersion"],
                serde_json::json!(v2)
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // 即使前端伪造 apiKeyConfigured=true，缺少真实钥匙串凭据仍必拒绝生成（0 次读钥匙串）
            let cred_err = resolve_production_ai_runtime_config(
                &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("gpt-4o-mini")),
                &keychain,
            )
            .expect_err("must check real keychain metadata rather than apiKeyConfigured");
            assert_eq!(cred_err.code, ipc::AppErrorCode::AuthFailed);
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // 保存绑定到另一私有端点的密钥 -> 后端硬护栏必须拒绝向 https://api.example.com/v1 生成（0 次读钥匙串）
            handle_ai_secret_set_with_keychain(
                r#"{"apiKey":"sk-private-only-key","baseUrl":"https://private-only.example.com/v1"}"#,
                &keychain,
            )
            .expect("save key bound to private-only endpoint");
            let mismatch_binding_err = resolve_production_ai_runtime_config(
                &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("gpt-4o-mini")),
                &keychain,
            )
            .expect_err("endpoint binding mismatch must reject generation");
            assert_eq!(mismatch_binding_err.code, ipc::AppErrorCode::AuthFailed);
            assert_eq!(
                mismatch_binding_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("ai_endpoint_binding_mismatch")
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // 重新保存密钥（未传 baseUrl 时自动绑定当前已确认的 active 端点 https://api.example.com/v1）-> 解析成功且仍 0 次读钥匙串
            handle_ai_secret_set_with_keychain(r#"{"apiKey":"sk-real-key-99999"}"#, &keychain)
                .expect("set real key bound to active endpoint");
            let resolved = resolve_production_ai_runtime_config(
                &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("gpt-4o-mini")),
                &keychain,
            )
            .expect("resolve with matching configVersion & bound endpoint must succeed");
            assert_eq!(resolved.client_config.model, "gpt-4o-mini");
            assert_eq!(resolved.client_config.keychain_account, "default");
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // 校验请求缺失 config_version、旧 config_version、错误 expected_base_url、错误 expected_model 全部拒收
            assert_eq!(
                resolve_production_ai_runtime_config(&make_prod_req(None, None, None), &keychain)
                    .expect_err("missing config_version must fail")
                    .code,
                ipc::AppErrorCode::InvalidInput
            );
            assert_eq!(
                resolve_production_ai_runtime_config(&make_prod_req(Some(v1), None, None), &keychain)
                    .expect_err("stale config_version must fail")
                    .code,
                ipc::AppErrorCode::StaleState
            );
            assert_eq!(
                resolve_production_ai_runtime_config(
                    &make_prod_req(Some(v2), Some("https://other.example.com/v1"), Some("gpt-4o-mini")),
                    &keychain,
                )
                .expect_err("mismatched expected_base_url must fail")
                .code,
                ipc::AppErrorCode::StaleState
            );
            assert_eq!(
                resolve_production_ai_runtime_config(
                    &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("other-model")),
                    &keychain,
                )
                .expect_err("mismatched expected_model must fail")
                .code,
                ipc::AppErrorCode::StaleState
            );

            let status_ok_v2 = handle_ai_secret_status_with_keychain(&keychain)
                .expect("status ok with confirmedConfigVersion");
            assert_eq!(status_ok_v2["configured"], serde_json::json!(true));
            assert_eq!(
                status_ok_v2["details"]["confirmedConfigVersion"],
                serde_json::json!(v2)
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

            // P0-07：一旦确认版本 > 0，缺少 configVersion、null、0 与 <= v2 一律返回 StaleState 且不覆盖当前配置
            let missing_ver_payload = serde_json::json!({
                "baseUrl": "https://missing.example.com/v1",
                "model": "missing-ver-model"
            });
            let missing_ver_err =
                commands::action_dispatch(format!("ai.config.sync:{missing_ver_payload}"), None)
                    .await
                    .expect_err(
                        "omitted configVersion after confirmed version must return StaleState",
                    );
            assert_eq!(missing_ver_err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                missing_ver_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("confirmedConfigVersion"))
                    .and_then(serde_json::Value::as_u64),
                Some(v2)
            );

            let null_ver_payload = serde_json::json!({
                "configVersion": serde_json::Value::Null,
                "baseUrl": "https://null.example.com/v1",
                "model": "null-ver-model"
            });
            let null_ver_err =
                commands::action_dispatch(format!("ai.config.sync:{null_ver_payload}"), None)
                    .await
                    .expect_err(
                        "null configVersion after confirmed version must return StaleState",
                    );
            assert_eq!(null_ver_err.code, ipc::AppErrorCode::StaleState);

            for stale_ver in [0_u64, v1, v2] {
                let stale_payload = serde_json::json!({
                    "configVersion": stale_ver,
                    "baseUrl": "https://old.example.com/v1",
                    "model": "old-model"
                });
                let stale_err =
                    commands::action_dispatch(format!("ai.config.sync:{stale_payload}"), None)
                        .await
                        .expect_err("stale configVersion must return StaleState");
                assert_eq!(stale_err.code, ipc::AppErrorCode::StaleState);
                assert_eq!(
                    stale_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("stale_config_version")
                );
                assert_eq!(
                    stale_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("latestConfigVersion"))
                        .and_then(serde_json::Value::as_u64),
                    Some(v2)
                );
                assert_eq!(
                    stale_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("confirmedConfigVersion"))
                        .and_then(serde_json::Value::as_u64),
                    Some(v2)
                );
            }

            // P0-07：畸形载荷（空载荷、坏 JSON、非对象、非法 configVersion、非法远程明文 HTTP URL）绝不清空或篡改已有 active(v2)！
            for malformed_sync in [
                "ai.config.sync:".to_string(),
                "ai.config.sync:{broken-json".to_string(),
                "ai.config.sync:[1,2,3]".to_string(),
                r#"ai.config.sync:{"configVersion":"bad","baseUrl":"https://api.example.com/v1","model":"gpt-4o-mini"}"#.to_string(),
                format!(
                    "ai.config.sync:{}",
                    serde_json::json!({
                        "configVersion": v3,
                        "baseUrl": "http://remote.insecure.example/v1",
                        "model": "gpt-4o-mini",
                        "allowInsecureRemoteHttp": true
                    })
                ),
            ] {
                let err = commands::action_dispatch(malformed_sync, None)
                    .await
                    .expect_err("malformed/invalid ai.config.sync must fail");
                assert_eq!(err.code, ipc::AppErrorCode::InvalidInput);
                assert_eq!(get_confirmed_ai_config_version(), v2);
                assert_eq!(get_active_ai_config_version(), Some(v2));
                assert_eq!(
                    get_configured_ai_runtime_config()
                        .expect("malformed sync must never clear or mutate active v2")
                        .client_config
                        .model,
                    "gpt-4o-mini"
                );
            }

            // P0-07：无版本/旧版本/同版本/基线不匹配 ai.config.clear 必须拒绝且不得清除已有 active(v2)
            for stale_clear in [
                "ai.config.clear".to_string(),
                r#"ai.config.clear:{"configVersion":null}"#.to_string(),
                r#"ai.config.clear:{"configVersion":0}"#.to_string(),
                format!("ai.config.clear:{}", serde_json::json!({ "configVersion": v1 })),
                format!("ai.config.clear:{}", serde_json::json!({ "configVersion": v2 })),
                format!(
                    "ai.config.clear:{}",
                    serde_json::json!({ "configVersion": v3, "expectedBaseConfigVersion": v1 })
                ),
            ] {
                let err = commands::action_dispatch(stale_clear, None)
                    .await
                    .expect_err("missing, stale, same-version, or base-mismatch ai.config.clear must return StaleState");
                assert_eq!(err.code, ipc::AppErrorCode::StaleState);
                assert_eq!(
                    err.details
                        .as_ref()
                        .and_then(|d| d.get("confirmedConfigVersion"))
                        .and_then(serde_json::Value::as_u64),
                    Some(v2)
                );
                assert_eq!(
                    err.details
                        .as_ref()
                        .and_then(|d| d.get("activeConfigVersion"))
                        .and_then(serde_json::Value::as_u64),
                    Some(v2)
                );
                assert_eq!(get_confirmed_ai_config_version(), v2);
                assert!(is_ai_runtime_configured());
            }

            let bad_base_err = commands::action_dispatch(
                format!(
                    "ai.config.clear:{}",
                    serde_json::json!({ "configVersion": v3, "expectedBaseConfigVersion": "bad" })
                ),
                None,
            )
            .await
            .expect_err("non-integer expectedBaseConfigVersion must fail with InvalidInput");
            assert_eq!(bad_base_err.code, ipc::AppErrorCode::InvalidInput);
            assert_eq!(
                bad_base_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("invalid_expected_base_config_version")
            );
            assert!(is_ai_runtime_configured());

            // 合法版本化清除（严格大于水位 v4 > v2 且匹配基线 expectedBaseConfigVersion = v2）清除活跃配置并推进单调水位至 v4
            let clear_ok_res = commands::action_dispatch(
                format!(
                    "ai.config.clear:{}",
                    serde_json::json!({ "configVersion": v4, "expectedBaseConfigVersion": v2 })
                ),
                None,
            )
            .await
            .expect("versioned ai.config.clear > watermark with matching baseline must succeed");
            assert_eq!(
                clear_ok_res,
                Some(serde_json::json!({
                    "confirmedConfigVersion": v4,
                    "activeConfigVersion": serde_json::Value::Null
                }))
            );
            assert!(!is_ai_runtime_configured());
            assert_eq!(get_active_ai_config_version(), None);
            assert_eq!(get_confirmed_ai_config_version(), v4);
            let status_after_clear = handle_ai_secret_status_with_keychain(&keychain)
                .expect("status after config clear still returns watermark");
            assert_eq!(
                status_after_clear["details"]["confirmedConfigVersion"],
                serde_json::json!(v4)
            );
            assert_eq!(
                status_after_clear["activeConfigVersion"],
                serde_json::Value::Null
            );
            for blocked in [
                &sync_v2,
                &serde_json::json!({
                    "configVersion": v4,
                    "baseUrl": "https://api.example.com/v1",
                    "model": "gpt-4.1-mini"
                }),
                &missing_ver_payload,
                &null_ver_payload,
            ] {
                let err = commands::action_dispatch(format!("ai.config.sync:{blocked}"), None)
                    .await
                    .expect_err("old/unversioned sync must not resurrect config after clear");
                assert_eq!(err.code, ipc::AppErrorCode::StaleState);
                assert!(!is_ai_runtime_configured());
            }

            // 仅严格递增版本 v5 才允许重新生效
            let valid_v5 = serde_json::json!({
                "configVersion": v5,
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4.1"
            });
            commands::action_dispatch(format!("ai.config.sync:{valid_v5}"), None)
                .await
                .expect("strictly newer v5 after clear must succeed");
            assert_eq!(get_confirmed_ai_config_version(), v5);
            assert_eq!(get_active_ai_config_version(), Some(v5));
            assert_eq!(
                get_configured_ai_runtime_config()
                    .expect("v5 active")
                    .client_config
                    .model,
                "gpt-4.1"
            );
            assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);
        });
    }

    #[test]
    fn ai_production_entry_binds_window_label_for_scoped_window_cancellation() {
        use crate::ai::keychain::{
            KeychainBackend, KeychainBackendError, KeychainManager, SecretString,
            DEFAULT_SECRET_CACHE_TTL,
        };
        use std::io::Read as _;
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        struct LocalMemBackend {
            entries: StdMutex<HashMap<(String, String), SecretString>>,
        }
        impl KeychainBackend for LocalMemBackend {
            fn set_secret(
                &self,
                service: &str,
                account: &str,
                secret: &SecretString,
            ) -> Result<(), KeychainBackendError> {
                lock_mutex(&self.entries)
                    .insert((service.to_string(), account.to_string()), secret.clone());
                Ok(())
            }
            fn get_secret(
                &self,
                service: &str,
                account: &str,
            ) -> Result<SecretString, KeychainBackendError> {
                lock_mutex(&self.entries)
                    .get(&(service.to_string(), account.to_string()))
                    .cloned()
                    .ok_or(KeychainBackendError::NotFound)
            }
            fn delete_secret(
                &self,
                service: &str,
                account: &str,
            ) -> Result<(), KeychainBackendError> {
                lock_mutex(&self.entries)
                    .remove(&(service.to_string(), account.to_string()))
                    .map(|_| ())
                    .ok_or(KeychainBackendError::NotFound)
            }
        }

        struct AiConfigCleanupGuard;
        impl Drop for AiConfigCleanupGuard {
            fn drop(&mut self) {
                clear_ai_runtime_config();
            }
        }

        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-p1-06-window-label")
            .expect("create temp dir");
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        run_test_git(&repo_dir, &["init", "-b", "main"]);
        run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
        run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
        fs::write(repo_dir.join("README.md"), "init\n").expect("write README.md");
        run_test_git(&repo_dir, &["add", "README.md"]);
        run_test_git(&repo_dir, &["commit", "-m", "init"]);
        fs::write(repo_dir.join("feature.rs"), "pub fn p1_06() {}\n").expect("write feature.rs");
        run_test_git(&repo_dir, &["add", "feature.rs"]);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local mock SSE listener");
        let port = listener.local_addr().expect("listener addr").port();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let server_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut req_buf = [0u8; 4096];
                let _ = stream.read(&mut req_buf);
                let chunk = serde_json::json!({
                    "id": "chatcmpl-p1-06",
                    "object": "chat.completion.chunk",
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "feat(window): scoped cancel " },
                        "finish_reason": serde_json::Value::Null
                    }]
                });
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\ndata: {chunk}\n\n"
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stop_rx.recv_timeout(Duration::from_secs(3));
            }
        });

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread runtime");

        rt.block_on(async {
            let _cfg_lock = shared_ai_config_unit_test_lock().lock().await;
            clear_ai_runtime_config();
            let _cleanup = AiConfigCleanupGuard;

            let snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
                .await
                .expect("open repo for P1-06");

            let next_ver = get_confirmed_ai_config_version() + 1;
            let sync_payload = serde_json::json!({
                "configVersion": next_ver,
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                "model": "local-window-model"
            });
            commands::action_dispatch(format!("ai.config.sync:{sync_payload}"), None)
                .await
                .expect("sync local AI runtime config");

            let backend = Arc::new(LocalMemBackend {
                entries: StdMutex::new(HashMap::new()),
            });
            let keychain = KeychainManager::with_backend(
                backend as Arc<dyn KeychainBackend>,
                DEFAULT_SECRET_CACHE_TTL,
            );
            keychain
                .set_api_key_for_endpoint(
                    "default",
                    SecretString::new("sk-p1-06-window-key"),
                    &format!("http://127.0.0.1:{port}/v1"),
                )
                .expect("seed local keychain bound to local endpoint");

            let saw_delta = Arc::new(AtomicBool::new(false));
            let saw_delta_cb = Arc::clone(&saw_delta);
            let req = ipc::AiGenerateCommitRequest {
                repo_id: snap.repo_id.clone(),
                request_id: "req-p1-06-win-scoped".to_string(),
                operation_id: "op-p1-06-win-scoped".to_string(),
                index_version: snap.index_version,
                commit_mode: ipc::AiCommitMode::Normal,
                base_oid: snap.head_oid.clone(),
                draft_revision: 1,
                config_version: Some(next_ver),
                expected_base_url: Some(format!("http://127.0.0.1:{port}/v1")),
                expected_model: Some("local-window-model".to_string()),
            };

            let gen_task = tokio::spawn(async move {
                commands::ai_generate_commit_message_production_with_keychain_and_window(
                    req,
                    &keychain,
                    Some("  win-ai-p1-06  ".to_string()),
                    move |frame| {
                        if matches!(frame, ipc::IpcStreamFrame::Delta { .. }) {
                            saw_delta_cb.store(true, Ordering::SeqCst);
                        }
                        Ok(())
                    },
                )
                .await
            });

            let deadline = Instant::now() + Duration::from_secs(3);
            while !saw_delta.load(Ordering::SeqCst) {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for AI Delta in P1-06 window-label test"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            // 取消无关窗口绝不误杀 win-ai-p1-06 的在途请求
            assert_eq!(cancel_ai_generations_for_window("unrelated-window"), 0);
            // 取消绑定的来源窗口标签立即精准中止该窗口的在途 AI 请求
            assert_eq!(cancel_ai_generations_for_window("win-ai-p1-06"), 1);

            let err = gen_task
                .await
                .expect("join P1-06 generation task")
                .expect_err("window-scoped cancellation must cancel in-flight AI request");
            assert_eq!(err.code, ipc::AppErrorCode::Cancelled);

            assert!(commands::repo_close(snap.repo_id)
                .await
                .expect("close repo after P1-06"));
        });

        let _ = stop_tx.send(());
        let _ = server_thread.join();
    }

    #[test]
    fn ai_cancel_generation_requires_active_session_and_confirms_underlying_cancel() {
        let empty_err = commands::ai_cancel_generation("   ".to_string())
            .expect_err("blank request_id must fail");
        assert_eq!(empty_err.code, ipc::AppErrorCode::InvalidInput);

        // 不存在的 request_id 必须明确返回 StaleState + ai_request_not_found，绝不静默 Ok(())
        let missing_id = "req-10e-p0-06-missing-99";
        let missing_err = commands::ai_cancel_generation(missing_id.to_string())
            .expect_err("missing request_id must not silently succeed");
        assert_eq!(missing_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_request_not_found")
        );
        assert_eq!(
            missing_err
                .details
                .as_ref()
                .and_then(|d| d.get("requestId"))
                .and_then(serde_json::Value::as_str),
            Some(missing_id)
        );

        // 活跃会话命中后确认取消底层句柄与上下文令牌
        let active_id = "req-10e-p0-06-active-01";
        let (cancel_handle, context_cancel) =
            register_ai_session_or_consume_pre_cancel(active_id, "repo-cancel-test", None)
                .expect("register active session")
                .expect("session must be active");
        commands::ai_cancel_generation(active_id.to_string())
            .expect("cancelling active session must succeed");
        assert!(cancel_handle.is_cancelled());
        assert!(context_cancel.is_cancelled());

        // 结束会话后再次调用 ai_cancel_generation 必须返回 ai_request_not_found
        finish_ai_session(active_id);
        let finished_err = commands::ai_cancel_generation(active_id.to_string())
            .expect_err("cancelling already-finished session must fail explicitly");
        assert_eq!(finished_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            finished_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_request_not_found")
        );
    }

    #[test]
    fn layout_optimistic_concurrency_enforces_writer_id_epoch_and_sequence() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-writer-epoch")
            .expect("create temp dir");
        let app_data_dir = tmp.path().join("app-data");

        // 1. 非法 writerId / writeEpoch == 0 必须拒绝 InvalidInput
        let mut blank_writer = ipc::LayoutSnapshot::default_main();
        blank_writer.repo_id = Some("repo-conc".to_string());
        blank_writer.writer_id = Some("   ".to_string());
        assert_eq!(
            layout_save_in_dir(&app_data_dir, blank_writer)
                .expect_err("blank writerId must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut zero_epoch = ipc::LayoutSnapshot::default_main();
        zero_epoch.repo_id = Some("repo-conc".to_string());
        zero_epoch.writer_id = Some("win-a".to_string());
        zero_epoch.write_epoch = Some(0);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, zero_epoch)
                .expect_err("writeEpoch == 0 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        // 2. 窗口 A 连续写入 (epoch=1, seq=1 -> seq=2) 并验证加载回填
        let mut win_a_1 = ipc::LayoutSnapshot::default_main();
        win_a_1.repo_id = Some("repo-conc".to_string());
        win_a_1.width = 1280;
        win_a_1.writer_id = Some("win-a".to_string());
        win_a_1.write_epoch = Some(1);
        win_a_1.write_sequence = Some(1);
        layout_save_in_dir(&app_data_dir, win_a_1).expect("win-a seq=1 must succeed");

        let mut win_a_2 = ipc::LayoutSnapshot::default_main();
        win_a_2.repo_id = Some("repo-conc".to_string());
        win_a_2.width = 1360;
        win_a_2.writer_id = Some("win-a".to_string());
        win_a_2.write_epoch = Some(1);
        win_a_2.write_sequence = Some(2);
        win_a_2.expected_base_writer_id = Some("win-a".to_string());
        win_a_2.expected_base_epoch = Some(1);
        win_a_2.expected_base_sequence = Some(1);
        layout_save_in_dir(&app_data_dir, win_a_2).expect("win-a seq=2 must succeed");

        let loaded_a = layout_load_in_dir(
            &app_data_dir,
            Some("repo-conc".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("load win-a layout");
        assert_eq!(loaded_a.width, 1360);
        assert_eq!(loaded_a.writer_id.as_deref(), Some("win-a"));
        assert_eq!(loaded_a.write_epoch, Some(1));
        assert_eq!(loaded_a.write_sequence, Some(2));

        // 3. 窗口 B 尝试同代次覆盖（epoch=1, seq=3）或更高代次旧序号（epoch=2, seq=2）或无 writerId 覆盖，一律返回 stale_layout_writer
        let mut win_b_same_epoch = ipc::LayoutSnapshot::default_main();
        win_b_same_epoch.repo_id = Some("repo-conc".to_string());
        win_b_same_epoch.width = 1500;
        win_b_same_epoch.writer_id = Some("win-b".to_string());
        win_b_same_epoch.write_epoch = Some(1);
        win_b_same_epoch.write_sequence = Some(3);
        let err_same_ep = layout_save_in_dir(&app_data_dir, win_b_same_epoch)
            .expect_err("different writer with same epoch must be rejected");
        assert_eq!(err_same_ep.code, ipc::AppErrorCode::StaleState);
        let d = err_same_ep.details.as_ref().expect("stale details");
        assert_eq!(d["reason"], serde_json::json!("stale_layout_writer"));
        assert_eq!(d["existingWriterId"], serde_json::json!("win-a"));
        assert_eq!(d["incomingWriterId"], serde_json::json!("win-b"));
        assert_eq!(d["existingWriteEpoch"], serde_json::json!(1));
        assert_eq!(d["incomingWriteEpoch"], serde_json::json!(1));
        assert_eq!(d["existingWriteSequence"], serde_json::json!(2));
        assert_eq!(d["incomingWriteSequence"], serde_json::json!(3));

        let mut win_b_low_seq = ipc::LayoutSnapshot::default_main();
        win_b_low_seq.repo_id = Some("repo-conc".to_string());
        win_b_low_seq.writer_id = Some("win-b".to_string());
        win_b_low_seq.write_epoch = Some(2);
        win_b_low_seq.write_sequence = Some(2);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, win_b_low_seq)
                .expect_err("different writer with stale sequence must fail")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let mut no_writer = ipc::LayoutSnapshot::default_main();
        no_writer.repo_id = Some("repo-conc".to_string());
        no_writer.write_sequence = Some(9);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, no_writer)
                .expect_err("unidentified writer must not overwrite tracked writer")
                .code,
            ipc::AppErrorCode::StaleState
        );

        // P1-07：在已有完整 (writerId, writeEpoch, writeSequence) 记录时，缺少 writerId 或 writeEpoch 的不完整写入（即使序号/代次更高）必须返回 StaleState
        let mut no_writer_high_epoch = ipc::LayoutSnapshot::default_main();
        no_writer_high_epoch.repo_id = Some("repo-conc".to_string());
        no_writer_high_epoch.width = 1700;
        no_writer_high_epoch.writer_id = None;
        no_writer_high_epoch.write_epoch = Some(2);
        no_writer_high_epoch.write_sequence = Some(3);
        let err_no_writer_high = layout_save_in_dir(&app_data_dir, no_writer_high_epoch)
            .expect_err("missing writerId with higher epoch/seq must return StaleState");
        assert_eq!(err_no_writer_high.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            err_no_writer_high
                .details
                .as_ref()
                .and_then(|val| val.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("stale_layout_writer")
        );

        let mut same_writer_no_epoch = ipc::LayoutSnapshot::default_main();
        same_writer_no_epoch.repo_id = Some("repo-conc".to_string());
        same_writer_no_epoch.width = 1710;
        same_writer_no_epoch.writer_id = Some("win-a".to_string());
        same_writer_no_epoch.write_epoch = None;
        same_writer_no_epoch.write_sequence = Some(3);
        let err_same_no_epoch = layout_save_in_dir(&app_data_dir, same_writer_no_epoch)
            .expect_err("same writer missing writeEpoch must return StaleState");
        assert_eq!(err_same_no_epoch.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            err_same_no_epoch
                .details
                .as_ref()
                .and_then(|val| val.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("stale_layout_writer")
        );

        let mut other_writer_no_epoch = ipc::LayoutSnapshot::default_main();
        other_writer_no_epoch.repo_id = Some("repo-conc".to_string());
        other_writer_no_epoch.width = 1720;
        other_writer_no_epoch.writer_id = Some("win-b".to_string());
        other_writer_no_epoch.write_epoch = None;
        other_writer_no_epoch.write_sequence = Some(3);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, other_writer_no_epoch)
                .expect_err("other writer missing writeEpoch must return StaleState")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let mut same_writer_no_seq = ipc::LayoutSnapshot::default_main();
        same_writer_no_seq.repo_id = Some("repo-conc".to_string());
        same_writer_no_seq.width = 1730;
        same_writer_no_seq.writer_id = Some("win-a".to_string());
        same_writer_no_seq.write_epoch = Some(1);
        same_writer_no_seq.write_sequence = None;
        assert_eq!(
            layout_save_in_dir(&app_data_dir, same_writer_no_seq)
                .expect_err("same writer missing writeSequence must return StaleState")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let untouched_a = layout_load_in_dir(
            &app_data_dir,
            Some("repo-conc".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("incomplete writes must leave existing record untouched");
        assert_eq!(untouched_a.width, 1360);
        assert_eq!(untouched_a.writer_id.as_deref(), Some("win-a"));
        assert_eq!(untouched_a.write_epoch, Some(1));
        assert_eq!(untouched_a.write_sequence, Some(2));

        // 4. 窗口 B 同时递增代次与序号 (epoch=2, seq=3) 且携带匹配基线 (win-a, 1, 2) 成功接管；随后旧窗口 A 延迟写入被拒绝
        let mut win_b_takeover = ipc::LayoutSnapshot::default_main();
        win_b_takeover.repo_id = Some("repo-conc".to_string());
        win_b_takeover.width = 1600;
        win_b_takeover.writer_id = Some("win-b".to_string());
        win_b_takeover.write_epoch = Some(2);
        win_b_takeover.write_sequence = Some(3);
        win_b_takeover.expected_base_writer_id = Some("win-a".to_string());
        win_b_takeover.expected_base_epoch = Some(1);
        win_b_takeover.expected_base_sequence = Some(2);
        layout_save_in_dir(&app_data_dir, win_b_takeover)
            .expect("win-b takeover with higher epoch, seq & matching baseline must succeed");

        let mut stale_win_a = ipc::LayoutSnapshot::default_main();
        stale_win_a.repo_id = Some("repo-conc".to_string());
        stale_win_a.width = 1111;
        stale_win_a.writer_id = Some("win-a".to_string());
        stale_win_a.write_epoch = Some(1);
        stale_win_a.write_sequence = Some(4);
        let err_old_a = layout_save_in_dir(&app_data_dir, stale_win_a)
            .expect_err("old window A must be rejected after B takeover");
        assert_eq!(err_old_a.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            err_old_a
                .details
                .as_ref()
                .and_then(|val| val.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("stale_layout_writer")
        );

        let loaded_b = layout_load_in_dir(
            &app_data_dir,
            Some("repo-conc".to_string()),
            ipc::WindowKind::Main,
        )
        .expect("load taken-over layout");
        assert_eq!(loaded_b.width, 1600);
        assert_eq!(loaded_b.writer_id.as_deref(), Some("win-b"));
        assert_eq!(loaded_b.write_epoch, Some(2));
        assert_eq!(loaded_b.write_sequence, Some(3));
        assert_eq!(loaded_b.expected_base_writer_id, None);
        assert_eq!(loaded_b.expected_base_epoch, None);
        assert_eq!(loaded_b.expected_base_sequence, None);
    }

    #[test]
    fn layout_save_rejects_stale_baseline_after_io_failure_five_step_p0_10() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-p0-10-baseline-cas")
            .expect("create temp dir");
        let app_data_dir = tmp.path().join("app-data");
        let repo_id = Some("repo-p0-10".to_string());

        // 非法基线字段与空盘声明非空基线均应拒绝
        let mut zero_base_ep = ipc::LayoutSnapshot::default_main();
        zero_base_ep.repo_id = repo_id.clone();
        zero_base_ep.expected_base_epoch = Some(0);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, zero_base_ep)
                .expect_err("expectedBaseEpoch == 0 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut zero_base_seq = ipc::LayoutSnapshot::default_main();
        zero_base_seq.repo_id = repo_id.clone();
        zero_base_seq.expected_base_sequence = Some(0);
        assert_eq!(
            layout_save_in_dir(&app_data_dir, zero_base_seq)
                .expect_err("expectedBaseSequence == 0 must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut blank_base_writer = ipc::LayoutSnapshot::default_main();
        blank_base_writer.repo_id = repo_id.clone();
        blank_base_writer.expected_base_writer_id = Some("   ".to_string());
        assert_eq!(
            layout_save_in_dir(&app_data_dir, blank_base_writer)
                .expect_err("blank expectedBaseWriterId must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );

        let mut ghost_base = ipc::LayoutSnapshot::default_main();
        ghost_base.repo_id = repo_id.clone();
        ghost_base.writer_id = Some("win-a".to_string());
        ghost_base.write_epoch = Some(1);
        ghost_base.write_sequence = Some(1);
        ghost_base.expected_base_writer_id = Some("ghost".to_string());
        ghost_base.expected_base_epoch = Some(1);
        ghost_base.expected_base_sequence = Some(1);
        let ghost_err = layout_save_in_dir(&app_data_dir, ghost_base)
            .expect_err("non-empty baseline on empty disk must be rejected");
        assert_eq!(ghost_err.code, ipc::AppErrorCode::StaleState);

        // 步骤 1：窗口 A 首次成功写入 (A, 1, 1)
        let mut a_v1 = ipc::LayoutSnapshot::default_main();
        a_v1.repo_id = repo_id.clone();
        a_v1.width = 1280;
        a_v1.sidebar_ratio = 0.20;
        a_v1.middle_ratio = 0.45;
        a_v1.right_ratio = 0.35;
        a_v1.writer_id = Some("win-a".to_string());
        a_v1.write_epoch = Some(1);
        a_v1.write_sequence = Some(1);
        layout_save_in_dir(&app_data_dir, a_v1).expect("step 1: A saves (A,1,1)");

        // 步骤 2：窗口 B 读取磁盘获得基线 (A, 1, 1)
        let b_read = layout_load_in_dir(&app_data_dir, repo_id.clone(), ipc::WindowKind::Main)
            .expect("step 2: B loads (A,1,1)");
        assert_eq!(b_read.writer_id.as_deref(), Some("win-a"));
        assert_eq!(b_read.write_epoch, Some(1));
        assert_eq!(b_read.write_sequence, Some(1));

        // 步骤 3：窗口 B 携带基线 (A, 1, 1) 尝试写 (B, 2, 2)，模拟底层磁盘普通 I/O 失败（磁盘保持 (A, 1, 1)）
        let mut b_v2 = ipc::LayoutSnapshot::default_main();
        b_v2.repo_id = repo_id.clone();
        b_v2.width = 1120;
        b_v2.sidebar_ratio = 0.18;
        b_v2.middle_ratio = 0.47;
        b_v2.right_ratio = 0.35;
        b_v2.writer_id = Some("win-b".to_string());
        b_v2.write_epoch = Some(2);
        b_v2.write_sequence = Some(2);
        b_v2.expected_base_writer_id = b_read.writer_id.clone();
        b_v2.expected_base_epoch = b_read.write_epoch;
        b_v2.expected_base_sequence = b_read.write_sequence;
        let io_err = layout_save_in_dir_with_writer(&app_data_dir, b_v2, |_, _| {
            Err(ipc::AppError::io_error(
                "simulated transient disk I/O error",
            ))
        })
        .expect_err("step 3: simulated ordinary I/O failure must return IoError");
        assert_eq!(io_err.code, ipc::AppErrorCode::IoError);

        // 步骤 4：窗口 A 基于 (A, 1, 1) 成功写入新布局 (A, 1, 2)
        let mut a_v2 = ipc::LayoutSnapshot::default_main();
        a_v2.repo_id = repo_id.clone();
        a_v2.width = 1520;
        a_v2.sidebar_ratio = 0.25;
        a_v2.middle_ratio = 0.40;
        a_v2.right_ratio = 0.35;
        a_v2.writer_id = Some("win-a".to_string());
        a_v2.write_epoch = Some(1);
        a_v2.write_sequence = Some(2);
        a_v2.expected_base_writer_id = Some("win-a".to_string());
        a_v2.expected_base_epoch = Some(1);
        a_v2.expected_base_sequence = Some(1);
        layout_save_in_dir(&app_data_dir, a_v2).expect("step 4: A saves (A,1,2)");

        let store_path = app_data_dir.join(LAYOUT_STORE_FILE_NAME);
        let raw_bytes_after_a_v2 =
            fs::read(&store_path).expect("read layout-store.json after A v2");

        // 步骤 5：窗口 B 未重读调用 flush() 生成更高版本 (B, 2, 3) 携带旧基线 (A, 1, 1) -> 后端必须因基线不符拒绝覆盖！
        let mut b_stale_flush = ipc::LayoutSnapshot::default_main();
        b_stale_flush.repo_id = repo_id.clone();
        b_stale_flush.width = 1040;
        b_stale_flush.sidebar_ratio = 0.16;
        b_stale_flush.middle_ratio = 0.49;
        b_stale_flush.right_ratio = 0.35;
        b_stale_flush.writer_id = Some("win-b".to_string());
        b_stale_flush.write_epoch = Some(2);
        b_stale_flush.write_sequence = Some(3);
        b_stale_flush.expected_base_writer_id = b_read.writer_id.clone();
        b_stale_flush.expected_base_epoch = b_read.write_epoch;
        b_stale_flush.expected_base_sequence = b_read.write_sequence;
        let conflict_err = layout_save_in_dir(&app_data_dir, b_stale_flush)
            .expect_err("step 5: B flush with stale baseline (A,1,1) must be rejected");
        assert_eq!(conflict_err.code, ipc::AppErrorCode::StaleState);
        let details = conflict_err.details.as_ref().expect("conflict details");
        assert_eq!(
            details["reason"],
            serde_json::json!("stale_layout_base_version")
        );
        assert_eq!(details["existingWriterId"], serde_json::json!("win-a"));
        assert_eq!(details["existingWriteEpoch"], serde_json::json!(1));
        assert_eq!(details["existingWriteSequence"], serde_json::json!(2));
        assert_eq!(details["expectedBaseWriterId"], serde_json::json!("win-a"));
        assert_eq!(details["expectedBaseEpoch"], serde_json::json!(1));
        assert_eq!(details["expectedBaseSequence"], serde_json::json!(1));

        // 同样验证缺失基线字段的更高版本写入 (B, 2, 3) 也必须被拒绝
        let mut b_missing_base = ipc::LayoutSnapshot::default_main();
        b_missing_base.repo_id = repo_id.clone();
        b_missing_base.width = 1040;
        b_missing_base.writer_id = Some("win-b".to_string());
        b_missing_base.write_epoch = Some(2);
        b_missing_base.write_sequence = Some(3);
        let missing_base_err = layout_save_in_dir(&app_data_dir, b_missing_base)
            .expect_err("higher (B,2,3) without baseline must also be rejected");
        assert_eq!(missing_base_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            missing_base_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("stale_layout_base_version")
        );

        // 验证磁盘文件字节级完好无损，A 的 (A, 1, 2) 布局未被覆盖
        assert_eq!(
            fs::read(&store_path).expect("re-read layout-store.json"),
            raw_bytes_after_a_v2,
            "rejected stale baseline saves must leave layout-store.json byte-identical"
        );
        let intact_a = layout_load_in_dir(&app_data_dir, repo_id.clone(), ipc::WindowKind::Main)
            .expect("reload intact A layout");
        assert_eq!(intact_a.width, 1520);
        assert!((intact_a.sidebar_ratio - 0.25).abs() < 1e-6);
        assert_eq!(intact_a.writer_id.as_deref(), Some("win-a"));
        assert_eq!(intact_a.write_epoch, Some(1));
        assert_eq!(intact_a.write_sequence, Some(2));

        // 补充验证：窗口 B 显式重读 (A, 1, 2) 更新基线后再提交 (B, 2, 3) 成功接管
        let mut b_reloaded_takeover = ipc::LayoutSnapshot::default_main();
        b_reloaded_takeover.repo_id = repo_id.clone();
        b_reloaded_takeover.width = 1600;
        b_reloaded_takeover.writer_id = Some("win-b".to_string());
        b_reloaded_takeover.write_epoch = Some(2);
        b_reloaded_takeover.write_sequence = Some(3);
        b_reloaded_takeover.expected_base_writer_id = intact_a.writer_id.clone();
        b_reloaded_takeover.expected_base_epoch = intact_a.write_epoch;
        b_reloaded_takeover.expected_base_sequence = intact_a.write_sequence;
        layout_save_in_dir(&app_data_dir, b_reloaded_takeover)
            .expect("B takeover after re-reading (A,1,2) must succeed");

        let final_b = layout_load_in_dir(&app_data_dir, repo_id, ipc::WindowKind::Main)
            .expect("reload B layout after valid takeover");
        assert_eq!(final_b.width, 1600);
        assert_eq!(final_b.writer_id.as_deref(), Some("win-b"));
        assert_eq!(final_b.write_epoch, Some(2));
        assert_eq!(final_b.write_sequence, Some(3));
    }

    #[test]
    fn menu_sync_updates_window_context_enriches_envelope_blocks_disabled_and_targets_hook_window()
    {
        struct MenuContextCleanupGuard(&'static [&'static str]);
        impl Drop for MenuContextCleanupGuard {
            fn drop(&mut self) {
                for label in self.0 {
                    clear_window_menu_context(Some(label));
                }
            }
        }
        let _cleanup = MenuContextCleanupGuard(&["menu-sync-win-a", "menu-sync-win-b"]);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        rt.block_on(async {
            let sync_a = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-menu-alpha",
                "selectionEpoch": 7,
                "items": [
                    { "id": "working_copy.stage_all", "enabled": true },
                    { "id": "working_copy.unstage_all", "enabled": false },
                    { "id": "view.ignore_whitespace", "enabled": true, "checked": true }
                ]
            });
            commands::action_dispatch(
                format!("menu.sync:{sync_a}"),
                Some("repo-menu-alpha".to_string()),
            )
            .await
            .expect("menu.sync for win-a must succeed");

            let sync_b = serde_json::json!({
                "windowLabel": "menu-sync-win-b",
                "repoId": "repo-menu-beta",
                "selectionEpoch": 3,
                "items": [
                    { "id": "working_copy.stage_all", "enabled": false }
                ]
            });
            commands::action_dispatch(
                format!("menu.sync:{sync_b}"),
                Some("repo-menu-beta".to_string()),
            )
            .await
            .expect("menu.sync for win-b must succeed");
        });

        let ctx_a = get_window_menu_context("menu-sync-win-a").expect("ctx_a cached");
        assert_eq!(ctx_a.repo_id.as_deref(), Some("repo-menu-alpha"));
        assert_eq!(ctx_a.selection_epoch, Some(7));
        assert_eq!(
            ctx_a.items.get("view.ignore_whitespace"),
            Some(&MenuItemSyncState {
                enabled: true,
                checked: Some(true),
            })
        );

        let windows = [
            ActionTargetWindow {
                label: "menu-sync-win-a".to_string(),
                focused: true,
            },
            ActionTargetWindow {
                label: "menu-sync-win-b".to_string(),
                focused: false,
            },
        ];

        // 1. 启用的原生菜单项定向投递至聚焦窗口并自动附带 windowLabel / repoId / selectionEpoch
        let mut emitted = Vec::new();
        let delivery = dispatch_native_menu_action_to_targets(
            "working_copy.stage_all",
            None,
            &windows,
            |label, env| {
                emitted.push((label.to_string(), env.clone()));
                Ok(())
            },
        )
        .expect("enabled menu action dispatch must succeed")
        .expect("enabled menu action must produce delivery");
        assert_eq!(
            delivery.target_window_label.as_deref(),
            Some("menu-sync-win-a")
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].0, "menu-sync-win-a");
        assert_eq!(
            delivery.envelope.payload.window_label.as_deref(),
            Some("menu-sync-win-a")
        );
        assert_eq!(
            delivery.envelope.payload.repo_id.as_deref(),
            Some("repo-menu-alpha")
        );
        assert_eq!(delivery.envelope.payload.selection_epoch, Some(7));

        // 2. 在目标窗口缓存中明确 enabled == false 的动作必须直接忽略不派发
        let mut disabled_emitted = Vec::new();
        let suppressed = dispatch_native_menu_action_to_targets(
            "working_copy.unstage_all",
            None,
            &windows,
            |label, env| {
                disabled_emitted.push((label.to_string(), env.clone()));
                Ok(())
            },
        )
        .expect("disabled menu action must not error");
        assert!(suppressed.is_none());
        assert!(disabled_emitted.is_empty());

        // 2.5 P0-11：双无焦点非主窗口时原生菜单必须跳过派发（零广播），绝不向多窗口兜底广播
        let unfocused_non_main = [
            ActionTargetWindow {
                label: "menu-sync-win-a".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "menu-sync-win-b".to_string(),
                focused: false,
            },
        ];
        let mut broadcast_emitted = Vec::new();
        for action_id in ["working_copy.stage_all", "app.about"] {
            let skipped = dispatch_native_menu_action_to_targets(
                action_id,
                None,
                &unfocused_non_main,
                |label, env| {
                    broadcast_emitted.push((label.to_string(), env.clone()));
                    Ok(())
                },
            )
            .expect("unfocused non-main native menu dispatch must cleanly skip");
            assert!(
                skipped.is_none(),
                "native menu action '{action_id}' must skip instead of broadcasting"
            );
        }
        assert!(
            broadcast_emitted.is_empty(),
            "native menu dispatch must emit zero events when neither focused nor main exists"
        );

        // 无焦点但存在 main 窗口时仅定向投递至 main（非广播）
        let unfocused_with_main_for_menu = [
            ActionTargetWindow {
                label: "menu-sync-win-a".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "main".to_string(),
                focused: false,
            },
        ];
        let mut main_emitted = Vec::new();
        let main_delivery = dispatch_native_menu_action_to_targets(
            "app.about",
            None,
            &unfocused_with_main_for_menu,
            |label, env| {
                main_emitted.push((label.to_string(), env.clone()));
                Ok(())
            },
        )
        .expect("fallback to main must succeed")
        .expect("main window must receive delivery");
        assert_eq!(main_delivery.target_window_label.as_deref(), Some("main"));
        assert!(!main_delivery.used_broadcast_fallback);
        assert_eq!(main_emitted.len(), 1);
        assert_eq!(main_emitted[0].0, "main");

        // 2.8 P1-10：menu.sync 允许同代次刷新与代次前进，严格拒绝 selectionEpoch 回退与非零代次后缺省，且不污染现有缓存
        rt.block_on(async {
            // 同代次刷新放行
            let same_epoch = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-menu-alpha",
                "selectionEpoch": 7,
                "items": [
                    { "id": "working_copy.stage_all", "enabled": true },
                    { "id": "working_copy.unstage_all", "enabled": true }
                ]
            });
            commands::action_dispatch(
                format!("menu.sync:{same_epoch}"),
                Some("repo-menu-alpha".to_string()),
            )
            .await
            .expect("same selectionEpoch refresh must succeed");

            // selectionEpoch 回退（6 < 7）返回 StaleState 且不覆盖 repoId / items
            let rollback_6 = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-stale-old",
                "selectionEpoch": 6,
                "items": [
                    { "id": "working_copy.stage_all", "enabled": false }
                ]
            });
            let err_rollback = commands::action_dispatch(
                format!("menu.sync:{rollback_6}"),
                Some("repo-stale-old".to_string()),
            )
            .await
            .expect_err("selectionEpoch rollback must return StaleState");
            assert_eq!(err_rollback.code, ipc::AppErrorCode::StaleState);
            let details = err_rollback.details.as_ref().expect("stale menu details");
            assert_eq!(
                details["reason"],
                serde_json::json!("stale_selection_epoch")
            );
            assert_eq!(details["windowLabel"], serde_json::json!("menu-sync-win-a"));
            assert_eq!(details["latestSelectionEpoch"], serde_json::json!(7));
            assert_eq!(details["incomingSelectionEpoch"], serde_json::json!(6));

            // selectionEpoch 回退到 0 或省略同样被拒
            let rollback_0 = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-stale-zero",
                "selectionEpoch": 0,
                "items": []
            });
            assert_eq!(
                commands::action_dispatch(format!("menu.sync:{rollback_0}"), None)
                    .await
                    .expect_err("selectionEpoch rollback to 0 must fail")
                    .code,
                ipc::AppErrorCode::StaleState
            );

            let omitted_epoch = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-stale-omitted",
                "items": []
            });
            assert_eq!(
                commands::action_dispatch(format!("menu.sync:{omitted_epoch}"), None)
                    .await
                    .expect_err("omitted selectionEpoch after non-zero epoch must fail")
                    .code,
                ipc::AppErrorCode::StaleState
            );

            let preserved = get_window_menu_context("menu-sync-win-a").expect("preserved ctx");
            assert_eq!(preserved.repo_id.as_deref(), Some("repo-menu-alpha"));
            assert_eq!(preserved.selection_epoch, Some(7));
            assert_eq!(
                preserved.items.get("working_copy.stage_all"),
                Some(&MenuItemSyncState {
                    enabled: true,
                    checked: None,
                })
            );

            // 代次前进（8 > 7）切仓成功并清空旧仓菜单缓存
            let advance_8 = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-menu-gamma",
                "selectionEpoch": 8,
                "items": [
                    { "id": "repo.refresh", "enabled": true }
                ]
            });
            commands::action_dispatch(
                format!("menu.sync:{advance_8}"),
                Some("repo-menu-gamma".to_string()),
            )
            .await
            .expect("advancing selectionEpoch must succeed");
            let advanced = get_window_menu_context("menu-sync-win-a").expect("advanced ctx");
            assert_eq!(advanced.repo_id.as_deref(), Some("repo-menu-gamma"));
            assert_eq!(advanced.selection_epoch, Some(8));
            assert!(!advanced.items.contains_key("working_copy.stage_all"));
            assert!(advanced.items.contains_key("repo.refresh"));

            // 恢复 win-a 指向 repo-menu-alpha 以兼容后续 Hook 路由断言
            let restore_9 = serde_json::json!({
                "windowLabel": "menu-sync-win-a",
                "repoId": "repo-menu-alpha",
                "selectionEpoch": 9,
                "items": [
                    { "id": "working_copy.stage_all", "enabled": true }
                ]
            });
            commands::action_dispatch(
                format!("menu.sync:{restore_9}"),
                Some("repo-menu-alpha".to_string()),
            )
            .await
            .expect("restore win-a repo mapping");
        });

        // 3. Commit Hook 输出事件优先按显式 windowLabel -> 仓库关联窗口 -> 聚焦窗口 -> main 路由
        assert_eq!(
            resolve_commit_hook_target_window(
                Some("menu-sync-win-b"),
                "repo-menu-alpha",
                &windows,
            )
            .as_deref(),
            Some("menu-sync-win-b")
        );
        assert_eq!(
            resolve_commit_hook_target_window(None, "repo-menu-beta", &windows).as_deref(),
            Some("menu-sync-win-b")
        );
        assert_eq!(
            resolve_commit_hook_target_window(Some("missing-win"), "unknown-repo", &windows)
                .as_deref(),
            Some("menu-sync-win-a")
        );
        let unfocused_with_main = [
            ActionTargetWindow {
                label: "aux".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: "main".to_string(),
                focused: false,
            },
        ];
        assert_eq!(
            resolve_commit_hook_target_window(None, "unknown-repo", &unfocused_with_main)
                .as_deref(),
            Some("main")
        );
    }

    #[test]
    fn dispatch_ipc_smoke_validates_stream_on_event_and_m11_validators() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread tokio runtime");

        rt.block_on(async {
            let clone_req = serde_json::json!({
                "remoteUrl": "https://example.com/org/repo.git",
                "targetPath": "/tmp/turret-smoke-clone",
                "branch": "main",
                "authMode": "foregroundInteractive",
                "operationId": "op-clone-smoke"
            });
            let fetch_req = serde_json::json!({
                "repoId": "repo-1",
                "remoteName": "origin",
                "prune": true,
                "authMode": "foregroundInteractive",
                "operationId": "op-fetch-smoke",
                "expectedStateVersion": 1
            });
            let pull_req = serde_json::json!({
                "repoId": "repo-1",
                "remoteName": "origin",
                "branchName": "main",
                "strategy": "rebase",
                "authMode": "foregroundInteractive",
                "operationId": "op-pull-smoke",
                "expectedStateVersion": 1
            });
            let push_req = serde_json::json!({
                "repoId": "repo-1",
                "remoteName": "origin",
                "branchName": "main",
                "setUpstream": true,
                "publish": true,
                "authMode": "foregroundInteractive",
                "operationId": "op-push-smoke",
                "expectedStateVersion": 1
            });

            // 1. 缺失、null、空/空白字符串、空对象与非字符串非对象 onEvent 均必须返回 InvalidInput 且错误信息明确归因于 onEvent 通道校验
            for (cmd, req) in [
                ("repo_clone", &clone_req),
                ("repo_fetch", &fetch_req),
                ("repo_pull", &pull_req),
                ("repo_push", &push_req),
            ] {
                let missing_err =
                    dispatch_ipc_smoke(cmd, serde_json::json!({ "request": req }), None)
                        .await
                        .expect_err("missing onEvent must fail");
                assert_eq!(missing_err.code, ipc::AppErrorCode::InvalidInput);
                assert!(
                    missing_err.message.contains("onEvent"),
                    "{cmd} missing onEvent error must attribute failure to onEvent, got: {}",
                    missing_err.message
                );

                for bad_on_event in [
                    serde_json::Value::Null,
                    serde_json::json!(""),
                    serde_json::json!("   \t "),
                    serde_json::json!({}),
                    serde_json::json!([]),
                    serde_json::json!(123),
                    serde_json::json!(true),
                    serde_json::json!({ "id": null }),
                    serde_json::json!({ "channelId": "   " }),
                ] {
                    let err = dispatch_ipc_smoke(
                        cmd,
                        serde_json::json!({ "request": req, "onEvent": bad_on_event }),
                        None,
                    )
                    .await
                    .expect_err("invalid onEvent must fail");
                    assert_eq!(
                        err.code,
                        ipc::AppErrorCode::InvalidInput,
                        "{cmd} must reject invalid onEvent={bad_on_event:?}"
                    );
                    assert!(
                        err.message.contains("onEvent"),
                        "{cmd} invalid onEvent={bad_on_event:?} must attribute failure to onEvent, got: {}",
                        err.message
                    );
                }

                // 合法 onEvent 必须通过通道校验进入仓库解析层（对未注册 repo-1 返回未注册错误，绝非 onEvent 通道错误）
                if cmd != "repo_clone" {
                    for ok_on_event in [
                        serde_json::json!("__CHANNEL__:1"),
                        serde_json::json!({ "id": 1, "channelId": "ch-smoke" }),
                    ] {
                        let err = dispatch_ipc_smoke(
                            cmd,
                            serde_json::json!({ "request": req, "onEvent": ok_on_event }),
                            None,
                        )
                        .await
                        .expect_err("sync command on unregistered repo must fail");
                        assert_eq!(
                            err.code,
                            ipc::AppErrorCode::InvalidInput,
                            "{cmd} with valid onEvent={ok_on_event:?} on unregistered repo should fail with InvalidInput"
                        );
                        assert!(
                            !err.message.contains("onEvent")
                                && err.message.contains("not registered or open"),
                            "{cmd} with valid onEvent={ok_on_event:?} must pass onEvent validation and reach repo lookup, got: {}",
                            err.message
                        );
                    }
                }
            }

            // 1.5 已接入 11A.3 的 repo_clone 与 11B.4 的 repo_fetch / repo_pull / repo_push 在合法 onEvent 与隔离本地裸远端下真实成功完成（R1-P2-07）
            let clone_tmp = crate::platform::ExclusiveTempDir::new("turret-lib-smoke-clone")
                .expect("create smoke clone temp dir");
            let seed_dir = clone_tmp.path().join("seed");
            let bare_dir = clone_tmp.path().join("origin.git");
            let empty_hooks_dir = clone_tmp.path().join("empty-hooks");
            fs::create_dir_all(&seed_dir).expect("create seed dir");
            fs::create_dir_all(&bare_dir).expect("create bare dir");
            fs::create_dir_all(&empty_hooks_dir).expect("create empty hooks dir");
            let empty_hooks_str = empty_hooks_dir.to_string_lossy().into_owned();
            run_test_git(&bare_dir, &["init", "--bare", "-b", "main"]);
            run_test_git(&seed_dir, &["init", "-b", "main"]);
            run_test_git(&seed_dir, &["config", "--local", "user.name", "Turret Test"]);
            run_test_git(
                &seed_dir,
                &["config", "--local", "user.email", "test@turret.local"],
            );
            run_test_git(&seed_dir, &["config", "--local", "commit.gpgsign", "false"]);
            run_test_git(&seed_dir, &["config", "--local", "tag.gpgsign", "false"]);
            run_test_git(
                &seed_dir,
                &["config", "--local", "core.hooksPath", &empty_hooks_str],
            );
            fs::write(seed_dir.join("README.md"), "smoke clone\n").expect("write README.md");
            run_test_git(&seed_dir, &["add", "README.md"]);
            run_test_git(&seed_dir, &["commit", "-m", "init"]);
            let bare_canonical = fs::canonicalize(&bare_dir).unwrap_or_else(|_| bare_dir.clone());
            let bare_git_path = crate::platform::normalize_os_path(
                &bare_canonical.to_string_lossy(),
                crate::platform::current_platform(),
            )
            .git_path;
            let bare_file_url = if bare_git_path.starts_with('/') {
                format!("file://{bare_git_path}")
            } else {
                format!("file:///{bare_git_path}")
            };
            run_test_git(&seed_dir, &["remote", "add", "origin", &bare_file_url]);
            run_test_git(&seed_dir, &["push", "-u", "origin", "main"]);

            let smoke_data_dir = clone_tmp.path().join("smoke-app-data");
            for (idx, ok_on_event) in [
                serde_json::json!("__CHANNEL__:1"),
                serde_json::json!({ "id": 1, "channelId": "ch-smoke" }),
            ]
            .into_iter()
            .enumerate()
            {
                let target_dir = clone_tmp.path().join(format!("cloned-{idx}"));
                let ok_res = dispatch_ipc_smoke(
                    "repo_clone",
                    serde_json::json!({
                        "request": {
                            "remoteUrl": bare_file_url,
                            "targetPath": target_dir.to_string_lossy(),
                            "branch": "main",
                            "authMode": "nonInteractive",
                            "operationId": format!("op-clone-smoke-ok-{idx}")
                        },
                        "onEvent": ok_on_event
                    }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("repo_clone with valid onEvent and local bare remote must succeed");
                assert_eq!(ok_res["terminalKind"], serde_json::json!("completed"));
                let repo_id = ok_res["repoId"]
                    .as_str()
                    .expect("completed repo_clone must return repoId")
                    .to_string();

                // 在首轮克隆出的隔离仓库上端到端验证 repo_fetch / repo_pull / repo_push 合法 onEvent 真实进入同步并成功返回
                if idx == 0 {
                    run_test_git(&target_dir, &["config", "--local", "user.name", "Turret Test"]);
                    run_test_git(
                        &target_dir,
                        &["config", "--local", "user.email", "test@turret.local"],
                    );
                    run_test_git(
                        &target_dir,
                        &["config", "--local", "commit.gpgsign", "false"],
                    );
                    run_test_git(&target_dir, &["config", "--local", "tag.gpgsign", "false"]);
                    run_test_git(
                        &target_dir,
                        &["config", "--local", "core.hooksPath", &empty_hooks_str],
                    );

                    let snap0 = dispatch_ipc_smoke(
                        "repo_get_snapshot",
                        serde_json::json!({ "repoId": repo_id }),
                        Some(smoke_data_dir.clone()),
                    )
                    .await
                    .expect("get snapshot for cloned smoke repo");
                    let sv0 = snap0["stateVersion"]
                        .as_u64()
                        .expect("snapshot stateVersion");

                    // (a) repo_fetch 携带合法字符串 onEvent 成功执行
                    let fetch_ok = dispatch_ipc_smoke(
                        "repo_fetch",
                        serde_json::json!({
                            "request": {
                                "repoId": repo_id,
                                "remoteName": "origin",
                                "prune": false,
                                "authMode": "nonInteractive",
                                "operationId": "op-fetch-smoke-ok",
                                "expectedStateVersion": sv0
                            },
                            "onEvent": "__CHANNEL__:10"
                        }),
                        Some(smoke_data_dir.clone()),
                    )
                    .await
                    .expect("repo_fetch with valid string onEvent on registered repo must succeed");
                    let sv1 = fetch_ok["snapshot"]["stateVersion"]
                        .as_u64()
                        .expect("fetch snapshot stateVersion");
                    assert_eq!(fetch_ok["operationId"], serde_json::json!("op-fetch-smoke-ok"));
                    assert_eq!(fetch_ok["refs"]["stateVersion"], serde_json::json!(sv1));

                    // (b) 远端新增提交后，repo_pull 携带合法对象 onEvent 成功拉取
                    fs::write(seed_dir.join("remote-update.txt"), "from seed\n")
                        .expect("write remote-update.txt");
                    run_test_git(&seed_dir, &["add", "remote-update.txt"]);
                    run_test_git(&seed_dir, &["commit", "-m", "remote update"]);
                    run_test_git(&seed_dir, &["push", "origin", "main"]);

                    let pull_ok = dispatch_ipc_smoke(
                        "repo_pull",
                        serde_json::json!({
                            "request": {
                                "repoId": repo_id,
                                "remoteName": "origin",
                                "branchName": "main",
                                "strategy": "merge",
                                "authMode": "nonInteractive",
                                "operationId": "op-pull-smoke-ok",
                                "expectedStateVersion": sv1
                            },
                            "onEvent": { "id": 11, "channelId": "ch-pull-smoke" }
                        }),
                        Some(smoke_data_dir.clone()),
                    )
                    .await
                    .expect("repo_pull with valid object onEvent on registered repo must succeed");
                    let sv2 = pull_ok["snapshot"]["stateVersion"]
                        .as_u64()
                        .expect("pull snapshot stateVersion");
                    assert!(sv2 > sv1);
                    assert_eq!(pull_ok["hasConflicts"], serde_json::json!(false));
                    assert_eq!(pull_ok["refs"]["stateVersion"], serde_json::json!(sv2));
                    assert!(target_dir.join("remote-update.txt").is_file());

                    // (c) 本地新增提交并刷新版本后，repo_push 携带合法字符串 onEvent 成功推送
                    fs::write(target_dir.join("local-push.txt"), "from clone\n")
                        .expect("write local-push.txt");
                    run_test_git(&target_dir, &["add", "local-push.txt"]);
                    run_test_git(&target_dir, &["commit", "-m", "local push"]);
                    let snap_before_push = dispatch_ipc_smoke(
                        "repo_get_snapshot",
                        serde_json::json!({ "repoId": repo_id }),
                        Some(smoke_data_dir.clone()),
                    )
                    .await
                    .expect("refresh snapshot before smoke push");
                    let sv3 = snap_before_push["stateVersion"]
                        .as_u64()
                        .expect("pre-push stateVersion");

                    let push_ok = dispatch_ipc_smoke(
                        "repo_push",
                        serde_json::json!({
                            "request": {
                                "repoId": repo_id,
                                "remoteName": "origin",
                                "branchName": "main",
                                "setUpstream": false,
                                "publish": false,
                                "authMode": "nonInteractive",
                                "operationId": "op-push-smoke-ok",
                                "expectedStateVersion": sv3
                            },
                            "onEvent": "__CHANNEL__:12"
                        }),
                        Some(smoke_data_dir.clone()),
                    )
                    .await
                    .expect("repo_push with valid string onEvent on registered repo must succeed");
                    let sv4 = push_ok["snapshot"]["stateVersion"]
                        .as_u64()
                        .expect("push snapshot stateVersion");
                    assert_eq!(push_ok["rejectedNonFastForward"], serde_json::json!(false));
                    assert_eq!(push_ok["refs"]["stateVersion"], serde_json::json!(sv4));

                    // (d) 确认流式通道实际收到唯一 Completed 终态帧且版本与响应一致
                    let isolated_state = resolve_or_create_smoke_app_state(&smoke_data_dir);
                    let streamed_frames = Arc::new(StdMutex::new(Vec::<ipc::SyncStreamFrame>::new()));
                    let streamed_cb = Arc::clone(&streamed_frames);
                    let fetch_stream_resp = commands::repo_fetch_with_sink_in_state(
                        &isolated_state,
                        ipc::FetchRequest {
                            repo_id: repo_id.clone(),
                            remote_name: Some("origin".to_string()),
                            prune: false,
                            auth_mode: ipc::SyncAuthMode::NonInteractive,
                            operation_id: "op-fetch-smoke-stream-frames".to_string(),
                            expected_state_version: sv4,
                        },
                        move |frame| {
                            lock_mutex(&streamed_cb).push(frame);
                        },
                    )
                    .await
                    .expect("repo_fetch_with_sink_in_state must succeed and emit stream frames");
                    let captured_frames = lock_mutex(&streamed_frames).clone();
                    assert!(
                        matches!(
                            captured_frames.last(),
                            Some(ipc::SyncStreamFrame::Completed { state_version, .. })
                                if *state_version == fetch_stream_resp.snapshot.state_version
                        ),
                        "valid sync stream must terminate with Completed matching snapshot state_version: {captured_frames:?}"
                    );
                }

                let closed = dispatch_ipc_smoke(
                    "repo_close",
                    serde_json::json!({ "repoId": repo_id }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("close cloned repo in isolated smoke state");
                assert_eq!(closed, serde_json::json!(true));
            }

            // 2. publish=true + nonInteractive 通过 dispatch_ipc_smoke 返回 InvalidInput
            let bad_push_err = dispatch_ipc_smoke(
                "repo_push",
                serde_json::json!({
                    "request": {
                        "repoId": "repo-1",
                        "remoteName": "origin",
                        "branchName": "feat/new",
                        "setUpstream": true,
                        "publish": true,
                        "authMode": "nonInteractive",
                        "operationId": "op-push-bad",
                        "expectedStateVersion": 1
                    },
                    "onEvent": "__CHANNEL__:2"
                }),
                None,
            )
            .await
            .expect_err("publish=true + nonInteractive must fail");
            assert_eq!(bad_push_err.code, ipc::AppErrorCode::InvalidInput);

            // 3. repo_checkout_ref 拒绝 BrowseHistory
            let bad_checkout_err = dispatch_ipc_smoke(
                "repo_checkout_ref",
                serde_json::json!({
                    "request": {
                        "repoId": "repo-1",
                        "targetRef": "refs/heads/main",
                        "intent": "BrowseHistory",
                        "operationId": "op-co-bad",
                        "expectedStateVersion": 1
                    }
                }),
                None,
            )
            .await
            .expect_err("BrowseHistory must be rejected by repo_checkout_ref");
            assert_eq!(bad_checkout_err.code, ipc::AppErrorCode::InvalidInput);

            // 4. repo_get_diff 对缺失 commitOid 的 Commit 请求返回 InvalidInput
            let bad_diff_err = dispatch_ipc_smoke(
                "repo_get_diff",
                serde_json::json!({
                    "request": {
                        "repoId": "repo-1",
                        "repoPath": "README.md",
                        "basis": "Commit",
                        "ignoreWhitespace": false,
                        "stateVersion": 1,
                        "indexVersion": 0
                    }
                }),
                None,
            )
            .await
            .expect_err("Commit diff without commitOid must fail");
            assert_eq!(bad_diff_err.code, ipc::AppErrorCode::InvalidInput);
        });
    }

    /// R1-P1-04：原生菜单分发白名单必须放行 11B 交付动作（`view.history`、`window.bookmarks`、`repo.amend_toggle`
    /// 以及 `remote.fetch`/`remote.pull`/`remote.push`），将完整信封定向投递到聚焦窗口，同时继续阻断未交付动作
    #[test]
    fn r1_p1_04_native_menu_whitelist_dispatches_11b_actions_to_focused_window() {
        struct MenuContextCleanup(&'static str);
        impl Drop for MenuContextCleanup {
            fn drop(&mut self) {
                clear_window_menu_context(Some(self.0));
            }
        }
        let win_label = "win-r1-p1-04-focus";
        let _cleanup = MenuContextCleanup(win_label);

        let sync_payload = serde_json::json!({
            "windowLabel": win_label,
            "repoId": "repo-r1-p1-04",
            "selectionEpoch": 11,
            "items": [
                { "id": "view.history", "enabled": true, "checked": false },
                { "id": "window.bookmarks", "enabled": true },
                { "id": "repo.amend_toggle", "enabled": true, "checked": false },
                { "id": "branch.new", "enabled": true },
                { "id": "branch.checkout", "enabled": true },
                { "id": "remote.fetch", "enabled": true },
                { "id": "remote.pull", "enabled": true },
                { "id": "remote.push", "enabled": true }
            ]
        });
        sync_window_menu_context_json(&sync_payload.to_string(), Some("repo-r1-p1-04"))
            .expect("sync menu context for r1-p1-04");

        // 双端原生菜单中 window.bookmarks 默认启用（无需打开仓库即可点击）
        for target in [
            crate::platform::PlatformTarget::MacOs,
            crate::platform::PlatformTarget::Windows,
        ] {
            let spec = build_native_menu_spec(target);
            let window_group = spec
                .groups
                .iter()
                .find(|g| g.title == "Window")
                .expect("Window menu group");
            let bookmarks_entry = window_group
                .entries
                .iter()
                .find(|e| e.id.as_deref() == Some("window.bookmarks"))
                .expect("window.bookmarks menu entry");
            assert!(
                bookmarks_entry.enabled,
                "window.bookmarks must be enabled by default for {target:?}"
            );
        }

        let targets = [
            ActionTargetWindow {
                label: "main".to_string(),
                focused: false,
            },
            ActionTargetWindow {
                label: win_label.to_string(),
                focused: true,
            },
        ];

        for action_id in [
            "view.history",
            "window.bookmarks",
            "repo.amend_toggle",
            "branch.new",
            "branch.checkout",
            "remote.fetch",
            "remote.pull",
            "remote.push",
        ] {
            assert!(
                is_dispatchable_native_menu_action(action_id),
                "native menu whitelist must allow '{action_id}'"
            );
            let mut emitted = Vec::new();
            let delivery =
                handle_native_menu_event_to_targets(action_id, &targets, |label, env| {
                    emitted.push((label.to_string(), env.clone()));
                    Ok(())
                })
                .expect("native menu event dispatch must not error")
                .unwrap_or_else(|| {
                    panic!("whitelisted action '{action_id}' must produce delivery")
                });
            assert_eq!(delivery.target_window_label.as_deref(), Some(win_label));
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].0, win_label);
            assert_eq!(emitted[0].1.event_name, ACTION_DISPATCH_EVENT);
            assert_eq!(emitted[0].1.payload.action_id, action_id);
            assert_eq!(
                emitted[0].1.payload.repo_id.as_deref(),
                Some("repo-r1-p1-04")
            );
            assert_eq!(emitted[0].1.payload.selection_epoch, Some(11));
        }

        // 未交付波次动作仍必须被白名单拦下，不发出任何事件（11C 已交付 branch.new / branch.checkout，保留 view.stashes / remote.manage 拦截）
        for blocked_action in ["view.stashes", "remote.manage"] {
            assert!(!is_dispatchable_native_menu_action(blocked_action));
            let mut emitted = Vec::new();
            let skipped =
                handle_native_menu_event_to_targets(blocked_action, &targets, |label, env| {
                    emitted.push((label.to_string(), env.clone()));
                    Ok(())
                })
                .expect("blocked action must cleanly skip");
            assert!(skipped.is_none());
            assert!(emitted.is_empty());
        }
    }

    /// R1-P1-07：在多线程同步屏障精确交错下，活跃操作注册与取消裁定必须完全原子，
    /// 绝不允许出现“取消返回 RecordedPreCancel 的同时活跃操作仍以未取消令牌注册成功”的竞态窗口
    #[test]
    fn r1_p1_07_cancel_and_register_atomic_arbitration_under_barrier_contention() {
        let base_nonce = uuid::Uuid::new_v4().simple().to_string();
        for round in 0..64usize {
            let op_id = format!("op-r1-p1-07-barrier-{base_nonce}-{round}");
            let repo_id = format!("repo-r1-p1-07-{round}");
            let barrier = Arc::new(std::sync::Barrier::new(2));

            let b_reg = Arc::clone(&barrier);
            let op_reg = op_id.clone();
            let repo_reg = repo_id.clone();
            let is_sync_round = round % 2 == 1;
            let reg_thread = std::thread::spawn(move || {
                b_reg.wait();
                if is_sync_round {
                    register_active_sync_operation_token_for_session(&op_reg, &repo_reg, Some(1))
                } else {
                    register_active_operation_token_for_session(&op_reg, &repo_reg, Some(1))
                }
            });

            let b_cancel = Arc::clone(&barrier);
            let op_cancel = op_id.clone();
            let repo_cancel = repo_id.clone();
            let cancel_thread = std::thread::spawn(move || {
                b_cancel.wait();
                cancel_repo_operation(&op_cancel, Some(&repo_cancel))
            });

            let (token, registered) = reg_thread
                .join()
                .expect("join register thread")
                .expect("register_active_operation_token_for_session must succeed");
            let cancel_status = cancel_thread
                .join()
                .expect("join cancel thread")
                .expect("cancel_repo_operation must succeed");

            if registered {
                finish_active_operation(&op_id);
            }

            // 无论哪条线程先抢到临界区锁，两个合法交错结果都必须保证：
            // 1) token.is_cancelled() == true（绝不遗漏取消正在执行的写操作）；
            // 2) 当 cancel 返回 RecordedPreCancel 时，register 必定消费了该提前取消（registered == false）；
            // 3) 当 register 抢先登记（registered == true）时，cancel 必定命中活跃操作返回 CancelledActive；
            // 4) 结束时该 op_id 绝不残留在 pre_cancelled 表中污染未来同 ID 操作。
            assert!(
                token.is_cancelled(),
                "round {round}: concurrent register/cancel must always cancel token (registered={registered}, status={cancel_status:?})"
            );
            match cancel_status {
                OperationCancelStatus::RecordedPreCancel => {
                    assert!(
                        !registered,
                        "round {round}: RecordedPreCancel must NEVER coexist with active registration (R1-P1-07 race)"
                    );
                }
                OperationCancelStatus::CancelledActive => {
                    assert!(
                        registered,
                        "round {round}: CancelledActive must correspond to active registration"
                    );
                }
                other => panic!("round {round}: unexpected cancel status {other:?}"),
            }

            let still_pre_cancelled =
                lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&op_id);
            assert!(
                !still_pre_cancelled,
                "round {round}: op_id '{op_id}' must not leak in pre_cancelled_set"
            );
        }
    }

    /// R1-P1-11：快速关闭并重开同一仓库时，旧会话的延迟回收绝不可取消新会话的活跃操作/AI 会话，
    /// 旧会话结束后的 Watcher 通知也绝不可污染新会话的 Watcher
    #[test]
    fn r1_p1_11_delayed_old_session_cleanup_never_cancels_reopened_session_or_pollutes_watcher() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-r1-p1-11-session-isolation")
            .expect("create temp dir");
        let repo_dir = tmp.path().join("repo");
        let app_data_dir = tmp.path().join("app-data");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        run_test_git(&repo_dir, &["init", "-b", "main"]);
        run_test_git(
            &repo_dir,
            &["config", "--local", "user.name", "Turret Test"],
        );
        run_test_git(
            &repo_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        fs::write(repo_dir.join("README.md"), "session isolation\n").expect("write README.md");
        run_test_git(&repo_dir, &["add", "README.md"]);
        run_test_git(&repo_dir, &["commit", "-m", "init"]);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread runtime");

        rt.block_on(async {
            let state = AppState::with_data_dir(&app_data_dir);

            // 1. 打开会话 1 并捕获不可变会话令牌与句柄
            let snap_1 = state
                .open_repo(&repo_dir)
                .await
                .expect("open session 1");
            let repo_id = snap_1.repo_id.clone();
            let handle_1 = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("get handle 1");
            let token_1 = handle_1.session_token();
            let gen_1 = token_1.session_generation();

            let op_old_id = format!("op-r1-p1-11-old-{}", uuid::Uuid::new_v4().simple());
            let (op_old_token, op_old_reg) =
                register_active_operation_token_for_session(&op_old_id, &repo_id, Some(gen_1))
                    .expect("register old session operation");
            assert!(op_old_reg);

            // 2. 原子摘除会话 1，但故意延后执行 finalize_closed_repo_session(&closed_1) 模拟延迟回收
            let closed_1 = state
                .repo_manager
                .close_repo_session(&repo_id)
                .expect("detach session 1");
            assert_eq!(closed_1.session_generation, gen_1);
            assert!(token_1.is_closed());

            // 3. 立即重开同一路径仓库得到会话 2（同 repo_id，更高 session_generation）与新 Watcher
            let snap_2 = state
                .open_repo(&repo_dir)
                .await
                .expect("reopen session 2");
            assert_eq!(snap_2.repo_id, repo_id);
            let handle_2 = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("get handle 2");
            let token_2 = handle_2.session_token();
            let gen_2 = token_2.session_generation();
            assert!(gen_2 > gen_1);
            assert!(token_2.is_active());

            let watcher_2 = state
                .watcher_registry
                .get_watcher(&repo_id)
                .expect("watcher for reopened session 2");
            assert_eq!(watcher_2.session_generation(), gen_2);
            assert!(watcher_2.is_running());

            // 在新会话 2 注册活跃写操作与活跃 AI 生成（绑定 gen_2）
            let op_new_id = format!("op-r1-p1-11-new-{}", uuid::Uuid::new_v4().simple());
            let (op_new_token, op_new_reg) =
                register_active_operation_token_for_session(&op_new_id, &repo_id, Some(gen_2))
                    .expect("register new session operation");
            assert!(op_new_reg);

            let ai_new_id = format!("ai-r1-p1-11-new-{}", uuid::Uuid::new_v4().simple());
            let (ai_new_handle, ai_new_ctx_cancel) =
                register_ai_session_or_consume_pre_cancel_for_session(
                    &ai_new_id,
                    &repo_id,
                    Some(gen_2),
                    None,
                )
                .expect("register new session AI")
                .expect("new session AI must be active");

            // 4. 延迟执行旧会话 1 的回收，以及旧会话 1 同步完成后的 Watcher 通知
            let raw_events_before = watcher_2.metrics().raw_events_received;
            finalize_closed_repo_session(&closed_1).await;
            commands::notify_watcher_after_sync(&state, &handle_1, &token_1);

            // 断言：旧会话操作被准确取消；新会话操作、AI 与新 Watcher 均完好且未被污染
            assert!(
                op_old_token.is_cancelled(),
                "old session delayed cleanup must cancel old session operation"
            );
            assert!(
                !op_new_token.is_cancelled(),
                "old session delayed cleanup must NEVER cancel reopened session operation"
            );
            assert!(
                !ai_new_handle.is_cancelled() && !ai_new_ctx_cancel.is_cancelled(),
                "old session delayed cleanup must NEVER cancel reopened session AI generation"
            );
            assert!(
                watcher_2.is_running(),
                "old session delayed cleanup must NEVER stop reopened session watcher"
            );
            assert_eq!(
                watcher_2.metrics().raw_events_received,
                raw_events_before,
                "stale session notify_watcher_after_sync must NEVER pollute reopened session watcher"
            );

            // 清理测试注册项与会话 2
            finish_active_operation(&op_old_id);
            finish_active_operation(&op_new_id);
            finish_ai_session(&ai_new_id);
            assert!(state.close_repo(&repo_id).await.expect("close session 2"));
        });
    }

    /// R1-P1-08：同步操作在 `cli_writer` 进入终态或收尾阶段后，即使 `lib.rs` 活跃表守卫尚未摘除，
    /// 公共 `cancel_repo_operation` 也绝不可再误报 `CancelledActive` 或触发令牌取消（必须返回 `AlreadyFinished`）；
    /// 同时普通本地写操作不被历史同步终态记录误伤
    #[test]
    fn r1_p1_08_cancel_repo_operation_rejects_sync_terminal_without_affecting_local_writes() {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-r1-p1-08-sync-cancel")
            .expect("create temp dir");
        let seed_dir = tmp.path().join("seed");
        let bare_dir = tmp.path().join("origin.git");
        let work_dir = tmp.path().join("work");
        let app_data_dir = tmp.path().join("app-data");
        fs::create_dir_all(&seed_dir).expect("create seed dir");
        fs::create_dir_all(&bare_dir).expect("create bare dir");

        run_test_git(&bare_dir, &["init", "--bare", "-b", "main"]);
        run_test_git(&seed_dir, &["init", "-b", "main"]);
        run_test_git(
            &seed_dir,
            &["config", "--local", "user.name", "Turret Test"],
        );
        run_test_git(
            &seed_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        fs::write(seed_dir.join("README.md"), "r1-p1-08\n").expect("write README.md");
        run_test_git(&seed_dir, &["add", "README.md"]);
        run_test_git(&seed_dir, &["commit", "-m", "init"]);

        let bare_canonical = fs::canonicalize(&bare_dir).unwrap_or_else(|_| bare_dir.clone());
        let bare_git_path = crate::platform::normalize_os_path(
            &bare_canonical.to_string_lossy(),
            crate::platform::current_platform(),
        )
        .git_path;
        let bare_file_url = if bare_git_path.starts_with('/') {
            format!("file://{bare_git_path}")
        } else {
            format!("file:///{bare_git_path}")
        };
        run_test_git(&seed_dir, &["remote", "add", "origin", &bare_file_url]);
        run_test_git(&seed_dir, &["push", "-u", "origin", "main"]);
        run_test_git(
            tmp.path(),
            &["clone", &bare_file_url, &work_dir.to_string_lossy()],
        );

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread runtime");

        rt.block_on(async {
            let state = AppState::with_data_dir(&app_data_dir);
            let snap = state.open_repo(&work_dir).await.expect("open work repo");
            let repo_id = snap.repo_id.clone();
            let op_id = format!("op-r1-p1-08-sync-{}", uuid::Uuid::new_v4().simple());

            let resp = commands::repo_fetch_with_sink_in_state(
                &state,
                ipc::FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: op_id.clone(),
                    expected_state_version: snap.state_version,
                },
                |_frame| {},
            )
            .await
            .expect("real fetch must succeed");
            assert!(resp.snapshot.state_version > snap.state_version);

            // 1. 同步已结束后调用公共取消入口必须返回 AlreadyFinished 且不污染 pre_cancelled_set
            let post_status = cancel_repo_operation(&op_id, Some(&repo_id))
                .expect("post-terminal cancel must succeed idempotently");
            assert_eq!(post_status, OperationCancelStatus::AlreadyFinished);
            assert!(!lock_mutex(shared_active_operation_registry())
                .has_pre_cancel_for_op(&op_id));

            // 2. 模拟 cli_writer 已达终态/收尾而 lib.rs 外层守卫尚未退出临界区的窗口：
            //    同步条目（is_sync=true）在 lib.rs 仍活跃时，cancel_repo_operation 必须返回 AlreadyFinished 且不触发 token.cancel()
            let (sync_tok, sync_reg) =
                register_active_sync_operation_token_for_session(&op_id, &repo_id, Some(1))
                    .expect("register sync entry");
            assert!(sync_reg);
            let racing_status = cancel_repo_operation(&op_id, Some(&repo_id))
                .expect("cancel during finalizing/post-terminal window must succeed");
            assert_eq!(racing_status, OperationCancelStatus::AlreadyFinished);
            assert!(
                !sync_tok.is_cancelled(),
                "cancel_repo_operation must not cancel sync token once cli_writer entered finalizing/terminal"
            );
            finish_active_operation(&op_id);

            // 3. 普通本地写操作（is_sync=false）不被 cli_writer 历史终态记录误伤
            let (local_tok, local_reg) =
                register_active_operation_token_for_session(&op_id, &repo_id, Some(1))
                    .expect("register local write entry");
            assert!(local_reg);
            let local_status = cancel_repo_operation(&op_id, Some(&repo_id))
                .expect("cancel active local write must succeed");
            assert_eq!(local_status, OperationCancelStatus::CancelledActive);
            assert!(local_tok.is_cancelled());
            finish_active_operation(&op_id);

            assert!(state.close_repo(&repo_id).await.expect("close repo"));
        });
    }

    /// C-R1-P1-06：验证原生菜单放行 `branch.new` 与 `branch.checkout`，并严格服从 `menu.sync` 启用/禁用态
    #[test]
    fn c_r1_p1_06_native_menu_branch_actions_respect_menu_sync_enable_and_disable() {
        let win_label = "win-c-r1-p1-06";
        clear_window_menu_context(Some(win_label));

        let targets = [ActionTargetWindow {
            label: win_label.to_string(),
            focused: true,
        }];

        // 1. 当 menu.sync 将 branch.new / branch.checkout 标记为禁用（例如忙碌或无仓）时，绝不派发事件
        let disabled_payload = serde_json::json!({
            "windowLabel": win_label,
            "repoId": "repo-c-r1-p1-06",
            "selectionEpoch": 1,
            "items": [
                { "id": "branch.new", "enabled": false },
                { "id": "branch.checkout", "enabled": false }
            ]
        });
        sync_window_menu_context_json(&disabled_payload.to_string(), Some("repo-c-r1-p1-06"))
            .expect("sync disabled branch menu items");

        for action_id in ["branch.new", "branch.checkout"] {
            assert!(is_dispatchable_native_menu_action(action_id));
            let mut emitted = Vec::new();
            let skipped = handle_native_menu_event_to_targets(action_id, &targets, |label, env| {
                emitted.push((label.to_string(), env.clone()));
                Ok(())
            })
            .expect("disabled menu item must cleanly skip");
            assert!(skipped.is_none());
            assert!(emitted.is_empty());
        }

        // 2. 当 menu.sync 将二者同步为启用后，原生菜单准确向聚焦窗口派发对应动作与代次
        let enabled_payload = serde_json::json!({
            "windowLabel": win_label,
            "repoId": "repo-c-r1-p1-06",
            "selectionEpoch": 2,
            "items": [
                { "id": "branch.new", "enabled": true },
                { "id": "branch.checkout", "enabled": true }
            ]
        });
        sync_window_menu_context_json(&enabled_payload.to_string(), Some("repo-c-r1-p1-06"))
            .expect("sync enabled branch menu items");

        for action_id in ["branch.new", "branch.checkout"] {
            let mut emitted = Vec::new();
            let delivery =
                handle_native_menu_event_to_targets(action_id, &targets, |label, env| {
                    emitted.push((label.to_string(), env.clone()));
                    Ok(())
                })
                .expect("enabled menu item dispatch must succeed")
                .expect("enabled branch menu action must produce delivery");
            assert_eq!(delivery.target_window_label.as_deref(), Some(win_label));
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].1.payload.action_id, action_id);
            assert_eq!(emitted[0].1.payload.selection_epoch, Some(2));
        }

        clear_window_menu_context(Some(win_label));
    }

    /// C-R1-P1-08：提前取消记录绑定 `(repo_id, session_generation)`，跨仓或跨会话绝不误消费、不误取消活跃操作
    #[test]
    fn c_r1_p1_08_pre_cancel_records_isolate_by_repo_and_session_generation() {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let shared_op_id = format!("op-cr1-p108-{nonce}");
        let repo_a = format!("repo-a-{nonce}");
        let repo_b = format!("repo-b-{nonce}");

        // 1. 对 (repo_a, gen=1) 记录提前取消
        let status_a = cancel_repo_operation_for_session(&shared_op_id, Some(&repo_a), Some(1))
            .expect("record pre-cancel for repo_a gen 1");
        assert_eq!(status_a, OperationCancelStatus::RecordedPreCancel);

        // 2. repo_b 以相同 operation_id 注册活跃操作：绝不可误消费 repo_a 的提前取消记录
        let (tok_b, reg_b) =
            register_active_operation_token_for_session(&shared_op_id, &repo_b, Some(1))
                .expect("repo_b must register cleanly");
        assert!(reg_b);
        assert!(
            !tok_b.is_cancelled(),
            "repo_b MUST NOT consume repo_a's pre-cancel record"
        );

        // 对 repo_a 发起取消绝不能误取消 repo_b 的活跃操作
        let cross_err = cancel_repo_operation_for_session(&shared_op_id, Some(&repo_a), Some(1))
            .expect_err("cross-repo cancel against active repo_b op must fail");
        assert_eq!(cross_err.code, ipc::AppErrorCode::InvalidInput);
        assert!(!tok_b.is_cancelled());

        // 对同仓 repo_b 但不同会话代次 gen=2 发起取消同样必须拒绝
        let cross_gen_err =
            cancel_repo_operation_for_session(&shared_op_id, Some(&repo_b), Some(2))
                .expect_err("mismatched session generation cancel must fail");
        assert_eq!(cross_gen_err.code, ipc::AppErrorCode::InvalidInput);
        assert!(!tok_b.is_cancelled());
        finish_active_operation(&shared_op_id);

        // 3. repo_a 的新会话代次 gen=2 注册相同 operation_id：绝不可误消费 gen=1 的提前取消记录
        let (tok_a2, reg_a2) =
            register_active_operation_token_for_session(&shared_op_id, &repo_a, Some(2))
                .expect("repo_a gen 2 must register cleanly");
        assert!(reg_a2);
        assert!(
            !tok_a2.is_cancelled(),
            "repo_a gen 2 MUST NOT consume repo_a gen 1's pre-cancel record"
        );
        finish_active_operation(&shared_op_id);

        // 4. repo_a 的原会话代次 gen=1 最终注册时，准确消费其自身提前取消记录并立即取消
        let (tok_a1, reg_a1) =
            register_active_operation_token_for_session(&shared_op_id, &repo_a, Some(1))
                .expect("repo_a gen 1 must consume its own pre-cancel");
        assert!(!reg_a1);
        assert!(tok_a1.is_cancelled());
        assert!(
            !lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&shared_op_id)
        );

        // 5. 会话关闭时 `cancel_operations_for_repo_session` 会自动清理该会话遗留的提前取消记录
        let cleanup_op = format!("op-cr1-p108-cleanup-{nonce}");
        assert_eq!(
            cancel_repo_operation_for_session(&cleanup_op, Some(&repo_a), Some(7))
                .expect("record pre-cancel for cleanup test"),
            OperationCancelStatus::RecordedPreCancel
        );
        assert!(lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&cleanup_op));
        let _ = cancel_operations_for_repo_session(&repo_a, 7);
        assert!(!lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&cleanup_op));
    }

    /// D-R1-P1-08：双端原生菜单必须默认启用 `file.clone_repo`（macOS Cmd+Shift+N / Windows Ctrl+Shift+N）并放行定向单次分发
    #[test]
    fn d_r1_p1_08_native_menu_enables_and_dispatches_file_clone_repo() {
        for (target, expected_accel) in [
            (crate::platform::PlatformTarget::MacOs, "Cmd+Shift+N"),
            (crate::platform::PlatformTarget::Windows, "Ctrl+Shift+N"),
        ] {
            let spec = build_native_menu_spec(target);
            let file_group = spec
                .groups
                .iter()
                .find(|g| g.title == "File")
                .expect("File menu group");
            let clone_entry = file_group
                .entries
                .iter()
                .find(|e| e.id.as_deref() == Some("file.clone_repo"))
                .expect("file.clone_repo entry");
            assert!(
                clone_entry.enabled,
                "file.clone_repo must be enabled for {target:?}"
            );
            assert_eq!(clone_entry.accelerator.as_deref(), Some(expected_accel));
        }

        assert!(is_dispatchable_native_menu_action("file.clone_repo"));
        let win_label = "win-d-r1-p1-08";
        clear_window_menu_context(Some(win_label));
        let targets = [ActionTargetWindow {
            label: win_label.to_string(),
            focused: true,
        }];
        let mut emitted = Vec::new();
        let delivery = handle_native_menu_event_to_targets("file.clone_repo", &targets, |l, e| {
            emitted.push((l.to_string(), e.clone()));
            Ok(())
        })
        .expect("dispatch file.clone_repo")
        .expect("file.clone_repo must produce single delivery");
        assert_eq!(delivery.target_window_label.as_deref(), Some(win_label));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].1.payload.action_id, "file.clone_repo");
        clear_window_menu_context(Some(win_label));
    }

    /// D-R1-P1-07：窗口销毁时自动回收并取消归属该窗口的在途 Clone 操作（即使该窗口尚未绑定任何仓库）
    #[test]
    fn d_r1_p1_07_window_destroy_cancels_owned_clone_operation() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime for window destroy clone recovery test");
        rt.block_on(async {
            let data_dir = crate::platform::ExclusiveTempDir::new("turret-d-r1-p1-07")
                .expect("create isolated app data dir");
            let state = AppState::with_data_dir(data_dir.path());
            let win_label = "win-clone-destroy-owner";
            let op_id = format!("op-win-destroy-{}", uuid::Uuid::new_v4().simple());

            let _guard = WindowCloneOperationGuard::register(Some(win_label), &op_id)
                .expect("register window-owned clone op");

            // 模拟窗口不可撤销销毁：释放窗口资源必须取出并取消归属该窗口的 Clone（记录提前取消标记）
            let closed = release_window_resources(&state, win_label).await;
            assert!(closed.is_none());

            // 若随后同 operation_id 启动克隆，因销毁阶段已发出取消记录，必须立即以 Cancelled 结束且零目录残留
            let target_dir = data_dir.path().join("should-not-exist-clone");
            let resp = commands::repo_clone_with_sink_for_window_in_state(
                &state,
                Some(win_label),
                ipc::CloneRepoRequest {
                    remote_url: "file:///nonexistent/source.git".to_string(),
                    target_path: target_dir.to_string_lossy().into_owned(),
                    branch: None,
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: op_id.clone(),
                },
                |_frame| {},
            )
            .await
            .expect("pre-cancelled clone after window destroy returns Cancelled");
            assert_eq!(resp.terminal_kind, ipc::CloneTerminalKind::Cancelled);
            assert!(!target_dir.exists());
        });
    }

    /// D-R2-P1-05 & I-R1-P1-01 & I-R1-P2-01：从脱离 Tokio 运行时上下文的普通 `std::thread` 触发 Clone 断连取消派发绝不 panic，
    /// 全程注入隔离 Git 环境并通过确定性 `oneshot` 屏障确认提前取消完成（零固定睡眠）
    #[test]
    fn d_r2_p1_05_clone_disconnect_cancel_from_plain_std_thread_never_panics_and_cancels_clone() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread runtime for disconnect cancel test");
        rt.block_on(async {
            let tmp = crate::platform::ExclusiveTempDir::new("turret-d-r2-p1-05")
                .expect("create isolated temp dir");
            let app_data_dir = tmp.path().join("app-data");
            let home_dir = tmp.path().join("iso-home");
            let xdg_dir = tmp.path().join("iso-xdg");
            let global_cfg = tmp.path().join("global.gitconfig");
            let sys_cfg = tmp.path().join("system.gitconfig");
            std::fs::create_dir_all(&app_data_dir).expect("create app_data_dir");
            std::fs::create_dir_all(&home_dir).expect("create home_dir");
            std::fs::create_dir_all(&xdg_dir).expect("create xdg_dir");
            std::fs::write(&global_cfg, b"").expect("write global cfg");
            std::fs::write(&sys_cfg, b"").expect("write sys cfg");

            let state = AppState::with_data_dir(&app_data_dir);
            state.set_git_env_overrides(vec![
                (
                    std::ffi::OsString::from("HOME"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("USERPROFILE"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("XDG_CONFIG_HOME"),
                    xdg_dir.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("GIT_CONFIG_GLOBAL"),
                    global_cfg.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("GIT_CONFIG_SYSTEM"),
                    sys_cfg.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("GIT_CONFIG_NOSYSTEM"),
                    std::ffi::OsString::from("1"),
                ),
            ]);
            let rt_handle = tokio::runtime::Handle::current();

            // 1. 携带捕获到的 Tokio Handle 在无 Tokio 上下文的裸 std::thread 中触发断连取消（oneshot 确定性屏障）
            let op_id_with_handle =
                format!("op-disconnect-handle-{}", uuid::Uuid::new_v4().simple());
            let op_clone_1 = op_id_with_handle.clone();
            let handle_for_thread = rt_handle.clone();
            let (ack_tx_1, ack_rx_1) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                assert!(
                    tokio::runtime::Handle::try_current().is_err(),
                    "plain std::thread must not have an ambient Tokio runtime context"
                );
                commands::dispatch_clone_disconnect_cancel_with_ack(
                    Some(&handle_for_thread),
                    op_clone_1,
                    Some(ack_tx_1),
                );
            })
            .join()
            .expect("plain std::thread disconnect cancel with handle must not panic");

            tokio::time::timeout(std::time::Duration::from_secs(5), ack_rx_1)
                .await
                .expect("timed out waiting for handle-dispatched disconnect cancel ack")
                .expect("ack channel closed");
            let target_1 = tmp.path().join("cancelled-by-handle");
            let resp_1 = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: "file:///nonexistent/d-r2-p1-05-a.git".to_string(),
                    target_path: target_1.to_string_lossy().into_owned(),
                    branch: None,
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: op_id_with_handle,
                },
                |_frame| {},
            )
            .await
            .expect("pre-cancelled clone via handle dispatch must return Cancelled");
            assert_eq!(resp_1.terminal_kind, ipc::CloneTerminalKind::Cancelled);
            assert!(!target_1.exists());

            // 2. 兜底分支（无 Tokio Handle）同样在裸 std::thread 中安全运行且零 panic（oneshot 确定性屏障）
            let op_id_fallback =
                format!("op-disconnect-fallback-{}", uuid::Uuid::new_v4().simple());
            let op_clone_2 = op_id_fallback.clone();
            let (ack_tx_2, ack_rx_2) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                assert!(tokio::runtime::Handle::try_current().is_err());
                commands::dispatch_clone_disconnect_cancel_with_ack(
                    None,
                    op_clone_2,
                    Some(ack_tx_2),
                );
            })
            .join()
            .expect("plain std::thread disconnect cancel fallback must not panic");

            tokio::time::timeout(std::time::Duration::from_secs(5), ack_rx_2)
                .await
                .expect("timed out waiting for fallback disconnect cancel ack")
                .expect("ack channel closed");
            let target_2 = tmp.path().join("cancelled-by-fallback");
            let resp_2 = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: "file:///nonexistent/d-r2-p1-05-b.git".to_string(),
                    target_path: target_2.to_string_lossy().into_owned(),
                    branch: None,
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: op_id_fallback,
                },
                |_frame| {},
            )
            .await
            .expect("pre-cancelled clone via fallback thread must return Cancelled");
            assert_eq!(resp_2.terminal_kind, ipc::CloneTerminalKind::Cancelled);
            assert!(!target_2.exists());
        });
    }

    /// D-R2-P1-06 & I-R1-P1-04 & I-R1-P1-05 & I-R1-P1-06 & I-R1-P1-13：
    /// 全平台无条件验证同路径物理目录替换（路径派生 repoId 相同但底层物理目录 FileIdentity 变化）在原生开窗前被后端交付上下文以 StaleState 拦截、
    /// 纯净 requestId（不编入预期 repoId）生效、原会话与 watcher 按精确代次完整回收、bookmarks.json 零额外变更，且关闭重开新代次不受旧交付记录影响
    #[test]
    fn d_r2_p1_06_clone_delivery_repo_id_mismatch_blocks_before_native_window_side_effects() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread runtime for clone delivery drift guard test");
        rt.block_on(async {
            let tmp = crate::platform::ExclusiveTempDir::new("turret-d-r2-p1-06")
                .expect("create isolated temp dir");
            let app_data_dir = tmp.path().join("app-data");
            let home_dir = tmp.path().join("home");
            let xdg_dir = tmp.path().join("xdg");
            let global_cfg = tmp.path().join("global.gitconfig");
            let sys_cfg = tmp.path().join("system.gitconfig");
            std::fs::create_dir_all(&app_data_dir).expect("create app_data_dir");
            std::fs::create_dir_all(&home_dir).expect("create home_dir");
            std::fs::create_dir_all(&xdg_dir).expect("create xdg_dir");
            std::fs::write(
                &global_cfg,
                b"[user]\n\tname = Clone Guard\n\temail = clone-guard@turret.local\n",
            )
            .expect("write global cfg");
            std::fs::write(&sys_cfg, b"").expect("write sys cfg");

            let iso_envs = vec![
                (
                    std::ffi::OsString::from("HOME"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("USERPROFILE"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("XDG_CONFIG_HOME"),
                    xdg_dir.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("GIT_CONFIG_GLOBAL"),
                    global_cfg.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("GIT_CONFIG_SYSTEM"),
                    sys_cfg.as_os_str().to_os_string(),
                ),
                (
                    std::ffi::OsString::from("GIT_CONFIG_NOSYSTEM"),
                    std::ffi::OsString::from("1"),
                ),
            ];

            let run_git = |cwd: &Path, args: &[&str]| {
                let git_bin = crate::env_fix::EnvFixState::new().resolve_git_program(None);
                let template_spec = crate::platform::build_git_command_spec(
                    crate::platform::current_platform(),
                    Some(&git_bin),
                    &[],
                    None,
                    crate::platform::AuthMode::BackgroundNonInteractive,
                    crate::platform::PathResolutionMode::BuiltinFastPaths,
                );
                let os_spec = crate::platform::OsCommandSpec {
                    program: std::ffi::OsString::from(git_bin),
                    args: args.iter().map(std::ffi::OsString::from).collect(),
                    cwd: Some(cwd.to_path_buf()),
                    policy: template_spec.policy,
                };
                let mut cmd = crate::platform::build_std_command_os(&os_spec);
                cmd.env("GIT_TERMINAL_PROMPT", "0")
                    .env("LC_ALL", "C")
                    .env("LANG", "C")
                    .env("GIT_AUTHOR_DATE", "1720000000 +0000")
                    .env("GIT_COMMITTER_DATE", "1720000000 +0000");
                for (k, v) in &iso_envs {
                    cmd.env(k, v);
                }
                let out = cmd.output().expect("run isolated git setup");
                assert!(
                    out.status.success(),
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };

            // 构造源仓与另一个独立的替代仓
            let src_repo = tmp.path().join("source-repo");
            let impostor_repo = tmp.path().join("impostor-repo");
            std::fs::create_dir_all(&src_repo).expect("create src_repo");
            std::fs::create_dir_all(&impostor_repo).expect("create impostor_repo");
            for (dir, content) in [
                (&src_repo, b"source\n".as_slice()),
                (&impostor_repo, b"impostor\n".as_slice()),
            ] {
                run_git(dir, &["init", "--template=", "-b", "main"]);
                std::fs::write(dir.join("README.md"), content).expect("write README.md");
                run_git(dir, &["add", "README.md"]);
                run_git(
                    dir,
                    &[
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "tag.gpgsign=false",
                        "commit",
                        "-m",
                        "init",
                    ],
                );
            }

            let state = AppState::with_data_dir(&app_data_dir);
            state.set_git_env_overrides(iso_envs.clone());

            // 场景 A（I-R2-P1-09 恢复异 repoId 漂移验收）：Clone 交付目录移走并替换为指向另一独立仓的符号链接/Windows 目录联接，
            // 规范 gitdir 变为 impostor_repo（actual_repo_id != delivered_repo_id），使用纯净 requestId 拦截且零建窗/零错仓句柄/零错仓绑定/零错仓 recent/原会话回收
            let diff_id_target = tmp.path().join("cloned-diff-id-target");
            let diff_clone = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: src_repo.to_string_lossy().into_owned(),
                    target_path: diff_id_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: format!("op-p1-09-diff-id-{}", uuid::Uuid::new_v4().simple()),
                },
                |_frame| {},
            )
            .await
            .expect("clone source repo for diff-id drift");
            assert_eq!(diff_clone.terminal_kind, ipc::CloneTerminalKind::Completed);
            let diff_delivered_repo_id = diff_clone.repo_id.expect("diff delivered repo_id");
            let diff_delivered_wt = diff_clone.worktree_path.expect("diff delivered worktree_path");
            let diff_moved_aside = tmp.path().join("cloned-diff-id-moved-aside");
            std::fs::rename(&diff_id_target, &diff_moved_aside).expect("move diff_id_target aside");
            if crate::platform::current_platform() == crate::platform::PlatformTarget::Windows {
                let status = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(&diff_id_target)
                    .arg(&impostor_repo)
                    .status()
                    .expect("mklink /J impostor repo to diff_id_target");
                assert!(status.success(), "Windows mklink /J must succeed");
            } else {
                let status = std::process::Command::new("/bin/ln")
                    .arg("-s")
                    .arg(&impostor_repo)
                    .arg(&diff_id_target)
                    .status()
                    .expect("symlink impostor repo to diff_id_target");
                assert!(status.success(), "POSIX ln -s must succeed");
            }
            let diff_impostor_canonical_git =
                std::fs::canonicalize(diff_id_target.join(".git")).expect("canon impostor .git");
            let diff_impostor_repo_id =
                crate::repo_manager::derive_repo_id(&diff_impostor_canonical_git);
            assert_ne!(
                diff_impostor_repo_id, diff_delivered_repo_id,
                "symlink/junction to independent impostor_repo must yield a different repoId"
            );

            let diff_win_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let diff_win_cb = Arc::clone(&diff_win_calls);
            let diff_err = focus_or_open_repo_in_state_with_window_creator(
                &state,
                ipc::WindowFocusRequest {
                    path: diff_delivered_wt,
                    preferred_window_label: Some("main".to_string()),
                    request_id: "clone-open-diff-id-1".to_string(),
                },
                move |_label, _title| {
                    let c = Arc::clone(&diff_win_cb);
                    async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
            )
            .await
            .expect_err("different-repoId clone delivery drift must be rejected before native window open");
            assert_eq!(diff_err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                diff_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("clone_delivery_repo_id_mismatch")
            );
            assert_eq!(
                diff_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("actualRepoId"))
                    .and_then(serde_json::Value::as_str),
                Some(diff_impostor_repo_id.as_str())
            );
            assert_eq!(
                diff_win_calls.load(Ordering::SeqCst),
                0,
                "zero native windows may be created when clone delivery repoId drifts"
            );
            assert!(
                state
                    .repo_manager
                    .window_label_for_repo(&diff_impostor_repo_id)
                    .is_none(),
                "impostor repo must have zero window bindings"
            );
            assert!(
                state.repo_manager.get_handle(&diff_impostor_repo_id).is_err(),
                "impostor repo must not be opened in RepoManager"
            );
            assert!(
                state.repo_manager.get_handle(&diff_delivered_repo_id).is_err(),
                "original unreferenced clone session must be reclaimed on diff-id drift"
            );
            let bm_after_diff = commands::bookmarks_list_in_state(&state)
                .await
                .expect("list bookmarks after diff-id drift reject");
            assert!(
                bm_after_diff.recents.iter().all(|r| r.canonical_git_dir_path
                    != diff_impostor_canonical_git.to_string_lossy()),
                "impostor repo must never be persisted into recents"
            );
            let _ = std::fs::remove_file(&diff_id_target)
                .or_else(|_| std::fs::remove_dir(&diff_id_target));

            // 场景 B（同 ID 物理替换）：规范路径与路径派生 repoId 相同，底层物理目录 FileIdentity 变化
            let delivered_dir = tmp.path().join("cloned-target");
            let clone_resp = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: src_repo.to_string_lossy().into_owned(),
                    target_path: delivered_dir.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: format!("op-p1-06-{}", uuid::Uuid::new_v4().simple()),
                },
                |_frame| {},
            )
            .await
            .expect("clone source repo");
            assert_eq!(clone_resp.terminal_kind, ipc::CloneTerminalKind::Completed);
            let delivered_repo_id = clone_resp.repo_id.expect("delivered repo_id");
            let delivered_wt = clone_resp.worktree_path.expect("delivered worktree_path");
            let bm_file_path = app_data_dir.join("bookmarks.json");
            let bm_bytes_before_open =
                std::fs::read(&bm_file_path).expect("read bookmarks.json before drifted open");

            // 保持目标路径完全不变，将交付目录移走并把另一独立物理仓库移入相同路径
            let moved_aside = tmp.path().join("cloned-moved-aside");
            std::fs::rename(&delivered_dir, &moved_aside).expect("move cloned dir aside");
            std::fs::rename(&impostor_repo, &delivered_dir)
                .expect("move impostor repo onto identical delivered_dir path");

            let impostor_canonical_git =
                std::fs::canonicalize(delivered_dir.join(".git")).expect("canon impostor .git");
            let impostor_repo_id = crate::repo_manager::derive_repo_id(&impostor_canonical_git);
            assert_eq!(
                impostor_repo_id, delivered_repo_id,
                "same-path physical replacement must keep identical path-derived repoId to prove physical FileIdentity check"
            );

            // 使用纯净 requestId（无隐式后缀），完全依赖后端登记的物理交付上下文在建窗前拦截
            let window_create_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let window_create_cb = Arc::clone(&window_create_calls);
            let req = ipc::WindowFocusRequest {
                path: delivered_wt,
                preferred_window_label: Some("main".to_string()),
                request_id: "clone-open-1".to_string(),
            };

            let err = focus_or_open_repo_in_state_with_window_creator(
                &state,
                req,
                move |_label, _title| {
                    let c = Arc::clone(&window_create_cb);
                    async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
            )
            .await
            .expect_err("same-path physical clone delivery drift must be rejected before native window open");

            assert_eq!(err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("clone_delivery_repo_id_mismatch")
            );
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("physicalIdentityDrifted"))
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                window_create_calls.load(Ordering::SeqCst),
                0,
                "zero native windows may be created when clone delivery physical identity drifts"
            );
            assert!(
                state
                    .repo_manager
                    .window_label_for_repo(&delivered_repo_id)
                    .is_none(),
                "drifted repo must have zero window bindings"
            );
            assert!(
                state.repo_manager.get_handle(&delivered_repo_id).is_err(),
                "original unreferenced clone session must be cleanly detached and recycled on drift"
            );
            assert_eq!(
                std::fs::read(&bm_file_path).expect("read bookmarks.json after drift reject"),
                bm_bytes_before_open,
                "drifted window open must not mutate bookmarks.json"
            );

            // 场景 C（I-R2-P1-04 失败回滚恢复交付预期 + 复用 operation_id 隔离）：
            // C1：克隆仓 1 使用共享 op_id，首次开窗在 create_window 失败并回滚 -> 交付预期必须恢复，随后同路径掉包仍能被拦截；
            // C2：克隆仓 2 复用同一已终结 operation_id，绝不清除克隆仓 1 的活跃交付预期。
            let shared_op_id = format!("op-reused-{}", uuid::Uuid::new_v4().simple());
            let retry_dir_1 = tmp.path().join("cloned-retry-1");
            let retry_dir_2 = tmp.path().join("cloned-retry-2");
            let retry_impostor_1 = tmp.path().join("retry-impostor-1");
            std::fs::create_dir_all(&retry_impostor_1).expect("create retry_impostor_1");
            run_git(&retry_impostor_1, &["init", "--template=", "-b", "main"]);
            std::fs::write(retry_impostor_1.join("README.md"), b"retry-impostor\n")
                .expect("write retry impostor README");
            run_git(&retry_impostor_1, &["add", "README.md"]);
            run_git(
                &retry_impostor_1,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                    "commit",
                    "-m",
                    "impostor init",
                ],
            );

            let c1 = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: src_repo.to_string_lossy().into_owned(),
                    target_path: retry_dir_1.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: shared_op_id.clone(),
                },
                |_| {},
            )
            .await
            .expect("clone retry_dir_1");
            let c1_repo_id = c1.repo_id.expect("c1 repo id");
            let c1_wt = c1.worktree_path.expect("c1 wt");

            // 复用完全相同的 operation_id 克隆第二个独立仓 -> 不得覆盖或删除 c1 的活跃待交付预期
            let c2 = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: src_repo.to_string_lossy().into_owned(),
                    target_path: retry_dir_2.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: shared_op_id,
                },
                |_| {},
            )
            .await
            .expect("clone retry_dir_2 reusing terminated op_id");
            let c2_repo_id = c2.repo_id.expect("c2 repo id");

            // c1 首次开窗在 create_window 瞬态失败并回滚 -> 预期记录必须恢复、原克隆会话仍存活
            let transient_err = focus_or_open_repo_in_state_with_window_creator(
                &state,
                ipc::WindowFocusRequest {
                    path: c1_wt.clone(),
                    preferred_window_label: Some("win-c1-fail".to_string()),
                    request_id: "c1-open-fail".to_string(),
                },
                |_, _| async { Err(ipc::AppError::io_error("simulated transient webview failure")) },
            )
            .await
            .expect_err("simulated create_window failure must return error");
            assert_eq!(transient_err.code, ipc::AppErrorCode::IoError);
            assert!(
                state.repo_manager.get_handle(&c1_repo_id).is_ok(),
                "transient create_window rollback must preserve original unreferenced clone session"
            );

            // 现在在重试前将 retry_dir_1 同路径物理掉包 -> 恢复的交付预期仍必须拦截
            let retry_dir_1_aside = tmp.path().join("cloned-retry-1-aside");
            std::fs::rename(&retry_dir_1, &retry_dir_1_aside).expect("move retry_dir_1 aside");
            std::fs::rename(&retry_impostor_1, &retry_dir_1).expect("swap retry_impostor_1 in");
            let retry_drift_err = focus_or_open_repo_in_state_with_window_creator(
                &state,
                ipc::WindowFocusRequest {
                    path: c1_wt,
                    preferred_window_label: Some("win-c1-retry".to_string()),
                    request_id: "c1-open-retry".to_string(),
                },
                |_, _| async { panic!("restored delivery expectation must reject before create_window") },
            )
            .await
            .expect_err("I-R2-P1-04: restored delivery expectation after rollback and reused op_id must still reject drift");
            assert_eq!(retry_drift_err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                retry_drift_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("clone_delivery_repo_id_mismatch")
            );
            assert!(state.repo_manager.get_handle(&c1_repo_id).is_err());

            // 场景 D（I-R2-P1-05 异步建窗期间物理目录替换）：
            // 在 `create_window` 异步回调执行期间把 `retry_dir_2` 同路径物理掉包 -> `commit_with_cleanup` 必须拦截、销毁窗口并回收原会话
            let async_impostor = tmp.path().join("async-swap-impostor");
            std::fs::create_dir_all(&async_impostor).expect("create async_impostor");
            run_git(&async_impostor, &["init", "--template=", "-b", "main"]);
            std::fs::write(async_impostor.join("README.md"), b"async-impostor\n")
                .expect("write async impostor README");
            run_git(&async_impostor, &["add", "README.md"]);
            run_git(
                &async_impostor,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                    "commit",
                    "-m",
                    "async impostor init",
                ],
            );
            let retry_dir_2_for_cb = retry_dir_2.clone();
            let retry_dir_2_aside = tmp.path().join("cloned-retry-2-aside");
            let async_swap_err = focus_or_open_repo_in_state_with_window_creator(
                &state,
                ipc::WindowFocusRequest {
                    path: retry_dir_2.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-c2-async-swap".to_string()),
                    request_id: "c2-open-async-swap".to_string(),
                },
                move |_label, _title| async move {
                    std::fs::rename(&retry_dir_2_for_cb, &retry_dir_2_aside)
                        .expect("move retry_dir_2 aside during async create_window");
                    std::fs::rename(&async_impostor, &retry_dir_2_for_cb)
                        .expect("swap async_impostor in during async create_window");
                    Ok(())
                },
            )
            .await
            .expect_err("I-R2-P1-05: physical directory replacement during async create_window must be rejected at commit_with_cleanup");
            assert_eq!(async_swap_err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                async_swap_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("clone_delivery_repo_id_mismatch")
            );
            assert_eq!(
                async_swap_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("physicalIdentityDrifted"))
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert!(
                state.repo_manager.window_label_for_repo(&c2_repo_id).is_none(),
                "async commit drift must leave zero window binding"
            );
            assert!(
                state.repo_manager.get_handle(&c2_repo_id).is_err(),
                "async commit drift must cleanly detach and recycle original clone session"
            );

            // 场景 E（I-R1-P1-05 会话代次归属隔离）：Clone 交付会话关闭后重开新代次无窗口会话，
            // 旧交付记录随旧会话关闭自动清除，绝不误杀或干扰重开后的新代次会话
            let gen_target = tmp.path().join("cloned-gen-isolation");
            let gen_clone = commands::repo_clone_with_sink_in_state(
                &state,
                ipc::CloneRepoRequest {
                    remote_url: src_repo.to_string_lossy().into_owned(),
                    target_path: gen_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: ipc::SyncAuthMode::NonInteractive,
                    operation_id: format!("op-p1-05-gen-{}", uuid::Uuid::new_v4().simple()),
                },
                |_frame| {},
            )
            .await
            .expect("clone for session generation isolation");
            let gen_repo_id = gen_clone.repo_id.expect("gen repo id");
            let gen_wt = gen_clone.worktree_path.expect("gen wt");
            let gen1 = state
                .repo_manager
                .get_handle(&gen_repo_id)
                .expect("handle gen 1")
                .session_generation();

            assert!(commands::repo_close_in_state(&state, gen_repo_id.clone())
                .await
                .expect("close gen 1"));
            let (reopened_h, _) = state
                .repo_manager
                .open_repo_handle(&gen_target, None)
                .await
                .expect("reopen unattached gen 2");
            let gen2 = reopened_h.session_generation();
            assert!(gen2 > gen1);

            // 无关路径解析失败绝不误删、也不误关 gen2
            let _ = focus_or_open_repo_in_state_with_window_creator(
                &state,
                ipc::WindowFocusRequest {
                    path: tmp.path().join("nonexistent-unrelated").to_string_lossy().into_owned(),
                    preferred_window_label: None,
                    request_id: "unrelated-bad-path".to_string(),
                },
                |_, _| async { Ok(()) },
            )
            .await
            .expect_err("unrelated nonexistent path fails cleanly");
            assert_eq!(
                state
                    .repo_manager
                    .get_handle(&gen_repo_id)
                    .expect("gen 2 must survive")
                    .session_generation(),
                gen2
            );

            // 正常打开 gen2 顺利绑定窗口
            let opened_gen2 = focus_or_open_repo_in_state_with_window_creator(
                &state,
                ipc::WindowFocusRequest {
                    path: gen_wt,
                    preferred_window_label: Some("win-gen2".to_string()),
                    request_id: "normal-open-gen2".to_string(),
                },
                |_, _| async { Ok(()) },
            )
            .await
            .expect("opening reopened gen 2 must succeed");
            assert_eq!(opened_gen2.outcome, ipc::WindowFocusOutcome::OpenedNew);
            assert_eq!(opened_gen2.window_label, "win-gen2");
            let _ = commands::repo_close_in_state(&state, gen_repo_id).await;
        });
    }

    /// RES-R1-P1-03：原生窗口 `show`/`set_focus` 失败时，必须销毁已建窗口、回滚绑定与无引用会话、不写最近记录并返回真实错误
    #[test]
    fn res_r2_p1_03_native_activation_failure_rolls_back_binding_session_and_recents() {
        use std::ffi::OsString;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread rt");
        rt.block_on(async {
            let tmp =
                crate::platform::ExclusiveTempDir::new("res-r2-p1-03-native-activation-rollback")
                    .expect("create isolated tmp");
            let data_dir = tmp.path().join("app-data");
            let home_dir = tmp.path().join("home");
            std::fs::create_dir_all(&home_dir).expect("create isolated home");
            let repo_dir = tmp.path().join("repo");
            std::fs::create_dir_all(&repo_dir).expect("create repo dir");

            let env_state = crate::env_fix::EnvFixState::new();
            let git_bin = env_state.resolve_git_program(None);
            let repo_dir_str = repo_dir.to_string_lossy().into_owned();
            let init_spec = crate::platform::build_git_command_spec(
                crate::platform::current_platform(),
                Some(&git_bin),
                &["init", "-b", "main"],
                Some(&repo_dir_str),
                crate::platform::AuthMode::BackgroundNonInteractive,
                crate::platform::PathResolutionMode::BuiltinFastPaths,
            );
            let mut init_cmd = crate::platform::build_std_command(&init_spec);
            init_cmd
                .env("HOME", &home_dir)
                .env("USERPROFILE", &home_dir)
                .env("XDG_CONFIG_HOME", &home_dir)
                .env("GIT_CONFIG_GLOBAL", home_dir.join("empty.gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1");
            assert!(init_cmd.status().expect("git init").success());

            let state = AppState::with_env_and_data_dir(env_state, &data_dir);
            state.set_git_env_overrides(vec![
                (OsString::from("HOME"), home_dir.as_os_str().to_os_string()),
                (
                    OsString::from("USERPROFILE"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("XDG_CONFIG_HOME"),
                    home_dir.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("GIT_CONFIG_GLOBAL"),
                    home_dir.join("empty.gitconfig").into_os_string(),
                ),
                (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            ]);

            let destroyed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let destroyed_for_cb = Arc::clone(&destroyed);
            let err = focus_or_open_repo_in_state_with_activation_hooks(
                &state,
                ipc::WindowFocusRequest {
                    path: repo_dir.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-activate-fail".to_string()),
                    request_id: "req-activate-fail".to_string(),
                },
                |label, _title| async move { Ok(label) },
                |_created_win, _resp| {
                    Err(ipc::AppError::internal_error(
                        "simulated native show/set_focus failure",
                    ))
                },
                move |_created_win| {
                    destroyed_for_cb.store(true, Ordering::SeqCst);
                },
            )
            .await
            .expect_err("native activation failure must propagate real error");

            assert_eq!(err.code, ipc::AppErrorCode::Internal);
            assert!(
                err.message
                    .contains("simulated native show/set_focus failure"),
                "must return real activation error, got: {}",
                err.message
            );
            assert!(
                destroyed.load(Ordering::SeqCst),
                "created window must be destroyed on native activation failure"
            );
            assert!(
                state
                    .repo_manager
                    .repo_id_for_window("win-activate-fail")
                    .is_none(),
                "window binding must be rolled back on native activation failure"
            );
            assert!(
                state.repo_manager.list_open_repo_ids().is_empty(),
                "unreferenced repo session must be closed on native activation failure"
            );
            let bookmarks = state
                .repo_manager
                .list_bookmarks()
                .expect("list bookmarks after rollback");
            assert!(
                bookmarks.recents.is_empty(),
                "failed native activation must not write recent repos"
            );
        });
    }
}
