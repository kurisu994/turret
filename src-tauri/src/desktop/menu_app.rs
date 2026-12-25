use super::*;

pub(crate) fn build_tauri_submenu(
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
