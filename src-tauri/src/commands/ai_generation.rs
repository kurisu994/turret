use super::*;

/// RAII 守卫：确保单次 AI 流式生成离开作用域（完成、失败、取消或 drop）时必定清理双表并记入终态
pub(crate) struct AiSessionRegistryGuard {
    request_id: String,
}

impl Drop for AiSessionRegistryGuard {
    fn drop(&mut self) {
        crate::finish_ai_session(&self.request_id);
    }
}

/// RAII 守卫：确保真实仓库写操作离开作用域（成功、失败、取消或 panic）时必定从活跃表清理
pub(crate) struct ActiveOperationGuard {
    pub(super) operation_id: String,
    pub(super) registered: bool,
}

impl Drop for ActiveOperationGuard {
    fn drop(&mut self) {
        if self.registered {
            crate::finish_active_operation(&self.operation_id);
        }
    }
}

/// 校验 AI Commit Message 生成请求基础参数
pub(crate) fn validate_ai_request_basics(
    request: &AiGenerateCommitRequest,
) -> Result<(), AppError> {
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
pub(crate) async fn verify_live_ai_generation_state(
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

    // 实时纯只读探测磁盘 HEAD 状态（透传仓库隔离环境变量），防止外部 `git reset --soft` / `update-ref` 移动 HEAD 但 index_version 未变
    let wt_root = handle.worktree_root().to_path_buf();
    let env_state = handle.env_state().clone();
    let extra_envs = handle.git_env_overrides();
    let probe = tokio::task::spawn_blocking(move || {
        git::state::probe_repo_state_with_env_and_overrides(&wt_root, &env_state, &extra_envs)
    })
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
        } else if request.commit_mode == AiCommitMode::Normal && probe.head_kind != HeadKind::Unborn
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
    let session_gen = handle.session_generation();
    let snapshot = handle.latest_snapshot();
    let fixed = handle.latest_fixed_index_snapshot();

    // 1. P0-05：先在注册生成句柄前原子检查提前取消表；命中立即发唯一 Cancelled 帧并零上下文/零 HTTP 返回
    let Some((cancel_handle, context_cancel)) =
        crate::register_ai_session_or_consume_pre_cancel_for_session(
            &request.request_id,
            &request.repo_id,
            Some(session_gen),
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
            let err = err
                .with_latest_versions(Some(snapshot.state_version), Some(snapshot.index_version));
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

/// 生产 AI 生成入口核心（P0-04 / P0-07 / P1-06 / R2-NEW-P0-01：强制校验显式配置、请求版本/端点绑定、凭据非敏感元数据就绪与端点绑定硬护栏，绑定来源窗口标签支持关窗自动回收）
pub async fn ai_generate_commit_message_production_with_keychain_and_window<F>(
    request: AiGenerateCommitRequest,
    keychain: &ai::keychain::KeychainManager,
    window_label: Option<String>,
    on_frame: F,
) -> Result<ai::client::AiGenerationResult, AppError>
where
    F: FnMut(IpcStreamFrame) -> Result<(), String> + Send,
{
    validate_ai_request_basics(&request)?;
    // 先核对仓库已注册，保持未注册 repo_id 返回 InvalidInput 的既有契约
    let _handle = crate::repo_manager::RepoManager::shared().get_handle(&request.repo_id)?;
    let runtime_cfg = crate::resolve_production_ai_runtime_config(&request, keychain)?;
    let context_options = ai::context::AiContextOptions {
        commit_mode: request.commit_mode,
        char_budget: runtime_cfg.char_budget,
        include_recent_titles: runtime_cfg.include_recent_titles,
        recent_title_limit: runtime_cfg.recent_title_limit,
    };
    let normalized_window_label = window_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(ToString::to_string);
    ai_generate_commit_message_with_fallible_sink(
        request,
        &runtime_cfg.client_config,
        context_options,
        keychain,
        normalized_window_label,
        on_frame,
    )
    .await
}

/// 生产 AI 生成入口核心（P0-04：强制校验显式配置与凭据就绪，绝不静默回退默认第三方端点；保留三参数签名供集成测试复用）
pub async fn ai_generate_commit_message_production_with_keychain<F>(
    request: AiGenerateCommitRequest,
    keychain: &ai::keychain::KeychainManager,
    on_frame: F,
) -> Result<ai::client::AiGenerationResult, AppError>
where
    F: FnMut(IpcStreamFrame) -> Result<(), String> + Send,
{
    ai_generate_commit_message_production_with_keychain_and_window(
        request, keychain, None, on_frame,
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
