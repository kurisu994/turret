//! Linux 宿主目录选择器适配器（无受控 GUI 依赖时安全返回 Unsupported，由前端优雅回退路径输入）

use super::super::folder_dialog::{FolderDialogOutcome, FolderDialogRequest};

/// Linux 端当前不调用不受控外部脚本，统一返回 Unsupported 交由前端回退路径输入条
pub(crate) async fn pick_folder_with_tauri_app(
    _app: &tauri::AppHandle,
    _caller_window_label: Option<&str>,
    _req: FolderDialogRequest,
) -> Result<FolderDialogOutcome, String> {
    Ok(FolderDialogOutcome::Unsupported)
}
