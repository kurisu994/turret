use super::*;

/// 获取进程级全局共享 AI 流式会话取消注册表
pub fn shared_ai_session_registry() -> &'static crate::ai::client::AiStreamSessionRegistry {
    static REGISTRY: OnceLock<crate::ai::client::AiStreamSessionRegistry> = OnceLock::new();
    REGISTRY.get_or_init(crate::ai::client::AiStreamSessionRegistry::new)
}

pub(crate) fn shared_ai_session_coordinator() -> &'static StdMutex<AiSessionCoordinatorState> {
    static COORD: OnceLock<StdMutex<AiSessionCoordinatorState>> = OnceLock::new();
    COORD.get_or_init(|| StdMutex::new(AiSessionCoordinatorState::default()))
}

pub(crate) fn shared_active_operation_registry() -> &'static StdMutex<ActiveOperationRegistryState>
{
    static OPS: OnceLock<StdMutex<ActiveOperationRegistryState>> = OnceLock::new();
    OPS.get_or_init(|| StdMutex::new(ActiveOperationRegistryState::default()))
}

pub(crate) fn shared_ai_runtime_config_lock() -> &'static StdMutex<AiRuntimeConfigState> {
    static CONFIG: OnceLock<StdMutex<AiRuntimeConfigState>> = OnceLock::new();
    CONFIG.get_or_init(|| StdMutex::new(AiRuntimeConfigState::default()))
}

pub(crate) fn shared_tauri_app_handle_lock() -> &'static StdMutex<Option<tauri::AppHandle>> {
    static HANDLE: OnceLock<StdMutex<Option<tauri::AppHandle>>> = OnceLock::new();
    HANDLE.get_or_init(|| StdMutex::new(None))
}

pub(crate) fn register_shared_tauri_app_handle(app: tauri::AppHandle) {
    let mut guard = lock_mutex(shared_tauri_app_handle_lock());
    *guard = Some(app);
}

/// 读取当前进程级 AI 运行时配置快照（兼容只读视图；未显式配置时返回默认值，生产生成严禁使用此回退）
pub fn get_ai_runtime_config() -> AiRuntimeConfig {
    lock_mutex(shared_ai_runtime_config_lock())
        .active
        .clone()
        .unwrap_or_default()
}

/// 读取当前已显式配置的生产 AI 运行时配置（未配置时明确返回 `None`）
pub fn get_configured_ai_runtime_config() -> Option<AiRuntimeConfig> {
    lock_mutex(shared_ai_runtime_config_lock()).active.clone()
}

/// 读取当前已确认的单调 AI 配置同步版本号
pub fn get_confirmed_ai_config_version() -> u64 {
    lock_mutex(shared_ai_runtime_config_lock()).confirmed_config_version
}

/// 读取当前处于活跃状态的 AI 配置对应确认版本号（未配置时返回 `None`）
pub fn get_active_ai_config_version() -> Option<u64> {
    lock_mutex(shared_ai_runtime_config_lock()).active_config_version
}

/// 原子读取当前单调确认水位与活跃配置版本号（避免分次加锁观察到不一致快照）
pub(crate) fn get_ai_config_watermarks() -> (u64, Option<u64>) {
    let guard = lock_mutex(shared_ai_runtime_config_lock());
    (guard.confirmed_config_version, guard.active_config_version)
}

/// 构造 `ai.config.sync` / `ai.config.clear` 成功后的后端权威水位响应载荷（P0-07）
pub(crate) fn build_ai_config_watermark_response(
    confirmed_config_version: u64,
    active_config_version: Option<u64>,
) -> serde_json::Value {
    serde_json::json!({
        "confirmedConfigVersion": confirmed_config_version,
        "activeConfigVersion": active_config_version,
    })
}

/// 从 `ai.config.clear` / `ai.config.sync` JSON 对象解析可选 CAS 基线版本 `expectedBaseConfigVersion`（非负整数 >= 0）
pub(crate) fn parse_optional_expected_base_config_version(
    obj: &serde_json::Map<String, serde_json::Value>,
    action_name: &str,
    cur_watermark: u64,
    cur_active_version: Option<u64>,
) -> Result<Option<u64>, ipc::AppError> {
    match obj.get("expectedBaseConfigVersion") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(base_val) => {
            let Some(base_ver) = base_val.as_u64() else {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(format!(
                        "{action_name} expectedBaseConfigVersion must be a non-negative integer (>= 0)"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_expected_base_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                ));
            };
            Ok(Some(base_ver))
        }
    }
}

/// 构造统一的 AI 配置版本冲突 `StaleState` 错误，暴露后端权威水位与活跃配置版本供多窗口感知（P0-07）
pub(crate) fn build_stale_ai_config_error(
    message: String,
    conflict_kind: &str,
    cur_watermark: u64,
    cur_active_version: Option<u64>,
    incoming_version: serde_json::Value,
    expected_base_version: Option<u64>,
) -> ipc::AppError {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_string(),
        serde_json::json!("stale_config_version"),
    );
    details.insert("conflictKind".to_string(), serde_json::json!(conflict_kind));
    details.insert(
        "latestConfigVersion".to_string(),
        serde_json::json!(cur_watermark),
    );
    details.insert(
        "confirmedConfigVersion".to_string(),
        serde_json::json!(cur_watermark),
    );
    details.insert(
        "activeConfigVersion".to_string(),
        serde_json::json!(cur_active_version),
    );
    details.insert("incomingConfigVersion".to_string(), incoming_version);
    if let Some(expected_base) = expected_base_version {
        details.insert(
            "expectedBaseConfigVersion".to_string(),
            serde_json::json!(expected_base),
        );
    }
    ipc::AppError::stale_state(message, None, None, None)
        .with_sanitized_details(serde_json::Value::Object(details))
}

/// 查询当前进程是否已显式配置有效 AI 运行时设置
pub fn is_ai_runtime_configured() -> bool {
    lock_mutex(shared_ai_runtime_config_lock()).active.is_some()
}

/// 更新进程级 AI 运行时配置（写入前严格校验端点、模型名、超时与字符预算，强制固定安全策略并推进确认版本）
pub fn set_ai_runtime_config(mut config: AiRuntimeConfig) -> Result<(), ipc::AppError> {
    config.client_config.keychain_account = FIXED_AI_KEYCHAIN_ACCOUNT.to_string();
    config.client_config.allow_insecure_remote_http = false;
    config.client_config.validate()?;
    if config.char_budget == 0 {
        return Err(ipc::AppError::invalid_input(
            "AI context char_budget must be greater than 0",
        ));
    }
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    let next_ver = guard.confirmed_config_version.saturating_add(1).max(1);
    guard.active = Some(config);
    guard.active_config_version = Some(next_ver);
    guard.confirmed_config_version = next_ver;
    Ok(())
}

/// 兼容旧签名的运行时配置更新入口（10E P0-04：绝不信任调用方声明的 `api_key_configured` 标志）
pub fn set_ai_runtime_config_with_credential_state(
    config: AiRuntimeConfig,
    _api_key_configured: Option<bool>,
) -> Result<(), ipc::AppError> {
    set_ai_runtime_config(config)
}

/// 清除当前进程级 AI 运行时配置，恢复到严格的未配置状态；
/// P0-07：保留 `confirmed_config_version` 单调水位（绝不重置为 0），防止清除后旧版本配置复活。
pub fn clear_ai_runtime_config() {
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    guard.active = None;
    guard.active_config_version = None;
}

#[cfg(test)]
pub(crate) fn reset_ai_runtime_config_state_for_test() {
    let mut guard = lock_mutex(shared_ai_runtime_config_lock());
    guard.active = None;
    guard.active_config_version = None;
    guard.confirmed_config_version = 0;
}

/// 按版本与可选 CAS 基线校验清除进程级 AI 运行时配置（P0-07）：
/// - 仅当无活跃配置且水位为 0 时允许无版本幂等清除（若显式携带 `expectedBaseConfigVersion` 则必须为 0）；
/// - 一旦存在版本水位（`confirmed_config_version > 0`）或活跃配置，清除必须提供严格大于当前水位的正整数 `configVersion > confirmed_config_version`（同版本 `==` 一律拒绝），
///   且若携带可选 `expectedBaseConfigVersion` 必须严格等于当前水位，否则返回 `StaleState` 并绝不清除已有 `active`；
/// - 合法清除时清空 `active`、将单调水位推进至 `incoming_version`，并返回最新后端权威水位 JSON。
pub fn clear_ai_runtime_config_versioned_with_status(
    raw_json: Option<&str>,
) -> Result<serde_json::Value, ipc::AppError> {
    enum ParsedClearVersion {
        OmittedOrNull,
        Positive(u64),
        Zero,
    }

    let mut state = lock_mutex(shared_ai_runtime_config_lock());
    let cur_watermark = state.confirmed_config_version;
    let cur_active_version = state.active_config_version;
    let has_active = state.active.is_some();

    let (parsed_version, expected_base_version) = match raw_json {
        None => (ParsedClearVersion::OmittedOrNull, None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input("ai.config.clear JSON payload must not be empty")
                        .with_sanitized_details(serde_json::json!({
                            "reason": "invalid_config_version",
                        })),
                    cur_watermark,
                    cur_active_version,
                ));
            }
            let raw_val: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
                attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(format!(
                        "Invalid ai.config.clear JSON payload: {}",
                        ipc::sanitize_diagnostic(&err.to_string())
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                )
            })?;
            let Some(obj) = raw_val.as_object() else {
                return Err(attach_confirmed_config_version_to_error(
                    ipc::AppError::invalid_input(
                        "Invalid ai.config.clear JSON payload: expected JSON object",
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "invalid_config_version",
                    })),
                    cur_watermark,
                    cur_active_version,
                ));
            };
            let expected_base = parse_optional_expected_base_config_version(
                obj,
                "ai.config.clear",
                cur_watermark,
                cur_active_version,
            )?;
            let parsed_ver = match obj.get("configVersion") {
                None | Some(serde_json::Value::Null) => ParsedClearVersion::OmittedOrNull,
                Some(ver_val) => {
                    let Some(ver) = ver_val.as_u64() else {
                        return Err(attach_confirmed_config_version_to_error(
                            ipc::AppError::invalid_input(
                                "ai.config.clear configVersion must be a positive integer (>= 1)",
                            )
                            .with_sanitized_details(
                                serde_json::json!({
                                    "reason": "invalid_config_version",
                                }),
                            ),
                            cur_watermark,
                            cur_active_version,
                        ));
                    };
                    if ver == 0 {
                        ParsedClearVersion::Zero
                    } else {
                        ParsedClearVersion::Positive(ver)
                    }
                }
            };
            (parsed_ver, expected_base)
        }
    };

    match parsed_version {
        ParsedClearVersion::OmittedOrNull => {
            if cur_watermark == 0 && !has_active {
                if let Some(expected_base) = expected_base_version.filter(|&b| b != 0) {
                    return Err(build_stale_ai_config_error(
                        format!(
                            "拒绝基线不匹配的 AI 配置清除：期望基线版本为 {expected_base}，当前已确认版本水位为 0"
                        ),
                        "base_version_mismatch",
                        0,
                        None,
                        serde_json::Value::Null,
                        Some(expected_base),
                    ));
                }
                return Ok(build_ai_config_watermark_response(0, None));
            }
            let conflict_kind = if expected_base_version.is_some_and(|base| base != cur_watermark) {
                "base_version_mismatch"
            } else {
                "version_not_greater_than_watermark"
            };
            Err(build_stale_ai_config_error(
                format!(
                    "拒绝缺少有效 configVersion 的 AI 配置清除：当前已确认版本水位为 {cur_watermark}"
                ),
                conflict_kind,
                cur_watermark,
                cur_active_version,
                serde_json::Value::Null,
                expected_base_version,
            ))
        }
        ParsedClearVersion::Zero => {
            if cur_watermark > 0 || has_active {
                let conflict_kind =
                    if expected_base_version.is_some_and(|base| base != cur_watermark) {
                        "base_version_mismatch"
                    } else {
                        "version_not_greater_than_watermark"
                    };
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝过期 AI 配置清除：收到 configVersion=0，当前已确认版本水位为 {cur_watermark}"
                    ),
                    conflict_kind,
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(0),
                    expected_base_version,
                ));
            }
            Err(attach_confirmed_config_version_to_error(
                ipc::AppError::invalid_input(
                    "ai.config.clear configVersion must be a positive integer (>= 1)",
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "invalid_config_version",
                })),
                0,
                None,
            ))
        }
        ParsedClearVersion::Positive(ver) => {
            if let Some(expected_base) = expected_base_version.filter(|&b| b != cur_watermark) {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝基线过期的 AI 配置清除：期望基线版本为 {expected_base}，当前已确认版本水位为 {cur_watermark}"
                    ),
                    "base_version_mismatch",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    Some(expected_base),
                ));
            }
            // P0-07：严格要求 ver > cur_watermark，杜绝双窗口同版本（ver == cur_watermark）迟到 clear 清除另一窗口的新 active 配置
            if ver <= cur_watermark {
                return Err(build_stale_ai_config_error(
                    format!(
                        "拒绝过期或同版本 AI 配置清除：收到 configVersion={ver}，必须严格大于当前已确认版本水位 {cur_watermark}"
                    ),
                    "version_not_greater_than_watermark",
                    cur_watermark,
                    cur_active_version,
                    serde_json::json!(ver),
                    expected_base_version,
                ));
            }
            state.active = None;
            state.active_config_version = None;
            state.confirmed_config_version = ver;
            Ok(build_ai_config_watermark_response(ver, None))
        }
    }
}

/// 按版本校验清除进程级 AI 运行时配置（保留无返回值签名供既有调用方复用）
pub fn clear_ai_runtime_config_versioned(raw_json: Option<&str>) -> Result<(), ipc::AppError> {
    clear_ai_runtime_config_versioned_with_status(raw_json).map(|_| ())
}

/// 将当前单调 `confirmedConfigVersion` 与 `activeConfigVersion` 合并写入错误 `details`，供前端重载/多窗口同步权威水位
pub(crate) fn attach_confirmed_config_version_to_error(
    mut err: ipc::AppError,
    confirmed_version: u64,
    active_version: Option<u64>,
) -> ipc::AppError {
    match err.details.as_mut() {
        Some(serde_json::Value::Object(map)) => {
            map.insert(
                "confirmedConfigVersion".to_string(),
                serde_json::json!(confirmed_version),
            );
            map.insert(
                "activeConfigVersion".to_string(),
                serde_json::json!(active_version),
            );
        }
        Some(other) => {
            let previous = other.clone();
            err.details = Some(serde_json::json!({
                "detail": previous,
                "confirmedConfigVersion": confirmed_version,
                "activeConfigVersion": active_version,
            }));
        }
        None => {
            err.details = Some(serde_json::json!({
                "confirmedConfigVersion": confirmed_version,
                "activeConfigVersion": active_version,
            }));
        }
    }
    err
}
