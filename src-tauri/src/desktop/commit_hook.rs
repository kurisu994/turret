use super::*;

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

pub(crate) fn lock_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) type CommitHookListenerCallback = Arc<dyn Fn(CommitHookOutputEvent) + Send + Sync>;

pub(crate) struct RegisteredCommitHookListener {
    id: u64,
    callback: CommitHookListenerCallback,
}

/// 进程级提交 Hook 实时输出集线器（锁内仅克隆回调 Arc 列表，锁外派发，绝不跨 await 持锁）
#[derive(Default)]
pub(crate) struct CommitHookListenerHub {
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
pub(crate) fn build_commit_hook_sink(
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

pub(crate) static TAURI_VERSION_BRIDGE_LISTENER_ID: AtomicU64 = AtomicU64::new(0);
pub(crate) static TAURI_COMMIT_HOOK_BRIDGE_LISTENER_ID: AtomicU64 = AtomicU64::new(0);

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
