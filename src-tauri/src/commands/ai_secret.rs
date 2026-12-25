use super::*;
/// 通过指定 `KeychainManager` 执行 `ai.secret.set:<json>` 写入系统凭据与规范化端点绑定元数据（固定 `KEYCHAIN_SERVICE` 与 `"default"` 账户，错误零明文）：
/// - 若请求携带合法 `baseUrl` 则优先校验并绑定其规范化端点指纹；
/// - 否则若进程已存在确认的 `active` 配置则绑定该 `active.base_url`；
/// - 两者均缺失时绝不盲目绑定默认端点（`https://api.openai.com/v1`）。
pub fn handle_ai_secret_set_with_keychain(
    raw_json: &str,
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<(), ipc::AppError> {
    let payload_str = raw_json.trim();
    if payload_str.is_empty() {
        return Err(ipc::AppError::invalid_input(
            "ai.secret.set requires a non-empty JSON payload",
        ));
    }
    let parsed: AiSecretSetPayload = serde_json::from_str(payload_str).map_err(|_| {
        // 严禁把原始 JSON 解析错误或输入片段暴露在诊断消息中，防止泄露明文密钥
        ipc::AppError::invalid_input(
            "Invalid ai.secret.set JSON payload: expected {\"apiKey\":\"...\"}",
        )
    })?;

    let target_base_url: Option<String> = match parsed.base_url.as_deref() {
        Some(raw_url) => {
            let trimmed_url = raw_url.trim();
            if trimmed_url.is_empty() {
                return Err(ipc::AppError::invalid_input(
                    "ai.secret.set baseUrl must not be empty when specified",
                ));
            }
            let _ = crate::ai::client::normalize_endpoint_fingerprint(trimmed_url)?;
            Some(trimmed_url.to_string())
        }
        None => get_configured_ai_runtime_config().map(|cfg| cfg.client_config.base_url),
    };

    let secret = crate::ai::keychain::SecretString::new(parsed.api_key);
    match target_base_url {
        Some(ref base_url) => {
            let _ =
                keychain.set_api_key_for_endpoint(FIXED_AI_KEYCHAIN_ACCOUNT, secret, base_url)?;
            Ok(())
        }
        None => {
            keychain.set_api_key_with_endpoint_fingerprint(FIXED_AI_KEYCHAIN_ACCOUNT, secret, None)
        }
    }
}

/// 通过指定 `KeychainManager` 执行 `ai.secret.clear` 清除固定 `"default"` 账户凭据并令缓存失效（幂等）
pub fn handle_ai_secret_clear_with_keychain(
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<(), ipc::AppError> {
    keychain.clear_api_key(FIXED_AI_KEYCHAIN_ACCOUNT)?;
    keychain.invalidate_cache(Some(FIXED_AI_KEYCHAIN_ACCOUNT));
    Ok(())
}

/// 通过指定 `KeychainManager` 执行 `ai.secret.status` 查询固定 `"default"` 账户非敏感元数据状态（R2-NEW-P0-01 / R2-NEW-P1-01 / P0-07）：
/// - 严格走 `keychain.secret_metadata` 非敏感元数据查询，启动与打开设置页 0 次调用底层系统钥匙串 `get_secret()`；
/// - 已配置与未配置均返回明确包含布尔 `configured`、单调水位 `confirmedConfigVersion`、活跃配置版本 `activeConfigVersion`、
///   绑定端点指纹及 `endpointBindingRequired` 指示的对象；
/// - 仅在元数据存储读取异常时返回 `Err(AppError)` 并附带 `details.confirmedConfigVersion` 与 `details.activeConfigVersion`。
pub fn handle_ai_secret_status_with_keychain(
    keychain: &crate::ai::keychain::KeychainManager,
) -> Result<serde_json::Value, ipc::AppError> {
    let (confirmed_version, active_version) = get_ai_config_watermarks();
    match keychain.secret_metadata(FIXED_AI_KEYCHAIN_ACCOUNT) {
        Ok(meta) => {
            let has_bound_endpoint = meta.bound_endpoint_fingerprint.is_some();
            let endpoint_binding_required = meta.configured && !has_bound_endpoint;
            Ok(serde_json::json!({
                "configured": meta.configured,
                "confirmedConfigVersion": confirmed_version,
                "activeConfigVersion": active_version,
                "boundEndpointFingerprint": meta.bound_endpoint_fingerprint,
                "hasBoundEndpoint": has_bound_endpoint,
                "endpointBindingRequired": endpoint_binding_required,
                "details": {
                    "account": FIXED_AI_KEYCHAIN_ACCOUNT,
                    "confirmedConfigVersion": confirmed_version,
                    "activeConfigVersion": active_version,
                    "boundEndpointFingerprint": meta.bound_endpoint_fingerprint,
                    "hasBoundEndpoint": has_bound_endpoint,
                    "endpointBindingRequired": endpoint_binding_required,
                },
            }))
        }
        Err(err) => Err(attach_confirmed_config_version_to_error(
            err,
            confirmed_version,
            active_version,
        )),
    }
}

/// 按单调 `configVersion` 与可选 CAS 基线 `expectedBaseConfigVersion` 同步生产 AI 运行时配置并返回权威水位（10E P0-04 / 10I P0-07）：
/// - 强制固定 `keychain_account = "default"`、`allow_insecure_remote_http = false`，忽略调用方绕过字段；
/// - 严格要求正整数 `configVersion >= 1` 且严格大于当前水位（若携带 `expectedBaseConfigVersion` 则额外要求等于当前水位）；
/// - 所有 JSON 解析、版本/CAS 校验与 URL/模型/预算校验均在修改 `active` 之前完成，畸形或校验失败载荷绝不清空或篡改已有 `active`。
pub fn sync_ai_runtime_config_json_with_status(
    raw_json: &str,
) -> Result<serde_json::Value, ipc::AppError> {
    let payload_str = raw_json.trim();
    let mut state = lock_mutex(shared_ai_runtime_config_lock());
    let cur_watermark = state.confirmed_config_version;
    let cur_active_version = state.active_config_version;

    if payload_str.is_empty() {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(
                "ai.config.sync requires a non-empty JSON configuration payload",
            ),
            cur_watermark,
            cur_active_version,
        ));
    }

    let raw_value: serde_json::Value = serde_json::from_str(payload_str).map_err(|err| {
        attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(format!(
                "Invalid ai.config.sync JSON payload: {}",
                ipc::sanitize_diagnostic(&err.to_string())
            )),
            cur_watermark,
            cur_active_version,
        )
    })?;

    let Some(obj) = raw_value.as_object() else {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(
                "Invalid ai.config.sync JSON payload: expected JSON object",
            ),
            cur_watermark,
            cur_active_version,
        ));
    };

    let expected_base_version = parse_optional_expected_base_config_version(
        obj,
        "ai.config.sync",
        cur_watermark,
        cur_active_version,
    )?;

    let incoming_version: u64 = match obj.get("configVersion") {
        None | Some(serde_json::Value::Null) => {
            if cur_watermark > 0 {
                let conflict_kind =
                    if expected_base_version.is_some_and(|base| base != cur_watermark) {
                        "base_version_mismatch"
                    } else {
                        "version_not_greater_than_watermark"
                    };
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝缺少有效 configVersion 的 AI 配置同步：当前已确认版本为 {cur_watermark}"
                    ),
                    conflict_kind,
                    cur_watermark,
                    cur_active_version,
                    serde_json::Value::Null,
                    expected_base_version,
                ));
            }
            return Err(attach_confirmed_config_version_to_error(
                ipc::AppError::invalid_input(
                    "ai.config.sync requires a positive integer configVersion (>= 1)",
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "invalid_config_version",
                })),
                0,
                cur_active_version,
            ));
        }
        Some(ver_val) => {
            let Some(ver) = ver_val.as_u64() else {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(
                        "ai.config.sync configVersion must be a positive integer (>= 1)",
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                ));
            };
            if ver == 0 {
                if cur_watermark > 0 {
                    let conflict_kind =
                        if expected_base_version.is_some_and(|base| base != cur_watermark) {
                            "base_version_mismatch"
                        } else {
                            "version_not_greater_than_watermark"
                        };
                    return Err(build_stale_ai_config_error(
                        format!(
                            "拒绝过期 AI 配置同步：收到 configVersion=0，当前已确认版本为 {cur_watermark}"
                        ),
                        conflict_kind,
                        cur_watermark,
                        cur_active_version,
                        serde_json::json!(0),
                        expected_base_version,
                    ));
                }
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(
                        "ai.config.sync configVersion must be a positive integer (>= 1)",
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    0,
                    cur_active_version,
                ));
            }
            if let Some(expected_base) = expected_base_version.filter(|&b| b != cur_watermark) {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝基线过期的 AI 配置同步：期望基线版本为 {expected_base}，当前已确认版本水位为 {cur_watermark}"
                    ),
                    "base_version_mismatch",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    Some(expected_base),
                ));
            }
            if ver <= cur_watermark {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝过期 AI 配置同步：收到 configVersion={ver}，当前已确认版本为 {cur_watermark}"
                    ),
                    "version_not_greater_than_watermark",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    expected_base_version,
                ));
            }
            ver
        }
    };

    let parsed: AiConfigSyncPayload = serde_json::from_value(raw_value).map_err(|err| {
        attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input(format!(
                "Invalid ai.config.sync JSON payload: {}",
                ipc::sanitize_diagnostic(&err.to_string())
            )),
            cur_watermark,
            cur_active_version,
        )
    })?;
    if parsed.base_url.trim().is_empty() {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input("ai.config.sync requires a non-empty baseUrl"),
            cur_watermark,
            cur_active_version,
        ));
    }
    if parsed.model.trim().is_empty() {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input("ai.config.sync requires a non-empty model"),
            cur_watermark,
            cur_active_version,
        ));
    }

    let defaults = AiRuntimeConfig::default();
    let runtime_cfg = AiRuntimeConfig {
        client_config: crate::ai::client::AiClientConfig {
            base_url: parsed.base_url.trim().to_string(),
            model: parsed.model.trim().to_string(),
            system_prompt: parsed
                .system_prompt
                .unwrap_or(defaults.client_config.system_prompt),
            connect_timeout_ms: parsed
                .connect_timeout_ms
                .unwrap_or(defaults.client_config.connect_timeout_ms),
            idle_timeout_ms: parsed
                .idle_timeout_ms
                .unwrap_or(defaults.client_config.idle_timeout_ms),
            keychain_account: FIXED_AI_KEYCHAIN_ACCOUNT.to_string(),
            allow_insecure_remote_http: false,
        },
        char_budget: parsed.char_budget.unwrap_or(defaults.char_budget),
        include_recent_titles: parsed
            .include_recent_titles
            .unwrap_or(defaults.include_recent_titles),
        recent_title_limit: parsed
            .recent_title_limit
            .unwrap_or(defaults.recent_title_limit),
    };
    runtime_cfg.client_config.validate().map_err(|err| {
        attach_confirmed_config_version_to_error(err, cur_watermark, cur_active_version)
    })?;
    if runtime_cfg.char_budget == 0 {
        return Err(attach_confirmed_config_version_to_error(
            ipc::AppError::invalid_input("AI context char_budget must be greater than 0"),
            cur_watermark,
            cur_active_version,
        ));
    }

    // 仅在全部 JSON 解析、版本/CAS 校验与 URL/模型/预算校验全部通过后原子更新活跃配置与单调水位
    state.active = Some(runtime_cfg);
    state.active_config_version = Some(incoming_version);
    state.confirmed_config_version = incoming_version;
    Ok(build_ai_config_watermark_response(
        incoming_version,
        Some(incoming_version),
    ))
}

/// 按单调 `configVersion` 同步生产 AI 运行时配置（保留无返回值签名供既有调用方复用）
pub fn sync_ai_runtime_config_json(raw_json: &str) -> Result<(), ipc::AppError> {
    sync_ai_runtime_config_json_with_status(raw_json).map(|_| ())
}
