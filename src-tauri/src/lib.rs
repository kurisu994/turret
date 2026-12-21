//! Turret Tauri v2 后端库入口与 IPC 命令注册中心

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

pub mod ai;
pub mod env_fix;
pub mod git;
pub mod ipc;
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
        Self {
            env_fix: crate::env_fix::EnvFixState::shared().clone(),
            repo_manager: Arc::clone(crate::repo_manager::RepoManager::shared()),
            watcher_registry: Arc::clone(crate::watcher::RepoWatcherRegistry::shared()),
        }
    }

    /// 构造独立隔离的 `AppState` 实例（供测试验证打开/监听/关闭完整生命周期）
    pub fn new(env_fix: crate::env_fix::EnvFixState) -> Self {
        let repo_manager = crate::repo_manager::RepoManager::new_shared(env_fix.clone());
        let watcher_registry = crate::watcher::RepoWatcherRegistry::new_shared();
        Self {
            env_fix,
            repo_manager,
            watcher_registry,
        }
    }

    /// 打开本地仓库并在活跃 Tokio runtime 内自动注册并启动对应 `RepoWatcher`
    pub async fn open_repo(
        &self,
        path: &std::path::Path,
    ) -> Result<ipc::RepoSnapshot, ipc::AppError> {
        let (handle, snapshot) = self.repo_manager.open_repo_handle(path, None).await?;
        // 仅在活跃 Tokio runtime 下自动启动后台监听，避免无 Tokio runtime 的纯同步路径受阻
        if tokio::runtime::Handle::try_current().is_ok() {
            self.watcher_registry
                .watch_repo(handle, crate::watcher::WatchConfig::default())?;
        }
        Ok(snapshot)
    }

    /// 关闭指定已打开仓库：先调用 `stop_and_wait` 彻底停止并移除监听器，再从 `RepoManager` 注销仓库句柄
    pub async fn close_repo(&self, repo_id: &str) -> Result<bool, ipc::AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(ipc::AppError::invalid_input(
                "Repository id must not be empty",
            ));
        }
        let _ = self.watcher_registry.unwatch_repo_and_wait(trimmed).await;
        Ok(self.repo_manager.close_repo(trimmed))
    }
}

/// 10P 占位及基础 IPC 命令子模块（避免 Tauri v2 命令宏在 crate root 与 pub fn 冲突）
pub mod commands {
    use crate::ai;
    use crate::git;
    use crate::ipc::{
        AiGenerateCommitRequest, AppBootstrapResponse, AppError, CommitRequest, DiffRequest,
        DiffResponse, IpcStreamFrame, LayoutSnapshot, PingRequest, PingResponse, RepoSnapshot,
        StagePathsRequest, UnstagePathsRequest, WindowKind,
    };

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

    /// 打开本地 Git 仓库、自动注册并启动对应仓库的 `RepoWatcher` 监听器，返回初始快照
    ///
    /// 注：原生 `notify` crate 因 `src-tauri/Cargo.toml` 冻结暂不新增，留待冻结变更审批；
    /// 此入口同时由 Tauri async command 与无 Tauri 运行时的测试/冒烟路径复用 `AppState::shared()`。
    #[tauri::command]
    pub async fn repo_open(path: String) -> Result<RepoSnapshot, AppError> {
        crate::AppState::shared()
            .open_repo(std::path::Path::new(&path))
            .await
    }

    /// 关闭指定已打开仓库：通过 `stop_and_wait` 停止并移除对应 `RepoWatcher`，再从 `RepoManager` 注销句柄
    ///
    /// 注：10P 冻结契约 `tests/fixtures/contracts/ipc-commands.json` 固定 13 个 IPC 命令，
    /// 暂不改动 `REGISTERED_IPC_COMMANDS`，先作为生产与测试统一的异步关闭生命周期入口。
    pub async fn repo_close(repo_id: String) -> Result<bool, AppError> {
        crate::AppState::shared().close_repo(&repo_id).await
    }

    /// 获取指定仓库的最新只读状态快照（实时只读刷新以感知外部变更）
    #[tauri::command]
    pub async fn repo_get_snapshot(repo_id: String) -> Result<RepoSnapshot, AppError> {
        crate::repo_manager::RepoManager::shared()
            .get_snapshot(&repo_id, None)
            .await
    }

    /// 暂存指定相对路径列表并返回最新仓库快照
    #[tauri::command]
    pub async fn repo_stage_paths(request: StagePathsRequest) -> Result<RepoSnapshot, AppError> {
        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        git::cli_writer::stage_paths(&handle, request, None).await
    }

    /// 取消暂存指定相对路径列表并返回最新仓库快照
    #[tauri::command]
    pub async fn repo_unstage_paths(
        request: UnstagePathsRequest,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        git::cli_writer::unstage_paths(&handle, request, None).await
    }

    /// 执行 Git 提交操作（10P 占位桩）
    #[tauri::command]
    pub fn repo_commit(request: CommitRequest) -> Result<RepoSnapshot, AppError> {
        let _ = request;
        Err(git::not_implemented("repo_commit", "10D.2"))
    }

    /// 获取指定文件或 Hunk 的结构化 Diff（10P 占位桩）
    #[tauri::command]
    pub fn repo_get_diff(request: DiffRequest) -> Result<DiffResponse, AppError> {
        let _ = request;
        Err(git::not_implemented("repo_get_diff", "10E.1"))
    }

    /// `ai_generate_commit_message` 核心桩逻辑（供 Tauri 命令与无窗口冒烟共用）
    pub fn ai_generate_commit_message_impl(
        request: AiGenerateCommitRequest,
    ) -> Result<(), AppError> {
        let _ = request;
        Err(ai::not_implemented("ai_generate_commit_message", "10E.2"))
    }

    /// 发起 AI 流式生成 Commit Message 请求（携带 Tauri Channel `onEvent`，10P 占位桩）
    #[tauri::command]
    pub fn ai_generate_commit_message(
        request: AiGenerateCommitRequest,
        on_event: tauri::ipc::Channel<IpcStreamFrame>,
    ) -> Result<(), AppError> {
        let _ = on_event;
        ai_generate_commit_message_impl(request)
    }

    /// 取消进行中的 AI Commit Message 生成请求（10P 占位桩）
    #[tauri::command]
    pub fn ai_cancel_generation(request_id: String) -> Result<(), AppError> {
        let _ = request_id;
        Err(ai::not_implemented("ai_cancel_generation", "10E.2"))
    }

    /// 持久化窗口及分栏布局快照（10P 占位桩）
    #[tauri::command]
    pub fn layout_save(layout: LayoutSnapshot) -> Result<(), AppError> {
        let _ = layout;
        Err(AppError::not_implemented("layout_save", "10F.1"))
    }

    /// 读取窗口或仓库级持久化布局快照（10P 占位桩）
    #[tauri::command]
    pub fn layout_load(
        repo_id: Option<String>,
        window_kind: WindowKind,
    ) -> Result<LayoutSnapshot, AppError> {
        let _ = (repo_id, window_kind);
        Err(AppError::not_implemented("layout_load", "10F.1"))
    }

    /// 分发系统菜单或全局动作指令（10P 占位桩）
    #[tauri::command]
    pub fn action_dispatch(action_id: String, repo_id: Option<String>) -> Result<(), AppError> {
        let _ = (action_id, repo_id);
        Err(AppError::not_implemented("action_dispatch", "10F.1"))
    }
}

/// 单一权威 IPC 命令表宏：由唯一列表同时生成 `REGISTERED_IPC_COMMANDS` 与 `tauri::generate_handler!`
macro_rules! with_ipc_commands {
    ($callback:ident) => {
        $callback! {
            ping,
            app_bootstrap,
            repo_open,
            repo_get_snapshot,
            repo_stage_paths,
            repo_unstage_paths,
            repo_commit,
            repo_get_diff,
            ai_generate_commit_message,
            ai_cancel_generation,
            layout_save,
            layout_load,
            action_dispatch
        }
    };
}

macro_rules! define_registered_ipc_commands {
    ($($cmd:ident),* $(,)?) => {
        /// 与 `tauri::generate_handler!` 及 `tests/fixtures/contracts/ipc-commands.json` 严格对齐的单一权威命令全集
        pub const REGISTERED_IPC_COMMANDS: &[&str] = &[$(stringify!($cmd)),*];
    };
}

macro_rules! build_tauri_invoke_handler {
    ($($cmd:ident),* $(,)?) => {
        tauri::generate_handler![$(commands::$cmd),*]
    };
}

with_ipc_commands!(define_registered_ipc_commands);

// 按函数名显式重导出以保持 crate root（如验收测试）调用兼容，避免通配重导出命令宏引发冲突
pub use commands::{
    action_dispatch, ai_cancel_generation, ai_generate_commit_message, layout_load, layout_save,
    repo_close, repo_commit, repo_get_diff, repo_get_snapshot, repo_open, repo_stage_paths,
    repo_unstage_paths,
};
pub use repo_manager::{RepoSnapshotUpdatedEvent, REPO_SNAPSHOT_UPDATED_EVENT};
pub use watcher::RepoWatcherRegistry;

static TAURI_VERSION_BRIDGE_LISTENER_ID: AtomicU64 = AtomicU64::new(0);

/// 将共享 `RepoManager` 的仓库快照版本变更广播挂载到 Tauri `AppHandle`（幂等替换旧监听，避免重复发射）
pub fn install_repo_version_bridge(app: tauri::AppHandle) -> u64 {
    let manager = crate::repo_manager::RepoManager::shared();
    let new_id = manager.register_version_listener(move |event| {
        let _ = app.emit(REPO_SNAPSHOT_UPDATED_EVENT, event);
    });
    let prev_id = TAURI_VERSION_BRIDGE_LISTENER_ID.swap(new_id, Ordering::SeqCst);
    if prev_id != 0 {
        let _ = manager.unregister_version_listener(prev_id);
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

/// 构造挂载完整 IPC 命令路由器、应用状态（含 `RepoWatcherRegistry`）与仓库版本广播桥接的 Tauri Builder
pub fn create_tauri_builder() -> tauri::Builder<tauri::Wry> {
    let app_state = AppState::shared();
    tauri::Builder::default()
        .manage(app_state.env_fix.clone())
        .manage(Arc::clone(&app_state.repo_manager))
        .manage(Arc::clone(&app_state.watcher_registry))
        .manage(app_state)
        .on_window_event(|_window, event| {
            if matches!(event, tauri::WindowEvent::Focused(true)) {
                tauri::async_runtime::spawn(async {
                    let _ = crate::watcher::RepoWatcherRegistry::shared()
                        .on_window_focus_all()
                        .await;
                });
            }
        })
        .setup(|app| {
            install_repo_version_bridge(app.handle().clone());
            Ok(())
        })
        .invoke_handler(with_ipc_commands!(build_tauri_invoke_handler))
}

/// 非 GUI 双向 IPC 冒烟分发入口：按 Tauri 线格式反序列化参数并调用同一批命令实现
pub async fn dispatch_ipc_smoke(
    command: &str,
    payload: serde_json::Value,
    app_data_dir: Option<PathBuf>,
) -> Result<serde_json::Value, ipc::AppError> {
    use crate::ipc::{
        app_bootstrap_with_data_dir, ping, AiGenerateCommitRequest, AppError, CommitRequest,
        DiffRequest, LayoutSnapshot, PingRequest, StagePathsRequest, UnstagePathsRequest,
        WindowKind,
    };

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

    match command {
        "ping" => {
            let args: PingArgs = parse_args(payload)?;
            to_json(ping(args.request)?)
        }
        "app_bootstrap" => {
            let dir_result = app_data_dir.ok_or_else(|| {
                "Application data directory is unavailable in smoke context".to_string()
            });
            to_json(app_bootstrap_with_data_dir(dir_result).await?)
        }
        "repo_open" => {
            let args: RepoOpenArgs = parse_args(payload)?;
            to_json(commands::repo_open(args.path).await?)
        }
        "repo_get_snapshot" => {
            let args: RepoGetSnapshotArgs = parse_args(payload)?;
            to_json(commands::repo_get_snapshot(args.repo_id).await?)
        }
        "repo_stage_paths" => {
            let args: StagePathsArgs = parse_args(payload)?;
            to_json(commands::repo_stage_paths(args.request).await?)
        }
        "repo_unstage_paths" => {
            let args: UnstagePathsArgs = parse_args(payload)?;
            to_json(commands::repo_unstage_paths(args.request).await?)
        }
        "repo_commit" => {
            let args: CommitArgs = parse_args(payload)?;
            to_json(commands::repo_commit(args.request)?)
        }
        "repo_get_diff" => {
            let args: DiffArgs = parse_args(payload)?;
            to_json(commands::repo_get_diff(args.request)?)
        }
        "ai_generate_commit_message" => {
            let args: AiGenerateArgs = parse_args(payload)?;
            let _ = args.on_event;
            commands::ai_generate_commit_message_impl(args.request)?;
            Ok(serde_json::Value::Null)
        }
        "ai_cancel_generation" => {
            let args: AiCancelArgs = parse_args(payload)?;
            commands::ai_cancel_generation(args.request_id)?;
            Ok(serde_json::Value::Null)
        }
        "layout_save" => {
            let args: LayoutSaveArgs = parse_args(payload)?;
            commands::layout_save(args.layout)?;
            Ok(serde_json::Value::Null)
        }
        "layout_load" => {
            let args: LayoutLoadArgs = parse_args(payload)?;
            to_json(commands::layout_load(args.repo_id, args.window_kind)?)
        }
        "action_dispatch" => {
            let args: ActionDispatchArgs = parse_args(payload)?;
            commands::action_dispatch(args.action_id, args.repo_id)?;
            Ok(serde_json::Value::Null)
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
                "repo_commit unexpectedly succeeded in 10P smoke",
            ))
        }
        Err(err) => err,
    };
    if repo_commit_err.code != AppErrorCode::NotImplemented {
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
                "ai_generate_commit_message unexpectedly succeeded in 10P smoke",
            ))
        }
        Err(err) => err,
    };
    if ai_err.code != AppErrorCode::NotImplemented {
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
        passed: REGISTERED_IPC_COMMANDS.len() == 13,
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
        });
        match direct_commit {
            Err(err) if err.code == ipc::AppErrorCode::NotImplemented => {}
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
            install_repo_version_bridge(app.handle().clone());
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
                install_repo_version_bridge(app.handle().clone());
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
    fn tauri_builder_compiles_with_all_13_registered_commands() {
        assert_eq!(REGISTERED_IPC_COMMANDS.len(), 13);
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
}
