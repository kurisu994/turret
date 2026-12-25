use super::*;
/// 严格解析并校验生产 AI 运行时配置、请求配置版本/端点身份绑定与密钥端点绑定硬护栏（P0-07 / R2-NEW-P0-01 / R2-NEW-P1-01）：
/// - 绝不回退默认第三方端点，绝不信任调用方伪造凭据标记；
/// - 要求请求携带正整数 `config_version` 与当前进程级 `active` 确认版本完全一致，且可选 `expected_base_url`/`expected_model` 与 `active` 一致；
/// - 通过非敏感元数据确认密钥已配置并强制校验端点绑定一致性（均 0 次调用底层 `get_secret()`），杜绝私有密钥外发默认端点。
pub(crate) fn resolve_production_ai_runtime_config(
    request: &ipc::AiGenerateCommitRequest,
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<AiRuntimeConfig, ipc::AppError> {
    let operation_id = Some(request.operation_id.as_str());
    let (configured_opt, active_version, confirmed_version) = {
        let state = lock_mutex(shared_ai_runtime_config_lock());
        (
            state.active.clone(),
            state.active_config_version,
            state.confirmed_config_version,
        )
    };

    let Some(mut config) = configured_opt else {
        let mut err = ipc::AppError::invalid_input(
            "AI commit message generation is not configured; configure provider baseUrl, model, and API key in Settings before generating",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_not_configured",
            "confirmedConfigVersion": confirmed_version,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    };

    // P0-07：强校验请求绑定的 config_version 必须为正整数且与当前进程级 active 版本完全一致
    let Some(req_config_version) = request.config_version.filter(|&v| v > 0) else {
        let mut err = ipc::AppError::invalid_input(
            "AI commit generation requires a positive configVersion matching the confirmed runtime configuration",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_config_version_required",
            "confirmedConfigVersion": confirmed_version,
            "activeConfigVersion": active_version,
            "requestedConfigVersion": request.config_version,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    };

    if active_version != Some(req_config_version) {
        return Err(ipc::AppError::stale_state(
            format!(
                "Stale AI configuration version for generation: requested configVersion={req_config_version}, active configVersion={active_version:?} (confirmed watermark={confirmed_version})"
            ),
            operation_id.map(ToString::to_string),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_config_version_mismatch",
            "requestedConfigVersion": req_config_version,
            "activeConfigVersion": active_version,
            "confirmedConfigVersion": confirmed_version,
        })));
    }

    config.client_config.keychain_account = FIXED_AI_KEYCHAIN_ACCOUNT.to_string();
    config.client_config.allow_insecure_remote_http = false;
    config.client_config.validate()?;
    if config.char_budget == 0 {
        let mut err = ipc::AppError::invalid_input("AI context char_budget must be greater than 0");
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    }

    // P0-07：若请求绑定了预期端点，规范化指纹必须与当前进程级 active 端点完全一致
    if let Some(ref raw_expected_url) = request.expected_base_url {
        let trimmed_expected = raw_expected_url.trim();
        if trimmed_expected.is_empty() {
            let mut err = ipc::AppError::invalid_input(
                "AI commit generation expectedBaseUrl must not be empty when specified",
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_endpoint_invalid",
                "confirmedConfigVersion": confirmed_version,
            }));
            err.operation_id = operation_id.map(ToString::to_string);
            return Err(err);
        }
        let expected_fp = crate::ai::client::normalize_endpoint_fingerprint(trimmed_expected)
            .map_err(|mut err| {
                err.operation_id = operation_id.map(ToString::to_string);
                attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
            })?;
        let active_fp =
            crate::ai::client::normalize_endpoint_fingerprint(&config.client_config.base_url)
                .map_err(|mut err| {
                    err.operation_id = operation_id.map(ToString::to_string);
                    attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
                })?;
        if expected_fp != active_fp {
            return Err(ipc::AppError::stale_state(
                "AI generation target endpoint does not match the active runtime configuration",
                operation_id.map(ToString::to_string),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_endpoint_mismatch",
                "expectedEndpointFingerprint": expected_fp,
                "activeEndpointFingerprint": active_fp,
                "confirmedConfigVersion": confirmed_version,
            })));
        }
    }

    // P0-07：若请求绑定了预期模型，必须与当前进程级 active 模型完全一致
    if let Some(ref raw_expected_model) = request.expected_model {
        let trimmed_expected_model = raw_expected_model.trim();
        if trimmed_expected_model.is_empty() {
            let mut err = ipc::AppError::invalid_input(
                "AI commit generation expectedModel must not be empty when specified",
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_model_invalid",
                "confirmedConfigVersion": confirmed_version,
            }));
            err.operation_id = operation_id.map(ToString::to_string);
            return Err(err);
        }
        if trimmed_expected_model != config.client_config.model.trim() {
            return Err(ipc::AppError::stale_state(
                "AI generation target model does not match the active runtime configuration",
                operation_id.map(ToString::to_string),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_config_model_mismatch",
                "expectedModel": trimmed_expected_model,
                "activeModel": config.client_config.model.trim(),
                "confirmedConfigVersion": confirmed_version,
            })));
        }
    }

    // R2-NEW-P1-01：先经非敏感元数据核对密钥已配置（0 次调用底层系统钥匙串 get_secret）
    let credentials_ready = keychain
        .has_secret_configured(FIXED_AI_KEYCHAIN_ACCOUNT)
        .map_err(|mut err| {
            err.operation_id = operation_id.map(ToString::to_string);
            attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
        })?;
    if !credentials_ready {
        let mut err = ipc::AppError::auth_failed(
            "AI API credentials are not configured; save a valid API key in Settings before generating",
            Some("category=NotFound".to_string()),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_credentials_not_configured",
            "category": "NotFound",
            "account": FIXED_AI_KEYCHAIN_ACCOUNT,
            "confirmedConfigVersion": confirmed_version,
            "activeConfigVersion": active_version,
        }));
        err.operation_id = operation_id.map(ToString::to_string);
        return Err(err);
    }

    // R2-NEW-P0-01：后端端点绑定硬护栏（0 次 get_secret）：
    // 强制要求存在有效且与当前生成目标端点一致的绑定；未绑定凭据返回 ai_endpoint_binding_missing，端点不匹配返回 ai_endpoint_binding_mismatch
    keychain
        .verify_endpoint_binding(
            FIXED_AI_KEYCHAIN_ACCOUNT,
            &config.client_config.base_url,
            false,
        )
        .map_err(|mut err| {
            err.operation_id = operation_id.map(ToString::to_string);
            attach_confirmed_config_version_to_error(err, confirmed_version, active_version)
        })?;

    Ok(config)
}

/// 原子注册 AI 生成会话（可选绑定仓库打开会话代次）或消费已先到达的提前取消标记（P0-05 & P1-16 & R1-P1-11）
pub(crate) fn register_ai_session_or_consume_pre_cancel_for_session(
    request_id: &str,
    repo_id: &str,
    session_generation: Option<u64>,
    window_label: Option<String>,
) -> Result<
    Option<(
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )>,
    ipc::AppError,
> {
    let key = request_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "AI commit generation requires a non-empty request_id",
        ));
    }

    let mut guard = lock_mutex(shared_ai_session_coordinator());
    let state = &mut *guard;
    if state.pre_cancelled_set.remove(key) {
        state.pre_cancelled_order.retain(|item| item != key);
        insert_bounded_id(
            &mut state.finished_order,
            &mut state.finished_set,
            key.to_string(),
        );
        return Ok(None);
    }
    if state.active.contains_key(key) {
        return Err(ipc::AppError::invalid_input(format!(
            "AI generation session '{key}' is already active"
        )));
    }

    let cancel_handle = crate::ai::client::AiCancelHandle::new();
    let context_cancel = crate::env_fix::CancellationToken::new();
    shared_ai_session_registry().register(key.to_string(), cancel_handle.clone())?;

    if state.finished_set.remove(key) {
        state.finished_order.retain(|item| item != key);
    }
    state.active.insert(
        key.to_string(),
        ActiveAiSession {
            repo_id: repo_id.to_string(),
            session_generation,
            window_label,
            cancel_handle: cancel_handle.clone(),
            context_cancel: context_cancel.clone(),
        },
    );
    Ok(Some((cancel_handle, context_cancel)))
}

/// 原子注册 AI 生成会话或消费已先到达的提前取消标记（兼容无会话代次调用）
#[allow(dead_code)]
pub(crate) fn register_ai_session_or_consume_pre_cancel(
    request_id: &str,
    repo_id: &str,
    window_label: Option<String>,
) -> Result<
    Option<(
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )>,
    ipc::AppError,
> {
    register_ai_session_or_consume_pre_cancel_for_session(request_id, repo_id, None, window_label)
}

pub(crate) fn finish_ai_session(request_id: &str) {
    let key = request_id.trim();
    let _ = shared_ai_session_registry().remove(key);
    let mut guard = lock_mutex(shared_ai_session_coordinator());
    let state = &mut *guard;
    state.active.remove(key);
    if !key.is_empty() {
        insert_bounded_id(
            &mut state.finished_order,
            &mut state.finished_set,
            key.to_string(),
        );
    }
}

/// 取消指定 `request_id` 的 AI 生成请求并返回精确取消状态（支持首帧前提前取消且绝不误报）
pub fn cancel_ai_generation_with_status(request_id: &str) -> Result<AiCancelStatus, ipc::AppError> {
    let key = request_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "AI cancellation requires a non-empty request_id",
        ));
    }

    let active_handles = {
        let mut guard = lock_mutex(shared_ai_session_coordinator());
        let state = &mut *guard;
        if let Some(session) = state.active.get(key) {
            Some((
                session.cancel_handle.clone(),
                session.context_cancel.clone(),
            ))
        } else if shared_ai_session_registry().cancel(key)
            || (key != request_id && shared_ai_session_registry().cancel(request_id))
        {
            return Ok(AiCancelStatus::CancelledActive);
        } else if state.finished_set.contains(key) {
            return Ok(AiCancelStatus::AlreadyFinished);
        } else {
            insert_bounded_id(
                &mut state.pre_cancelled_order,
                &mut state.pre_cancelled_set,
                key.to_string(),
            );
            return Ok(AiCancelStatus::RecordedPreCancel);
        }
    };

    if let Some((cancel_handle, context_cancel)) = active_handles {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(key);
        return Ok(AiCancelStatus::CancelledActive);
    }
    Ok(AiCancelStatus::AlreadyFinished)
}

/// 向底层确认取消活跃中的 AI 生成请求（10E P0-06）：
/// - 目标请求不存在（既不在活跃会话表也不在流式注册表）时返回 `StaleState` + `details.reason = "ai_request_not_found"`；
/// - 底层状态机已被完成/失败终态抢先占有时返回 `StaleState` + `details.reason = "ai_request_already_terminal"`；
/// - 仅在底层确已成功触发取消时返回 `Ok(())`。
pub fn cancel_active_ai_generation_confirmed(request_id: &str) -> Result<(), ipc::AppError> {
    let key = request_id.trim();
    if key.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "AI cancellation requires a non-empty request_id",
        ));
    }

    let active_handles = {
        let guard = lock_mutex(shared_ai_session_coordinator());
        guard.active.get(key).map(|session| {
            (
                session.cancel_handle.clone(),
                session.context_cancel.clone(),
            )
        })
    };

    if let Some((cancel_handle, context_cancel)) = active_handles {
        context_cancel.cancel();
        let cancel_won = cancel_handle.try_cancel();
        let _ = shared_ai_session_registry().cancel(key);
        if cancel_won {
            return Ok(());
        }
        return Err(ipc::AppError::stale_state(
            format!(
                "AI generation request '{key}' already reached terminal state and could not be cancelled"
            ),
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_request_already_terminal",
            "requestId": key,
        })));
    }

    let registry_outcome = shared_ai_session_registry().try_cancel(key).or_else(|| {
        if key != request_id {
            shared_ai_session_registry().try_cancel(request_id)
        } else {
            None
        }
    });
    match registry_outcome {
        Some(true) => return Ok(()),
        Some(false) => {
            return Err(ipc::AppError::stale_state(
                format!(
                    "AI generation request '{key}' already reached terminal state and could not be cancelled"
                ),
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ai_request_already_terminal",
                "requestId": key,
            })));
        }
        None => {}
    }

    Err(ipc::AppError::stale_state(
        format!("AI generation request '{key}' is not active or was not found"),
        None,
        None,
        None,
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "ai_request_not_found",
        "requestId": key,
    })))
}

/// 仅取消指定 `(repo_id, session_generation)` 绑定的在途 AI 生成请求（R1-P1-11：防旧会话延迟回收误杀新会话）
pub fn cancel_ai_generations_for_repo_session(repo_id: &str, session_generation: u64) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || session_generation == 0 {
        return 0;
    }
    let targets: Vec<(
        String,
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )> = {
        let state = lock_mutex(shared_ai_session_coordinator());
        state
            .active
            .iter()
            .filter(|(_, session)| {
                session.repo_id == trimmed && session.session_generation == Some(session_generation)
            })
            .map(|(req_id, session)| {
                (
                    req_id.clone(),
                    session.cancel_handle.clone(),
                    session.context_cancel.clone(),
                )
            })
            .collect()
    };
    let count = targets.len();
    for (req_id, cancel_handle, context_cancel) in targets {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(&req_id);
    }
    count
}

/// 取消并清理指定仓库下所有在途 AI 生成请求（P1-16：关仓与跨仓切换防泄露）
pub fn cancel_ai_generations_for_repo(repo_id: &str) -> usize {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let targets: Vec<(
        String,
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )> = {
        let state = lock_mutex(shared_ai_session_coordinator());
        state
            .active
            .iter()
            .filter(|(_, session)| session.repo_id == trimmed)
            .map(|(req_id, session)| {
                (
                    req_id.clone(),
                    session.cancel_handle.clone(),
                    session.context_cancel.clone(),
                )
            })
            .collect()
    };
    let count = targets.len();
    for (req_id, cancel_handle, context_cancel) in targets {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(&req_id);
    }
    count
}

/// 取消指定窗口关联的所有在途 AI 生成请求（窗口关闭/销毁自动回收）
pub fn cancel_ai_generations_for_window(window_label: &str) -> usize {
    let trimmed = window_label.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let targets: Vec<(
        String,
        crate::ai::client::AiCancelHandle,
        crate::env_fix::CancellationToken,
    )> = {
        let state = lock_mutex(shared_ai_session_coordinator());
        state
            .active
            .iter()
            .filter(|(_, session)| session.window_label.as_deref() == Some(trimmed))
            .map(|(req_id, session)| {
                (
                    req_id.clone(),
                    session.cancel_handle.clone(),
                    session.context_cancel.clone(),
                )
            })
            .collect()
    };
    let count = targets.len();
    for (req_id, cancel_handle, context_cancel) in targets {
        context_cancel.cancel();
        cancel_handle.cancel();
        let _ = shared_ai_session_registry().cancel(&req_id);
    }
    count
}

/// 返回当前活跃在途的 AI 生成会话数量（供集成测试核验清理完备性）
pub fn active_ai_generation_count() -> usize {
    lock_mutex(shared_ai_session_coordinator()).active.len()
}

/// 返回当前有界提前取消表中的 AI 请求条目数量
pub fn pre_cancelled_ai_request_count() -> usize {
    lock_mutex(shared_ai_session_coordinator())
        .pre_cancelled_set
        .len()
}
