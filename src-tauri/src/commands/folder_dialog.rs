//! 原生文件夹选择对话框 `action_dispatch` 子动作处理模块（复用冻结 `action_dispatch` 命令，零新增 IPC 命令）

use serde::Deserialize;

use crate::ipc::AppError;
use crate::platform::{FolderDialogOutcome, FolderDialogRequest};

/// `action_dispatch` 唤起系统原生文件夹选择器的动作前缀
pub(crate) const PICK_DIRECTORY_ACTION_PREFIX: &str = "dialog.pick_directory";

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PickDirectoryPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    default_path: Option<String>,
    #[serde(default)]
    can_create_directories: bool,
}

fn parse_pick_directory_request(trimmed_action_id: &str) -> Result<FolderDialogRequest, AppError> {
    if trimmed_action_id == PICK_DIRECTORY_ACTION_PREFIX {
        return Ok(FolderDialogRequest::default());
    }
    let Some(raw_json) = trimmed_action_id.strip_prefix("dialog.pick_directory:") else {
        return Err(AppError::invalid_input(
            "dialog.pick_directory 动作格式非法",
        ));
    };
    let parsed: PickDirectoryPayload = serde_json::from_str(raw_json).map_err(|err| {
        AppError::invalid_input(format!("dialog.pick_directory 参数 JSON 格式非法: {err}"))
    })?;
    Ok(FolderDialogRequest {
        title: parsed.title,
        prompt: parsed.prompt,
        default_path: parsed.default_path,
        can_create_directories: parsed.can_create_directories,
    })
}

fn outcome_to_json(outcome: FolderDialogOutcome) -> serde_json::Value {
    match outcome {
        FolderDialogOutcome::Selected(path) => serde_json::json!({
            "supported": true,
            "cancelled": false,
            "path": path,
        }),
        FolderDialogOutcome::Cancelled => serde_json::json!({
            "supported": true,
            "cancelled": true,
            "path": serde_json::Value::Null,
        }),
        FolderDialogOutcome::Unsupported => serde_json::json!({
            "supported": false,
            "cancelled": false,
            "path": serde_json::Value::Null,
        }),
    }
}

/// 处理 `dialog.pick_directory` / `dialog.pick_directory:<json>` 动作：
/// - 在无 GUI 宿主环境（如无头单测或 IPC 冒烟，`app` 为 `None`）安全返回 `{ supported: false }`，绝不弹出阻塞系统窗口；
/// - 在真实 Tauri 桌面环境中委托当前平台 `os_adapter::pick_folder_with_tauri_app` 打开原生目录选择器。
pub(crate) async fn handle_pick_directory_action(
    trimmed_action_id: &str,
    caller_window_label: Option<&str>,
    app: Option<&tauri::AppHandle>,
) -> Result<Option<serde_json::Value>, AppError> {
    let req = parse_pick_directory_request(trimmed_action_id)?;
    let Some(app_handle) = app else {
        return Ok(Some(outcome_to_json(FolderDialogOutcome::Unsupported)));
    };

    let outcome = crate::platform::os_adapter::pick_folder_with_tauri_app(
        app_handle,
        caller_window_label,
        req,
    )
    .await
    .map_err(|err| AppError::internal_error(format!("系统原生文件夹选择器调用失败: {err}")))?;
    Ok(Some(outcome_to_json(outcome)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AppErrorCode;

    #[test]
    fn pick_directory_action_headless_returns_unsupported_and_rejects_bad_json() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");

        let bare = rt
            .block_on(handle_pick_directory_action(
                "dialog.pick_directory",
                Some("main"),
                None,
            ))
            .expect("bare dialog.pick_directory should succeed in headless mode");
        assert_eq!(
            bare,
            Some(serde_json::json!({
                "supported": false,
                "cancelled": false,
                "path": null,
            }))
        );

        let with_opts = rt
            .block_on(handle_pick_directory_action(
                r#"dialog.pick_directory:{"title":"选择目录","prompt":"打开","canCreateDirectories":true}"#,
                Some("main"),
                None,
            ))
            .expect("json dialog.pick_directory should succeed in headless mode");
        assert_eq!(
            with_opts,
            Some(serde_json::json!({
                "supported": false,
                "cancelled": false,
                "path": null,
            }))
        );

        let bad = rt
            .block_on(handle_pick_directory_action(
                "dialog.pick_directory:{invalid-json",
                Some("main"),
                None,
            ))
            .expect_err("malformed json must fail with InvalidInput");
        assert_eq!(bad.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn outcome_to_json_serializes_all_three_states() {
        assert_eq!(
            outcome_to_json(FolderDialogOutcome::Selected("/tmp/repo".to_string())),
            serde_json::json!({
                "supported": true,
                "cancelled": false,
                "path": "/tmp/repo",
            })
        );
        assert_eq!(
            outcome_to_json(FolderDialogOutcome::Cancelled),
            serde_json::json!({
                "supported": true,
                "cancelled": true,
                "path": null,
            })
        );
        assert_eq!(
            outcome_to_json(FolderDialogOutcome::Unsupported),
            serde_json::json!({
                "supported": false,
                "cancelled": false,
                "path": null,
            })
        );
    }
}
