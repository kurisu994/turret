use super::*;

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
    if trimmed == "window.bound_repo_snapshot" || trimmed.starts_with("window.bound_repo_snapshot:")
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

    // 0.5 系统原生文件夹选择对话框路径：`dialog.pick_directory` / `dialog.pick_directory:<json>`（复用冻结 action_dispatch）
    if trimmed == folder_dialog::PICK_DIRECTORY_ACTION_PREFIX
        || trimmed.starts_with("dialog.pick_directory:")
    {
        return folder_dialog::handle_pick_directory_action(trimmed, normalized_caller_label, app)
            .await;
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
                AppError::invalid_input("operation.exit 的 expectedStateVersion 必须为无符号整数")
            })?;
            let iv = parts[3].trim().parse::<u64>().map_err(|_| {
                AppError::invalid_input("operation.exit 的 expectedIndexVersion 必须为无符号整数")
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
        let _ =
            git::cli_writer::execute_operation_exit(&handle, exit_req, Some(&cancel_token)).await?;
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
            crate::handle_ai_secret_clear_with_keychain(ai::keychain::KeychainManager::shared())?;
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
            let target_repo = normalized_repo_id
                .ok_or_else(|| AppError::invalid_input("repo.close requires a non-empty repoId"))?;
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

/// 在指定 `AppState` 中异步非阻塞变更书签、分组文件夹与排序并原子持久化（P0-06 / P2-07）
pub async fn bookmarks_mutate_in_state(
    state: &crate::AppState,
    request: ipc::BookmarkMutationRequest,
) -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
    state.repo_manager.mutate_bookmarks_async(request).await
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
