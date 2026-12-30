use super::*;

/// 按隔离 `app_data_dir` 缓存并复用的冒烟测试 `AppState` 注册表（有界 FIFO 上限）
pub(crate) const MAX_ISOLATED_SMOKE_STATES: usize = 64;

#[derive(Default)]
pub(crate) struct IsolatedSmokeStateCache {
    order: VecDeque<PathBuf>,
    states: HashMap<PathBuf, AppState>,
}

pub(crate) fn shared_isolated_smoke_states() -> &'static StdMutex<IsolatedSmokeStateCache> {
    static CACHE: OnceLock<StdMutex<IsolatedSmokeStateCache>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(IsolatedSmokeStateCache::default()))
}

pub(crate) fn smoke_state_cache_key(dir: &std::path::Path) -> PathBuf {
    normalize_path_lexical_and_canonical(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// 获取或创建绑定指定隔离 `app_data_dir` 的 `AppState`（P0-06：保证同一目录内全部冒烟命令复用同一隔离实例）
pub(crate) fn resolve_or_create_smoke_app_state(app_data_dir: &std::path::Path) -> AppState {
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
        "repo_open_in_editor" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::OpenInEditorRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_open_in_editor_in_state(state, args.request)).await?)
        }
        "repo_apply_hunk" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::ApplyHunkRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_apply_hunk_in_state(state, args.request)).await?)
        }
        "repo_prepare_discard_files" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::PrepareDiscardFilesRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_prepare_discard_files_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_discard_files" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::DiscardFilesRequest,
            }
            let args: Args = parse_args(payload)?;
            // P0-07 / P1-N01：严格遵守冻结的 `AppState::resolve_trash_target()` 解析，禁止旁路重新构造覆盖目标
            to_json(Box::pin(commands::repo_discard_files_in_state(state, args.request)).await?)
        }
        "repo_append_gitignore" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::AppendGitignoreRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_append_gitignore_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        unknown => Err(AppError::not_implemented(unknown, "unregistered")),
    }
}
