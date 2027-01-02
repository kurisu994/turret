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

/// 非 GUI 双向 IPC 冒烟分发入口（P0-06 / W3A-R2-P1-15）：
/// - 提供 `app_data_dir` 时构造并复用同一隔离 `AppState`，绝不混用 `AppState::shared()`；
/// - 处于 D0 隔离环境变量模式且未传 `app_data_dir` 时，自动回落到已初始化的隔离运行时目录，绝不静默落回真实应用数据目录。
pub async fn dispatch_ipc_smoke(
    command: &str,
    payload: serde_json::Value,
    app_data_dir: Option<PathBuf>,
) -> Result<serde_json::Value, ipc::AppError> {
    let effective_dir = match app_data_dir {
        Some(dir) => Some(dir),
        None if is_isolated_data_dir_env_set() => {
            get_initialized_isolated_runtime()?.map(|iso| iso.app_data_dir.clone())
        }
        None => None,
    };
    let state = match effective_dir.as_deref() {
        Some(dir) => resolve_or_create_smoke_app_state(dir),
        None => AppState::shared(),
    };
    dispatch_ipc_smoke_in_state(&state, command, payload, effective_dir).await
}

/// 校验冒烟入参 `app_data_dir` 与 `AppState` 已绑定目录的一致性（W3A-R3-P1-12）：
/// 当二者同时存在但规范路径不一致时按 fail-closed 返回 `InvalidInput`，防止混用跨目录状态与诱饵目录。
pub(super) fn resolve_consistent_smoke_data_dir(
    state: &AppState,
    app_data_dir: Option<PathBuf>,
) -> Result<Option<PathBuf>, ipc::AppError> {
    let configured = state.repo_manager.configured_data_dir();
    match (app_data_dir, configured) {
        (Some(arg_dir), Some(cfg_dir)) => {
            if arg_dir == cfg_dir {
                return Ok(Some(arg_dir));
            }
            let arg_canon = normalize_path_lexical_and_canonical(&arg_dir).map_err(|err| {
                ipc::AppError::invalid_input(format!(
                    "冒烟请求传入的 app_data_dir ('{}') 与 AppState 绑定目录 ('{}') 无法规范对齐: {}",
                    arg_dir.display(),
                    cfg_dir.display(),
                    err.message
                ))
            })?;
            let cfg_canon = normalize_path_lexical_and_canonical(&cfg_dir).map_err(|err| {
                ipc::AppError::invalid_input(format!(
                    "AppState 绑定应用数据目录 ('{}') 无法与冒烟入参 ('{}') 规范对齐: {}",
                    cfg_dir.display(),
                    arg_dir.display(),
                    err.message
                ))
            })?;
            if arg_canon != cfg_canon {
                return Err(ipc::AppError::invalid_input(format!(
                    "冒烟请求传入的 app_data_dir ('{}') 与 AppState 已绑定应用数据目录 ('{}') 不一致，已按 fail-closed 拒绝执行",
                    arg_canon.display(),
                    cfg_canon.display()
                )));
            }
            Ok(Some(arg_dir))
        }
        (Some(arg_dir), None) => Ok(Some(arg_dir)),
        (None, Some(cfg_dir)) => Ok(Some(cfg_dir)),
        (None, None) => Ok(None),
    }
}

fn parse_args<T: serde::de::DeserializeOwned>(
    payload: serde_json::Value,
) -> Result<T, ipc::AppError> {
    serde_json::from_value(payload)
        .map_err(|err| ipc::AppError::serialization_error(format!("Invalid IPC payload: {err}")))
}

fn to_json<T: serde::Serialize>(val: T) -> Result<serde_json::Value, ipc::AppError> {
    serde_json::to_value(val)
        .map_err(|err| ipc::AppError::serialization_error(format!("Failed to serialize IPC: {err}")))
}

/// 严格校验流式命令 `onEvent` 通道参数：必须存在且为非空无控制字符字符串或非空对象通道标识
fn validate_smoke_on_event_payload(
    command: &str,
    payload: &serde_json::Value,
) -> Result<(), ipc::AppError> {
    let Some(obj) = payload.as_object() else {
        return Err(ipc::AppError::invalid_input(format!(
            "{command} 参数载体必须为 JSON 对象"
        )));
    };
    let Some(on_event) = obj.get("onEvent") else {
        return Err(ipc::AppError::invalid_input(format!(
            "{command} 缺少必填流式通道参数 onEvent"
        )));
    };
    match on_event {
        serde_json::Value::String(raw) => {
            if raw.trim().is_empty() || raw.chars().any(char::is_control) {
                return Err(ipc::AppError::invalid_input(format!(
                    "{command} 的 onEvent 字符串通道标识不能为空、纯空白或包含控制字符"
                )));
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return Err(ipc::AppError::invalid_input(format!(
                    "{command} 的 onEvent 对象通道标识不能为空对象"
                )));
            }
            for key in ["id", "channelId"] {
                if let Some(val) = map.get(key) {
                    match val {
                        serde_json::Value::Null => {
                            return Err(ipc::AppError::invalid_input(format!(
                                "{command} 的 onEvent.{key} 不能为 null"
                            )));
                        }
                        serde_json::Value::String(s)
                            if s.trim().is_empty() || s.chars().any(char::is_control) =>
                        {
                            return Err(ipc::AppError::invalid_input(format!(
                                "{command} 的 onEvent.{key} 不能为空、纯空白或包含控制字符"
                            )));
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        }
        _ => Err(ipc::AppError::invalid_input(format!(
            "{command} 的 onEvent 必须为非空字符串通道标识或非空对象通道标识"
        ))),
    }
}

/// 在显式注入的 `AppState` 上执行非 GUI 双向 IPC 冒烟分发（所有命令与书签均走同一状态实例与异步入口）
///
/// 通过堆装箱避免 66 命令大型状态机在调试构建测试线程上触发栈溢出。
pub async fn dispatch_ipc_smoke_in_state(
    state: &AppState,
    command: &str,
    payload: serde_json::Value,
    app_data_dir: Option<PathBuf>,
) -> Result<serde_json::Value, ipc::AppError> {
    Box::pin(dispatch_ipc_smoke_in_state_inner(
        state,
        command,
        payload,
        app_data_dir,
    ))
    .await
}

async fn dispatch_ipc_smoke_in_state_inner(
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

    let effective_data_dir = resolve_consistent_smoke_data_dir(state, app_data_dir)?;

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

    match command {
        "ping" => {
            let args: PingArgs = parse_args(payload)?;
            to_json(ping(args.request)?)
        }
        "app_bootstrap" => {
            let dir_result = effective_data_dir.ok_or_else(|| {
                "Application data directory is unavailable in smoke context".to_string()
            });
            #[cfg(test)]
            if let Ok(ref dir) = dir_result {
                state.record_test_data_dir_access("app_bootstrap", dir, false);
            }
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
            super::layout_io::layout_save_in_state_with_dir(state, &dir, args.layout)?;
            Ok(serde_json::Value::Null)
        }
        "layout_load" => {
            let args: LayoutLoadArgs = parse_args(payload)?;
            let dir = effective_data_dir.ok_or_else(|| {
                AppError::io_error("Application data directory is unavailable in smoke context")
            })?;
            let loaded = super::layout_io::layout_load_in_state_with_dir(
                state,
                &dir,
                args.repo_id,
                args.window_kind,
            )?;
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
        "repo_list_stashes" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::StashListRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_list_stashes_in_state(state, args.request)).await?)
        }
        "repo_get_stash_detail" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::StashDetailRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_get_stash_detail_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_stash_save" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::StashSaveRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_stash_save_in_state(state, args.request)).await?)
        }
        "repo_stash_apply" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::StashApplyRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_stash_apply_in_state(state, args.request)).await?)
        }
        "repo_stash_pop" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::StashPopRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_stash_pop_in_state(state, args.request)).await?)
        }
        "repo_stash_drop" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::StashDropRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_stash_drop_in_state(state, args.request)).await?)
        }
        "repo_revert_commit" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RevertCommitRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_revert_commit_in_state(state, args.request)).await?)
        }
        "repo_revert_continue" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RevertContinueRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_revert_continue_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_revert_abort" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RevertAbortRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_revert_abort_in_state(state, args.request)).await?)
        }
        "repo_reset_commit" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::ResetCommitRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_reset_commit_in_state(state, args.request)).await?)
        }
        "repo_force_push_with_lease" => {
            validate_smoke_on_event_payload("repo_force_push_with_lease", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::ForcePushWithLeaseRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_force_push_with_lease_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(
                Box::pin(commands::repo_force_push_with_lease_in_state(
                    state,
                    args.request,
                    channel,
                ))
                .await?,
            )
        }
        "repo_list_remotes"
        | "repo_remote_add"
        | "repo_remote_set_url"
        | "repo_remote_rename"
        | "repo_remote_delete"
        | "repo_remote_prune"
        | "repo_list_tags"
        | "repo_tag_create"
        | "repo_tag_delete_local"
        | "repo_tag_push"
        | "repo_prepare_tag_delete_remote"
        | "repo_tag_delete_remote" => {
            Box::pin(dispatch_ipc_smoke_wave4a_in_state(state, command, payload)).await
        }
        "repo_get_undo_state" | "repo_preview_undo" | "repo_execute_undo" => {
            Box::pin(dispatch_ipc_smoke_m2_wave1a_in_state(state, command, payload)).await
        }
        unknown => Err(AppError::not_implemented(unknown, "unregistered")),
    }
}

/// Milestone 2 Wave 1A（仓库级本地撤销栈）3 个命令的独立冒烟分发子路由
async fn dispatch_ipc_smoke_m2_wave1a_in_state(
    state: &AppState,
    command: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, ipc::AppError> {
    use crate::ipc::AppError;
    match command {
        "repo_get_undo_state" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::UndoStateRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_get_undo_state_in_state(state, args.request)).await?)
        }
        "repo_preview_undo" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::UndoPreviewRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_preview_undo_in_state(state, args.request)).await?)
        }
        "repo_execute_undo" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::ExecuteUndoRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_execute_undo_in_state(state, args.request)).await?)
        }
        unknown => Err(AppError::not_implemented(unknown, "unregistered")),
    }
}

/// Wave 4A（Remotes & Tags）12 个命令的独立冒烟分发子路由（避免单函数栈帧在 debug 模式下膨胀）
async fn dispatch_ipc_smoke_wave4a_in_state(
    state: &AppState,
    command: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, ipc::AppError> {
    use crate::ipc::AppError;
    match command {
        "repo_list_remotes" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RemoteListRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_list_remotes_in_state(state, args.request)).await?)
        }
        "repo_remote_add" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RemoteAddRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_remote_add_in_state(state, args.request)).await?)
        }
        "repo_remote_set_url" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RemoteSetUrlRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_remote_set_url_in_state(state, args.request)).await?)
        }
        "repo_remote_rename" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RemoteRenameRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_remote_rename_in_state(state, args.request)).await?)
        }
        "repo_remote_delete" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RemoteDeleteRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_remote_delete_in_state(state, args.request)).await?)
        }
        "repo_remote_prune" => {
            validate_smoke_on_event_payload("repo_remote_prune", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::RemotePruneRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_remote_prune_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(
                Box::pin(commands::repo_remote_prune_in_state(
                    state,
                    args.request,
                    channel,
                ))
                .await?,
            )
        }
        "repo_list_tags" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::TagListRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_list_tags_in_state(state, args.request)).await?)
        }
        "repo_tag_create" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::TagCreateRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(Box::pin(commands::repo_tag_create_in_state(state, args.request)).await?)
        }
        "repo_tag_delete_local" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::TagDeleteLocalRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_tag_delete_local_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_tag_push" => {
            validate_smoke_on_event_payload("repo_tag_push", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::TagPushRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_tag_push_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(
                Box::pin(commands::repo_tag_push_in_state(
                    state,
                    args.request,
                    channel,
                ))
                .await?,
            )
        }
        "repo_prepare_tag_delete_remote" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::PrepareTagDeleteRemoteRequest,
            }
            let args: Args = parse_args(payload)?;
            to_json(
                Box::pin(commands::repo_prepare_tag_delete_remote_in_state(
                    state,
                    args.request,
                ))
                .await?,
            )
        }
        "repo_tag_delete_remote" => {
            validate_smoke_on_event_payload("repo_tag_delete_remote", &payload)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                request: ipc::TagDeleteRemoteRequest,
                on_event: serde_json::Value,
            }
            let args: Args = parse_args(payload)?;
            let _ = args.on_event;
            ipc::validate_tag_delete_remote_request(&args.request)?;
            let channel = tauri::ipc::Channel::new(|_| Ok(()));
            to_json(
                Box::pin(commands::repo_tag_delete_remote_in_state(
                    state,
                    args.request,
                    channel,
                ))
                .await?,
            )
        }
        unknown => Err(AppError::not_implemented(unknown, "unregistered")),
    }
}
