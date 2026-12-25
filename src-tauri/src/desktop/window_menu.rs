use super::*;

/// 默认主窗口标签
pub(crate) const DEFAULT_MAIN_WINDOW_LABEL: &str = "main";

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
pub(crate) struct MenuSyncItemPayload {
    id: String,
    enabled: bool,
    #[serde(default)]
    checked: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MenuSyncPayload {
    #[serde(default)]
    window_label: Option<String>,
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    selection_epoch: Option<u64>,
    #[serde(default)]
    items: Vec<MenuSyncItemPayload>,
}

pub(crate) fn shared_window_menu_contexts() -> &'static StdMutex<HashMap<String, WindowMenuContext>>
{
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

pub(crate) fn sync_tauri_menu_items_recursive(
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
pub(crate) fn apply_window_menu_state_to_app(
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
pub(crate) fn resolve_window_label_for_repo(repo_id: &str) -> Option<String> {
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
