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

    /// 关闭指定已打开仓库：先取消该仓所有在途 AI 请求与写操作，再停止并移除监听器、清理图片预览并注销仓库句柄
    pub async fn close_repo(&self, repo_id: &str) -> Result<bool, ipc::AppError> {
        let trimmed = repo_id.trim();
        if trimmed.is_empty() {
            return Err(ipc::AppError::invalid_input(
                "Repository id must not be empty",
            ));
        }
        let _ = cancel_ai_generations_for_repo(trimmed);
        let _ = cancel_operations_for_repo(trimmed);
        let _ = self.watcher_registry.unwatch_repo_and_wait(trimmed).await;
        let _ = crate::git::reader::release_image_previews_for_repo(trimmed);
        Ok(self.repo_manager.close_repo(trimmed))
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

/// 已显式配置的 AI 运行时配置记录（与默认占位值严格隔离，确保生产绝不静默发往默认第三方端点）
#[derive(Debug, Clone)]
struct ConfiguredAiRuntime {
    config: AiRuntimeConfig,
    api_key_configured: Option<bool>,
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
    window_label: Option<String>,
    cancel_handle: crate::ai::client::AiCancelHandle,
    context_cancel: crate::env_fix::CancellationToken,
}

/// 进程级 AI 流式生成会话协调器（单把互斥锁原子维护活跃会话、有界提前取消表、有界终态表与仓/窗口归属）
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
    token: crate::env_fix::CancellationToken,
}

/// 进程级真实写操作取消注册表（绑定 `operation_id -> (repo_id, CancellationToken)` 及有界提前取消表）
#[derive(Default)]
struct ActiveOperationRegistryState {
    active: HashMap<String, ActiveOperationEntry>,
    pre_cancelled_order: VecDeque<String>,
    pre_cancelled_set: HashSet<String>,
    finished_order: VecDeque<String>,
    finished_set: HashSet<String>,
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

fn shared_ai_runtime_config_lock() -> &'static StdMutex<Option<ConfiguredAiRuntime>> {
    static CONFIG: OnceLock<StdMutex<Option<ConfiguredAiRuntime>>> = OnceLock::new();
    CONFIG.get_or_init(|| StdMutex::new(None))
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
        .as_ref()
        .map(|entry| entry.config.clone())
        .unwrap_or_default()
}

/// 读取当前已显式配置的生产 AI 运行时配置（未配置时明确返回 `None`）
pub fn get_configured_ai_runtime_config() -> Option<AiRuntimeConfig> {
    lock_mutex(shared_ai_runtime_config_lock())
        .as_ref()
        .map(|entry| entry.config.clone())
}

/// 查询当前进程是否已显式配置有效 AI 运行时设置
pub fn is_ai_runtime_configured() -> bool {
    lock_mutex(shared_ai_runtime_config_lock()).is_some()
}

/// 更新进程级 AI 运行时配置（写入前严格校验端点、模型名、超时与字符预算）
pub fn set_ai_runtime_config(config: AiRuntimeConfig) -> Result<(), ipc::AppError> {
    set_ai_runtime_config_with_credential_state(config, None)
}

/// 更新进程级 AI 运行时配置并同步记录凭据就绪标记（P0-04：供 `ai.config.sync:<json>` 生产路径调用）
pub fn set_ai_runtime_config_with_credential_state(
    config: AiRuntimeConfig,
    api_key_configured: Option<bool>,
) -> Result<(), ipc::AppError> {
    config.client_config.validate()?;
    if config.char_budget == 0 {
        return Err(ipc::AppError::invalid_input(
            "AI context char_budget must be greater than 0",
        ));
    }
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    *guard = Some(ConfiguredAiRuntime {
        config,
        api_key_configured,
    });
    Ok(())
}

/// 清除当前进程级 AI 运行时配置，恢复到严格的未配置状态
pub fn clear_ai_runtime_config() {
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    *guard = None;
}

/// 严格解析并校验生产 AI 运行时配置与凭据就绪状态（P0-04：绝不回退默认第三方端点）
fn resolve_production_ai_runtime_config(
    keychain: &crate::ai::keychain::KeychainManager,
    operation_id: Option<&str>,
) -> Result<AiRuntimeConfig, ipc::AppError> {
    let configured_opt = lock_mutex(shared_ai_runtime_config_lock()).clone();
    let Some(configured) = configured_opt else {
        let mut err = ipc::AppError::invalid_input(
            "AI commit message generation is not configured; configure provider baseUrl, model, and API key in Settings before generating",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_not_configured",
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    };

    configured.config.client_config.validate()?;
    if configured.config.char_budget == 0 {
        let mut err = ipc::AppError::invalid_input("AI context char_budget must be greater than 0");
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    }

    let account = configured.config.client_config.keychain_account.as_str();
    let credentials_ready = match configured.api_key_configured {
        Some(false) => false,
        Some(true) => true,
        None => keychain.is_configured(account)?,
    };
    if !credentials_ready {
        let mut err = ipc::AppError::auth_failed(
            "AI API credentials are not configured; save a valid API key in Settings before generating",
            Some("category=NotFound".to_string()),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_credentials_not_configured",
            "account": account,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    }

    Ok(configured.config)
}

/// 原子注册 AI 生成会话或消费已先到达的提前取消标记（P0-05 & P1-16）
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
            window_label,
            cancel_handle: cancel_handle.clone(),
            context_cancel: context_cancel.clone(),
        },
    );
    Ok(Some((cancel_handle, context_cancel)))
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

/// 原子注册真实写操作的 `CancellationToken`（若已命中提前取消表则返回已取消令牌）
fn register_active_operation_token(
    operation_id: &str,
    repo_id: &str,
) -> Result<(crate::env_fix::CancellationToken, bool), ipc::AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let mut guard = lock_mutex(shared_active_operation_registry());
    let state = &mut *guard;
    if state.pre_cancelled_set.remove(key) {
        state.pre_cancelled_order.retain(|item| item != key);
        insert_bounded_id(
            &mut state.finished_order,
            &mut state.finished_set,
            key.to_string(),
        );
        let pre_cancelled = crate::env_fix::CancellationToken::new();
        pre_cancelled.cancel();
        return Ok((pre_cancelled, false));
    }
    if state.active.contains_key(key) {
        return Err(ipc::AppError::invalid_input(format!(
            "Repository operation '{key}' is already active"
        )));
    }
    if state.finished_set.remove(key) {
        state.finished_order.retain(|item| item != key);
    }

    let token = crate::env_fix::CancellationToken::new();
    state.active.insert(
        key.to_string(),
        ActiveOperationEntry {
            repo_id: repo_id.to_string(),
            token: token.clone(),
        },
    );
    Ok((token, true))
}

fn finish_active_operation(operation_id: &str) {
    let key = operation_id.trim();
    let mut guard = lock_mutex(shared_active_operation_registry());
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

/// 按 `operation_id` 取消真实在途仓库操作（P0-06：校验跨仓归属，未启动时记入有界提前取消表）
pub fn cancel_repo_operation(
    operation_id: &str,
    repo_id: Option<&str>,
) -> Result<OperationCancelStatus, ipc::AppError> {
    let key = operation_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "Operation cancellation requires a non-empty operation_id",
        ));
    }
    let expected_repo = repo_id.map(str::trim).filter(|s| !s.is_empty());

    let token_to_cancel = {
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
            Some(entry.token.clone())
        } else if state.finished_set.contains(key) {
            return Ok(OperationCancelStatus::AlreadyFinished);
        } else {
            insert_bounded_id(
                &mut state.pre_cancelled_order,
                &mut state.pre_cancelled_set,
                key.to_string(),
            );
            return Ok(OperationCancelStatus::RecordedPreCancel);
        }
    };

    if let Some(token) = token_to_cancel {
        token.cancel();
        return Ok(OperationCancelStatus::CancelledActive);
    }
    Ok(OperationCancelStatus::AlreadyFinished)
}

/// 取消指定仓库下所有活跃在途写操作（用于关仓回收）
pub fn cancel_operations_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let tokens: Vec<crate::env_fix::CancellationToken> = {
        let state = lock_mutex(shared_active_operation_registry());
        state
            .active
            .values()
            .filter(|entry| entry.repo_id == trimmed)
            .map(|entry| entry.token.clone())
            .collect()
    };
    let count = tokens.len();
    for token in tokens {
        token.cancel();
    }
    count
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

    use serde::Deserialize;

    use crate::ai;
    use crate::git;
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

    /// 前端通过 `action_dispatch("ai.config.sync:<json>", null)` 同步 AI 运行时配置的载荷契约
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
        keychain_account: Option<String>,
        #[serde(default)]
        allow_insecure_remote_http: Option<bool>,
        #[serde(default)]
        char_budget: Option<usize>,
        #[serde(default)]
        include_recent_titles: Option<bool>,
        #[serde(default)]
        recent_title_limit: Option<usize>,
        #[serde(default)]
        api_key_configured: Option<bool>,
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

        // 实时纯只读探测磁盘 HEAD 状态，防止外部 `git reset --soft` / `update-ref` 移动 HEAD 但 index_version 未变
        let wt_root = handle.worktree_root().to_path_buf();
        let probe = tokio::task::spawn_blocking(move || git::state::probe_repo_state(&wt_root))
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

    /// 关闭指定已打开仓库：取消在途 AI 与写操作、停止并移除对应 `RepoWatcher`，再清理图片预览并注销句柄
    ///
    /// 注：10P 冻结契约 `tests/fixtures/contracts/ipc-commands.json` 固定 13 个 IPC 命令，
    /// 暂不改动 `REGISTERED_IPC_COMMANDS`，同时可通过 `action_dispatch("repo.close", Some(repo_id))` 触发。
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

    /// 暂存指定相对路径列表并返回最新仓库快照（注册真实 `CancellationToken` 支持按 `operation_id` 取消）
    #[tauri::command]
    pub async fn repo_stage_paths(request: StagePathsRequest) -> Result<RepoSnapshot, AppError> {
        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        let (cancel_token, registered) =
            crate::register_active_operation_token(&request.operation_id, &request.repo_id)?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        git::cli_writer::stage_paths(&handle, request, Some(&cancel_token)).await
    }

    /// 取消暂存指定相对路径列表并返回最新仓库快照（注册真实 `CancellationToken` 支持按 `operation_id` 取消）
    #[tauri::command]
    pub async fn repo_unstage_paths(
        request: UnstagePathsRequest,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        let (cancel_token, registered) =
            crate::register_active_operation_token(&request.operation_id, &request.repo_id)?;
        let _op_guard = ActiveOperationGuard {
            operation_id: request.operation_id.clone(),
            registered,
        };
        git::cli_writer::unstage_paths(&handle, request, Some(&cancel_token)).await
    }

    /// 在单仓串行写队列内执行 Git 提交操作，实时通过共享 Hook 输出桥接转发脱敏日志并支持按 `operation_id` 真实取消
    #[tauri::command]
    pub async fn repo_commit(request: CommitRequest) -> Result<RepoSnapshot, AppError> {
        repo_commit_with_hook_sink(request, None).await
    }

    /// 执行 `repo_commit` 并允许额外注入局部 `HookOutputSink`（P0-06：按 `operation_id` 注册真实 `CancellationToken`）
    pub async fn repo_commit_with_hook_sink(
        request: CommitRequest,
        extra_sink: Option<git::cli_writer::HookOutputSink>,
    ) -> Result<RepoSnapshot, AppError> {
        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        let (cancel_token, registered) =
            crate::register_active_operation_token(&request.operation_id, &request.repo_id)?;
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

    /// 获取指定文件或 Hunk 的结构化 Diff（支持 Text / Image / ModeOnly / RenameOnly / Binary）
    #[tauri::command]
    pub async fn repo_get_diff(request: DiffRequest) -> Result<DiffResponse, AppError> {
        let handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        git::reader::read_file_diff(&handle, request).await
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
        let snapshot = handle.latest_snapshot();
        let fixed = handle.latest_fixed_index_snapshot();

        // 1. P0-05：先在注册生成句柄前原子检查提前取消表；命中立即发唯一 Cancelled 帧并零上下文/零 HTTP 返回
        let Some((cancel_handle, context_cancel)) =
            crate::register_ai_session_or_consume_pre_cancel(
                &request.request_id,
                &request.repo_id,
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

    /// 生产 AI 生成入口核心（P0-04：强制校验显式配置与凭据就绪，绝不静默回退默认第三方端点；支持测试注入 `KeychainManager`）
    pub async fn ai_generate_commit_message_production_with_keychain<F>(
        request: AiGenerateCommitRequest,
        keychain: &ai::keychain::KeychainManager,
        on_frame: F,
    ) -> Result<ai::client::AiGenerationResult, AppError>
    where
        F: FnMut(IpcStreamFrame) -> Result<(), String> + Send,
    {
        validate_ai_request_basics(&request)?;
        // 先核对仓库已注册，保持未注册 repo_id 返回 InvalidInput 的既有契约
        let _handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
        let runtime_cfg =
            crate::resolve_production_ai_runtime_config(keychain, Some(&request.operation_id))?;
        let context_options = ai::context::AiContextOptions {
            commit_mode: request.commit_mode,
            char_budget: runtime_cfg.char_budget,
            include_recent_titles: runtime_cfg.include_recent_titles,
            recent_title_limit: runtime_cfg.recent_title_limit,
        };
        ai_generate_commit_message_with_fallible_sink(
            request,
            &runtime_cfg.client_config,
            context_options,
            keychain,
            None,
            on_frame,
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

    /// 发起 AI 流式生成 Commit Message 请求（实时通过 Tauri Channel `onEvent` 推送有序 `IpcStreamFrame`，断连立即中止底层流）
    #[tauri::command]
    pub async fn ai_generate_commit_message(
        request: AiGenerateCommitRequest,
        on_event: tauri::ipc::Channel<IpcStreamFrame>,
    ) -> Result<(), AppError> {
        ai_generate_commit_message_production_with_keychain(
            request,
            ai::keychain::KeychainManager::shared(),
            move |frame| on_event.send(frame).map_err(|err| err.to_string()),
        )
        .await
        .map(|_| ())
    }

    /// 取消进行中或尚未到达首帧的 AI Commit Message 生成请求（P0-05：原子命中活跃请求或登记有界提前取消表）
    #[tauri::command]
    pub fn ai_cancel_generation(request_id: String) -> Result<(), AppError> {
        crate::cancel_ai_generation_with_status(&request_id).map(|_| ())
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

    /// 分发系统菜单、全局快捷键与 10E 生产动作指令（P0-03 / P0-04 / P0-06）：
    /// - 真实路由 10E 已交付动作、`operation.cancel:<operationId>`、`ai.config.sync:<json>`、`ai.config.clear`、`ai.cancel_repo`、`repo.close`；
    /// - 未交付波次动作（如 `view.history` / `remote.fetch` / `branch.new`）与未知动作继续返回 `NotImplemented`。
    #[tauri::command]
    pub async fn action_dispatch(
        action_id: String,
        repo_id: Option<String>,
    ) -> Result<(), AppError> {
        let trimmed = action_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::invalid_input("action_id must not be empty"));
        }
        let normalized_repo_id = repo_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        // 1. 真实操作取消路径：`operation.cancel:<operationId>`
        if let Some(raw_op_id) = trimmed.strip_prefix("operation.cancel:") {
            let op_id = raw_op_id.trim();
            if op_id.is_empty() {
                return Err(AppError::invalid_input(
                    "operation.cancel requires a non-empty operationId suffix",
                ));
            }
            crate::cancel_repo_operation(op_id, normalized_repo_id.as_deref())?;
            return Ok(());
        }

        // 2. AI 运行时配置同步路径：`ai.config.sync:<json>`（绝不允许静默回退默认第三方端点）
        if let Some(raw_json) = trimmed.strip_prefix("ai.config.sync:") {
            let payload_str = raw_json.trim();
            if payload_str.is_empty() {
                return Err(AppError::invalid_input(
                    "ai.config.sync requires a non-empty JSON configuration payload",
                ));
            }
            let parsed: AiConfigSyncPayload = serde_json::from_str(payload_str).map_err(|err| {
                AppError::invalid_input(format!(
                    "Invalid ai.config.sync JSON payload: {}",
                    crate::ipc::sanitize_diagnostic(&err.to_string())
                ))
            })?;
            if parsed.base_url.trim().is_empty() {
                return Err(AppError::invalid_input(
                    "ai.config.sync requires a non-empty baseUrl",
                ));
            }
            if parsed.model.trim().is_empty() {
                return Err(AppError::invalid_input(
                    "ai.config.sync requires a non-empty model",
                ));
            }
            let defaults = crate::AiRuntimeConfig::default();
            let runtime_cfg = crate::AiRuntimeConfig {
                client_config: ai::client::AiClientConfig {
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
                    keychain_account: parsed
                        .keychain_account
                        .unwrap_or(defaults.client_config.keychain_account),
                    allow_insecure_remote_http: parsed
                        .allow_insecure_remote_http
                        .unwrap_or(defaults.client_config.allow_insecure_remote_http),
                },
                char_budget: parsed.char_budget.unwrap_or(defaults.char_budget),
                include_recent_titles: parsed
                    .include_recent_titles
                    .unwrap_or(defaults.include_recent_titles),
                recent_title_limit: parsed
                    .recent_title_limit
                    .unwrap_or(defaults.recent_title_limit),
            };
            crate::set_ai_runtime_config_with_credential_state(
                runtime_cfg,
                parsed.api_key_configured,
            )?;
            return Ok(());
        }

        match trimmed {
            "ai.config.clear" => {
                crate::clear_ai_runtime_config();
                Ok(())
            }
            "ai.cancel_repo" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input("ai.cancel_repo requires a non-empty repoId")
                })?;
                let _ = crate::cancel_ai_generations_for_repo(&target_repo);
                Ok(())
            }
            "repo.close" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input("repo.close requires a non-empty repoId")
                })?;
                let _ = crate::AppState::shared().close_repo(&target_repo).await?;
                Ok(())
            }
            "repo.refresh" => {
                let target_repo = normalized_repo_id.ok_or_else(|| {
                    AppError::invalid_input("repo.refresh requires a non-empty repoId")
                })?;
                let _ = crate::repo_manager::RepoManager::shared()
                    .get_snapshot(&target_repo, None)
                    .await?;
                Ok(())
            }
            "file.open_repo" => {
                if let Some(repo_path) = normalized_repo_id {
                    let _ = crate::AppState::shared()
                        .open_repo(std::path::Path::new(&repo_path))
                        .await?;
                } else {
                    crate::emit_action_dispatch_event("file.open_repo", None);
                }
                Ok(())
            }
            "view.working_copy" | "app.about" | "app.settings" | "help.documentation" => {
                crate::emit_action_dispatch_event(trimmed, normalized_repo_id);
                Ok(())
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
                let _ = crate::repo_manager::RepoManager::shared().get_handle(&target_repo)?;
                crate::emit_action_dispatch_event(trimmed, Some(target_repo));
                Ok(())
            }
            other => Err(AppError::not_implemented(other, "unscheduled")),
        }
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
    action_dispatch, ai_cancel_generation, ai_generate_commit_message,
    ai_generate_commit_message_production_with_keychain,
    ai_generate_commit_message_with_fallible_sink, ai_generate_commit_message_with_sink,
    layout_load, layout_save, repo_close, repo_commit, repo_commit_with_hook_sink, repo_get_diff,
    repo_get_snapshot, repo_open, repo_stage_paths, repo_unstage_paths,
};
pub use repo_manager::{RepoSnapshotUpdatedEvent, REPO_SNAPSHOT_UPDATED_EVENT};
pub use watcher::RepoWatcherRegistry;

/// Tauri 动作路由事件名（后端通过 `action_dispatch` 通知前端窗口执行已交付动作，不含 `.`）
pub const ACTION_DISPATCH_EVENT: &str = "turret:action";

/// 后端发往前端窗口的 `turret:action` 事件载荷（含唯一 `invocationId` 供前端防双触发去重）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDispatchEventPayload {
    pub action_id: String,
    pub repo_id: Option<String>,
    pub invocation_id: String,
}

fn emit_action_dispatch_event(action_id: &str, repo_id: Option<String>) {
    let app_opt = lock_mutex(shared_tauri_app_handle_lock()).clone();
    if let Some(app) = app_opt {
        let payload = ActionDispatchEventPayload {
            action_id: action_id.to_string(),
            repo_id,
            invocation_id: format!("act-{}", uuid::Uuid::new_v4()),
        };
        let _ = app.emit(ACTION_DISPATCH_EVENT, payload);
    }
}

/// Tauri 提交 Hook 实时脱敏输出事件名（严格符合 Tauri v2 事件命名规范，不含 `.`）
pub const REPO_COMMIT_HOOK_OUTPUT_EVENT: &str = "turret:repo-commit-hook-output";

/// `repo_commit` 实时转发的脱敏 Hook 输出事件载荷（按仓库、操作身份、单调序号与可选显式流类型封装）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitHookOutputEvent {
    pub repo_id: String,
    pub operation_id: String,
    pub seq: u64,
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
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

/// 为单次提交请求构造真实 `HookOutputSink`，逐行脱敏并通过共享集线器与可选局部 sink 实时转发
fn build_commit_hook_sink(
    repo_id: String,
    operation_id: String,
    extra_sink: Option<git::cli_writer::HookOutputSink>,
) -> git::cli_writer::HookOutputSink {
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

/// 将共享提交 Hook 实时脱敏输出流挂载到 Tauri `AppHandle`（幂等替换旧监听，避免重复发射）
pub fn install_commit_hook_bridge(app: tauri::AppHandle) -> u64 {
    let new_id = register_commit_hook_listener(move |event| {
        let envelope = ipc::IpcEventEnvelope {
            event_name: REPO_COMMIT_HOOK_OUTPUT_EVENT.to_string(),
            repo_id: Some(event.repo_id.clone()),
            state_version: None,
            seq: event.seq,
            payload: event,
        };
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

/// 构造挂载完整 IPC 命令路由器、应用状态（含 `RepoWatcherRegistry`）与仓库版本广播桥接的 Tauri Builder
pub fn create_tauri_builder() -> tauri::Builder<tauri::Wry> {
    let app_state = AppState::shared();
    tauri::Builder::default()
        .manage(app_state.env_fix.clone())
        .manage(Arc::clone(&app_state.repo_manager))
        .manage(Arc::clone(&app_state.watcher_registry))
        .manage(app_state)
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(true) => {
                tauri::async_runtime::spawn(async {
                    let _ = crate::watcher::RepoWatcherRegistry::shared()
                        .on_window_focus_all()
                        .await;
                });
            }
            tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
                let _ = cancel_ai_generations_for_window(window.label());
            }
            _ => {}
        })
        .setup(|app| {
            install_repo_version_bridge(app.handle().clone());
            install_commit_hook_bridge(app.handle().clone());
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
            to_json(commands::repo_commit(args.request).await?)
        }
        "repo_get_diff" => {
            let args: DiffArgs = parse_args(payload)?;
            to_json(commands::repo_get_diff(args.request).await?)
        }
        "ai_generate_commit_message" => {
            let args: AiGenerateArgs = parse_args(payload)?;
            let _ = args.on_event;
            commands::ai_generate_commit_message_impl(args.request).await?;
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
            commands::action_dispatch(args.action_id, args.repo_id).await?;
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
            install_repo_version_bridge(app.handle().clone());
            install_commit_hook_bridge(app.handle().clone());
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
                install_commit_hook_bridge(app.handle().clone());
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
}
