use super::*;

/// Tauri 动作路由事件名（后端通过 `action_dispatch` 或原生菜单通知前端活动窗口执行已交付动作，不含 `.`）
pub const ACTION_DISPATCH_EVENT: &str = "turret:action";

pub(crate) static NEXT_ACTION_EVENT_SEQ: AtomicU64 = AtomicU64::new(1);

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

pub(crate) type ActionDispatchListenerCallback = Arc<
    dyn Fn(&ipc::IpcEventEnvelope<ActionDispatchEventPayload>) -> Result<(), String> + Send + Sync,
>;

pub(crate) struct RegisteredActionDispatchListener {
    id: u64,
    callback: ActionDispatchListenerCallback,
}

#[derive(Default)]
pub(crate) struct ActionDispatchListenerHub {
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

pub(crate) fn build_action_dispatch_envelope_with_context(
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

pub(crate) fn build_envelope_for_window(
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

pub(crate) fn collect_sorted_action_targets(app: &tauri::AppHandle) -> Vec<ActionTargetWindow> {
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

pub(crate) fn emit_action_dispatch_event_with_app(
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

pub(crate) fn dispatch_native_menu_action_with_app(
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

pub(crate) fn emit_action_dispatch_event(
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

pub(crate) fn is_dispatchable_native_menu_action(action_id: &str) -> bool {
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
