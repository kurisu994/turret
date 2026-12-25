use super::*;

impl KeychainManager {
    /// 按账号串行写入或更新 API 密钥（兼容无绑定端点签名），更新非敏感元数据并立即使短期缓存与在途旧读失效
    pub fn set_api_key(&self, account: &str, secret: SecretString) -> Result<(), AppError> {
        self.set_api_key_internal(account, secret, None)
    }

    /// 按账号串行写入或更新 API 密钥并绑定规范化端点指纹（默认禁止非回环明文 `http://`），原子持久化非敏感元数据
    pub fn set_api_key_for_endpoint(
        &self,
        account: &str,
        secret: SecretString,
        base_url: &str,
    ) -> Result<String, AppError> {
        self.set_api_key_for_endpoint_with_options(account, secret, base_url, false)
    }

    /// 按指定明文 HTTP 策略写入 API 密钥并绑定规范化端点指纹，原子持久化非敏感元数据后返回权威端点指纹
    pub fn set_api_key_for_endpoint_with_options(
        &self,
        account: &str,
        secret: SecretString,
        base_url: &str,
        allow_insecure_remote_http: bool,
    ) -> Result<String, AppError> {
        let fingerprint =
            normalize_endpoint_fingerprint_with_options(base_url, allow_insecure_remote_http)?;
        self.set_api_key_internal(account, secret, Some(fingerprint.clone()))?;
        Ok(fingerprint)
    }

    /// 写入或更新 API 密钥，可选绑定规范化端点指纹（`Some(url_or_fp)` 经 `normalize_endpoint_fingerprint` 校验归一化，`None` 不绑定特定端点）
    pub fn set_api_key_with_endpoint_fingerprint(
        &self,
        account: &str,
        secret: SecretString,
        base_url_or_fingerprint: Option<&str>,
    ) -> Result<(), AppError> {
        let normalized_fp = match base_url_or_fingerprint {
            Some(raw) => Some(normalize_endpoint_fingerprint(raw)?),
            None => None,
        };
        self.set_api_key_internal(account, secret, normalized_fp)
    }

    /// 在凭据更新任一步失败时，原子撤销该账号的内存可生成态（清空配置态、端点绑定、短期缓存与在途读并记录清除代际），确保 fail-closed
    fn revoke_account_memory_state_on_failure_locked(
        guard: &mut KeychainManagerState,
        normalized_account: &str,
    ) {
        Self::purge_expired_locked(guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        let next_epoch = guard.bump_account_epoch(normalized_account);
        guard.configured_accounts.remove(normalized_account);
        guard.bound_endpoints.remove(normalized_account);
        guard.cache.remove(normalized_account);
        guard.in_flight.remove(normalized_account);
        guard
            .cleared_at_epoch
            .insert(normalized_account.to_string(), next_epoch);
    }

    fn set_api_key_internal(
        &self,
        account: &str,
        secret: SecretString,
        bound_endpoint_fingerprint: Option<String>,
    ) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        validate_secret_value(&secret)?;

        // 持 backend 共享读锁贯穿写入三阶段，避免在途写跨越后端切换与元数据重绑定边界（P2-02）
        let backend_guard = self.read_backend();
        let write_lock = self.account_write_lock(&normalized);
        let _write_guard = lock_unpoisoned(&write_lock);

        // 阶段 0（初始化失败阻断，P1-09）：若生产元数据初始化已失败，先阻断写入并确保内存无残留可生成态，
        // 避免静默跳过元数据落盘、提前写入系统凭据或污染从未本地提交过的账号代际
        {
            let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
            if let Err(err) = self.ensure_metadata_persistence_ready_locked() {
                let mut guard = self.lock_state();
                if guard.configured_accounts.contains(&normalized)
                    || guard.bound_endpoints.contains_key(&normalized)
                    || guard.cache.contains_key(&normalized)
                    || guard.in_flight.contains_key(&normalized)
                {
                    Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
                }
                return Err(err);
            }
        }

        // 阶段 1（fail-closed 预失效）：写系统凭据前先撤销内存配置态/端点绑定/短期缓存/在途读并清除磁盘旧绑定，
        // 避免后续任一步失败后两份状态不一致仍残留旧绑定并放行生成
        {
            let mut guard = self.lock_state();
            Self::purge_expired_locked(&mut guard, Instant::now());
            guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
            guard.bump_account_epoch(&normalized);
            guard.configured_accounts.remove(&normalized);
            guard.bound_endpoints.remove(&normalized);
            guard.cache.remove(&normalized);
            guard.in_flight.remove(&normalized);
        }
        {
            let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
            if let Err(err) = self.persist_account_metadata_locked(&normalized, None) {
                let mut guard = self.lock_state();
                Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
                return Err(err);
            }
        }

        // 阶段 2：写入系统凭据后端；失败时保持内存与磁盘均处于不可生成态（fail-closed）
        if let Err(err) = backend_guard.set_secret(&self.service, &normalized, &secret) {
            let mut guard = self.lock_state();
            Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
            let controlled = redact_backend_error_to_controlled(err);
            return Err(map_keychain_error(controlled, "保存 API 密钥失败"));
        }

        // 阶段 3：原子持久化新非敏感元数据；失败时清理元数据并撤销内存态，确保后续生成必被拒绝
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let meta_record = SecretAccountMetadata {
            configured: true,
            bound_endpoint_fingerprint: bound_endpoint_fingerprint.clone(),
        };
        if let Err(err) = self.persist_account_metadata_locked(&normalized, Some(meta_record)) {
            let _ = self.persist_account_metadata_locked(&normalized, None);
            let mut guard = self.lock_state();
            Self::revoke_account_memory_state_on_failure_locked(&mut guard, &normalized);
            return Err(err);
        }

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        guard.bump_account_epoch(&normalized);
        guard.cleared_at_epoch.remove(&normalized);
        guard.cache.remove(&normalized);
        guard.in_flight.remove(&normalized);
        guard.configured_accounts.insert(normalized.clone());
        match bound_endpoint_fingerprint {
            Some(fp) => {
                guard.bound_endpoints.insert(normalized, fp);
            }
            None => {
                guard.bound_endpoints.remove(&normalized);
            }
        }
        Ok(())
    }

    /// 按账号串行清除 API 密钥（系统钥匙串不存在时视为幂等成功），同步清除内存与持久化非敏感元数据及短期缓存
    pub fn clear_api_key(&self, account: &str) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        let backend_guard = self.read_backend();
        let write_lock = self.account_write_lock(&normalized);
        let _write_guard = lock_unpoisoned(&write_lock);

        // 阶段 0（初始化失败阻断，P1-09）：若生产元数据初始化已失败，先阻断删除并保持零副作用
        // （不调用 delete_secret、不修改内存配置态、不推进账号代际），避免底层凭据已删而元数据状态失配
        {
            let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
            self.ensure_metadata_persistence_ready_locked()?;
        }

        let backend_result = backend_guard.delete_secret(&self.service, &normalized);

        match backend_result {
            Ok(()) | Err(KeychainBackendError::NotFound) => {
                let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
                let persist_res = self.persist_account_metadata_locked(&normalized, None);

                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, Instant::now());
                guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
                let next_epoch = guard.bump_account_epoch(&normalized);
                guard.configured_accounts.remove(&normalized);
                guard.bound_endpoints.remove(&normalized);
                guard.cache.remove(&normalized);
                guard.in_flight.remove(&normalized);
                guard.cleared_at_epoch.insert(normalized, next_epoch);
                drop(guard);

                persist_res
            }
            Err(err) => {
                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, Instant::now());
                guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
                guard.bump_account_epoch(&normalized);
                guard.cache.remove(&normalized);
                guard.in_flight.remove(&normalized);
                drop(guard);
                let controlled = redact_backend_error_to_controlled(err);
                Err(map_keychain_error(controlled, "清除 API 密钥失败"))
            }
        }
    }

    /// 立即失效指定账号或全部账号的短期内存密钥缓存（触发底层 `SecretString` 挥发清零）
    pub fn invalidate_cache(&self, account: Option<&str>) {
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        match account {
            Some(raw) => {
                if let Ok(normalized) = normalize_account_name(raw) {
                    guard.bump_account_epoch(&normalized);
                    guard.cache.remove(&normalized);
                    guard.in_flight.remove(&normalized);
                }
            }
            None => {
                guard.global_invalidation_epoch = guard.global_invalidation_epoch.wrapping_add(1);
                guard.cache.clear();
                guard.in_flight.clear();
            }
        }
    }

    /// 在持有 `state` 锁期间校验账号端点绑定完整性与一致性（零锁外 TOCTOU、0 次调用 `get_secret()`）
    fn verify_endpoint_binding_locked(
        guard: &KeychainManagerState,
        normalized: &str,
        target_fp: &str,
    ) -> Result<(), AppError> {
        let configured =
            guard.configured_accounts.contains(normalized) || guard.cache.contains_key(normalized);
        let bound_fp = if configured {
            guard.bound_endpoints.get(normalized)
        } else {
            None
        };
        match bound_fp {
            Some(expected_fp) => {
                if expected_fp.as_str() != target_fp {
                    let mut err = AppError::auth_failed(
                        "当前目标 AI 端点与保存 API 密钥时绑定的端点不一致，已拒绝发送请求；请前往设置重新确认端点并保存 API 密钥",
                        None,
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "ai_endpoint_binding_mismatch",
                        "account": normalized,
                        "boundEndpointFingerprint": expected_fp,
                        "targetEndpointFingerprint": target_fp,
                    }));
                    err.retryable = false;
                    return Err(err);
                }
                Ok(())
            }
            None => {
                let message = if configured {
                    "已保存的 API 密钥尚未绑定有效的目标 AI 端点，已拒绝发送请求；请前往设置核对 Base URL 并重新保存 API 密钥以建立端点绑定"
                } else {
                    "当前账号尚未配置并绑定有效的目标 AI 端点，已拒绝发送请求；请前往设置核对 Base URL 并保存 API 密钥以建立端点绑定"
                };
                let mut err = AppError::auth_failed(message, None).with_sanitized_details(
                    serde_json::json!({
                        "reason": "ai_endpoint_binding_missing",
                        "account": normalized,
                        "configured": configured,
                        "hasBoundEndpoint": false,
                        "targetEndpointFingerprint": target_fp,
                    }),
                );
                err.retryable = false;
                Err(err)
            }
        }
    }

    /// 校验目标 AI 端点与密钥非敏感元数据中记录的绑定端点指纹是否一致（严格 0 次调用底层 `get_secret()`）：
    /// - 存在有效且与目标端点一致的绑定是所有生产生成的必要条件（R2-NEW-P0-01）；
    /// - 若账号尚未建立有效端点绑定（含已配置但未绑定端点的旧凭据，或元数据缺失绑定），立即返回 `AuthFailed`（`retryable = false`，`details.reason = "ai_endpoint_binding_missing"`）；
    /// - 若已绑定端点指纹与目标规范化端点指纹不一致，立即返回 `AuthFailed`（`retryable = false`，`details.reason = "ai_endpoint_binding_mismatch"`）。
    pub fn verify_endpoint_binding(
        &self,
        account: &str,
        target_base_url: &str,
        allow_insecure_remote_http: bool,
    ) -> Result<(), AppError> {
        let normalized = normalize_account_name(account)?;
        let target_fp = normalize_endpoint_fingerprint_with_options(
            target_base_url,
            allow_insecure_remote_http,
        )?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        Self::verify_endpoint_binding_locked(&guard, &normalized, &target_fp)
    }

    /// 实际触发生成时先校验端点绑定再按需读取系统密钥（默认禁止非回环明文 `http://`）：
    /// - 端点不匹配时严格 0 次调用底层 `get_secret()` 并立即拒绝；
    /// - 端点匹配时首次生成按需读取系统密钥；若系统钥匙串已删除则清理陈旧元数据并返回清晰未配置错误。
    pub fn resolve_api_key_for_endpoint(
        &self,
        account: &str,
        target_base_url: &str,
    ) -> Result<SecretString, AppError> {
        self.resolve_api_key_for_endpoint_at(account, target_base_url, false, Instant::now())
    }

    /// 按指定明文 HTTP 策略先校验端点绑定再按需读取系统密钥
    pub fn resolve_api_key_for_endpoint_with_options(
        &self,
        account: &str,
        target_base_url: &str,
        allow_insecure_remote_http: bool,
    ) -> Result<SecretString, AppError> {
        self.resolve_api_key_for_endpoint_at(
            account,
            target_base_url,
            allow_insecure_remote_http,
            Instant::now(),
        )
    }

    /// 指定时钟时刻先校验端点绑定再按需读取系统密钥（供确定性测试验证 TTL 与端点绑定护栏，含代际重试期原子复核防 TOCTOU）
    pub fn resolve_api_key_for_endpoint_at(
        &self,
        account: &str,
        target_base_url: &str,
        allow_insecure_remote_http: bool,
        now: Instant,
    ) -> Result<SecretString, AppError> {
        let target_fp = normalize_endpoint_fingerprint_with_options(
            target_base_url,
            allow_insecure_remote_http,
        )?;
        self.read_api_key_for_generation_internal(account, Some(&target_fp), now)
    }

    /// 仅在 AI 真正发起生成时按需读取 API 密钥（优先命中未过期缓存，并发首次读合并并复核账号代际）
    pub fn read_api_key_for_generation(&self, account: &str) -> Result<SecretString, AppError> {
        self.read_api_key_for_generation_at(account, Instant::now())
    }

    /// 指定时钟时刻按需读取 API 密钥（供确定性验证 TTL 缓存命中、并发读合并与代际复核；若系统钥匙串已删则自愈清理陈旧元数据）
    pub fn read_api_key_for_generation_at(
        &self,
        account: &str,
        now: Instant,
    ) -> Result<SecretString, AppError> {
        self.read_api_key_for_generation_internal(account, None, now)
    }

    fn read_api_key_for_generation_internal(
        &self,
        account: &str,
        required_endpoint_fp: Option<&str>,
        now: Instant,
    ) -> Result<SecretString, AppError> {
        let normalized = normalize_account_name(account)?;

        for attempt in 0..=MAX_READ_EPOCH_RETRIES {
            let backend_guard = self.read_backend();
            enum ReadPlan {
                Hit(SecretString),
                Lead {
                    observed_gen: (u64, u64),
                    slot: Arc<InFlightSlot>,
                },
                Follow {
                    observed_gen: (u64, u64),
                    slot: Arc<InFlightSlot>,
                },
            }

            let plan = {
                let mut guard = self.lock_state();
                Self::purge_expired_locked(&mut guard, now);
                if let Some(target_fp) = required_endpoint_fp {
                    Self::verify_endpoint_binding_locked(&guard, &normalized, target_fp)?;
                }
                if let Some(entry) = guard.cache.get(&normalized) {
                    ReadPlan::Hit(entry.secret.clone())
                } else {
                    let observed_gen = guard.account_generation(&normalized);
                    if let Some(existing) = guard.in_flight.get(&normalized) {
                        if existing.observed_generation == observed_gen {
                            ReadPlan::Follow {
                                observed_gen,
                                slot: Arc::clone(existing),
                            }
                        } else {
                            let slot = Arc::new(InFlightSlot::new(observed_gen));
                            guard
                                .in_flight
                                .insert(normalized.clone(), Arc::clone(&slot));
                            ReadPlan::Lead { observed_gen, slot }
                        }
                    } else {
                        let slot = Arc::new(InFlightSlot::new(observed_gen));
                        guard
                            .in_flight
                            .insert(normalized.clone(), Arc::clone(&slot));
                        ReadPlan::Lead { observed_gen, slot }
                    }
                }
            };

            match plan {
                ReadPlan::Hit(secret) => return Ok(secret),
                ReadPlan::Lead { observed_gen, slot } => {
                    let mut leader_guard = InFlightLeaderGuard {
                        manager: self,
                        account: normalized.clone(),
                        slot: Arc::clone(&slot),
                        finished: false,
                    };

                    let backend_res = backend_guard.get_secret(&self.service, &normalized);

                    // 后端调用未发生 panic，后续由本分支负责清理槽位与唤醒等待者
                    leader_guard.finished = true;

                    enum LeaderDisposition {
                        Return(Result<SecretString, AppError>),
                        Retry,
                    }

                    let mut should_clean_stale_disk_metadata = false;

                    let (slot_outcome, disposition) = {
                        let mut guard = self.lock_state();
                        Self::purge_expired_locked(&mut guard, now);
                        if let Some(existing) = guard.in_flight.get(&normalized) {
                            if Arc::ptr_eq(existing, &slot) {
                                guard.in_flight.remove(&normalized);
                            }
                        }

                        let current_gen = guard.account_generation(&normalized);
                        if current_gen != observed_gen {
                            // 读期间发生写入/清除/缓存失效：绝不缓存且绝不向调用方返回旧密钥
                            let cleared = guard.was_cleared_after(&normalized, observed_gen.1);
                            drop(backend_res);
                            if cleared {
                                (
                                    InFlightOutcome::Stale,
                                    LeaderDisposition::Return(Err(cleared_during_read_error())),
                                )
                            } else if attempt < MAX_READ_EPOCH_RETRIES {
                                (InFlightOutcome::Stale, LeaderDisposition::Retry)
                            } else {
                                (
                                    InFlightOutcome::Stale,
                                    LeaderDisposition::Return(Err(stale_concurrent_read_error())),
                                )
                            }
                        } else {
                            match backend_res {
                                Ok(secret) => {
                                    let binding_res = match required_endpoint_fp {
                                        Some(target_fp) => Self::verify_endpoint_binding_locked(
                                            &guard,
                                            &normalized,
                                            target_fp,
                                        ),
                                        None => Ok(()),
                                    };
                                    if let Err(binding_err) = binding_res {
                                        drop(secret);
                                        (
                                            InFlightOutcome::Stale,
                                            LeaderDisposition::Return(Err(binding_err)),
                                        )
                                    } else {
                                        guard.configured_accounts.insert(normalized.clone());
                                        guard.cleared_at_epoch.remove(&normalized);
                                        if let Some(expires_at) =
                                            compute_cache_expiry(now, self.cache_ttl)
                                        {
                                            guard.cache.insert(
                                                normalized.clone(),
                                                CachedSecret {
                                                    secret: secret.clone(),
                                                    expires_at,
                                                },
                                            );
                                        }
                                        let shared = InFlightOutcome::Finished(Ok(secret.clone()));
                                        (shared, LeaderDisposition::Return(Ok(secret)))
                                    }
                                }
                                Err(KeychainBackendError::NotFound) => {
                                    let removed_configured =
                                        guard.configured_accounts.remove(&normalized);
                                    let removed_binding =
                                        guard.bound_endpoints.remove(&normalized).is_some();
                                    let had_stale_metadata = removed_configured || removed_binding;
                                    guard.cache.remove(&normalized);
                                    should_clean_stale_disk_metadata = had_stale_metadata;
                                    let shared = InFlightOutcome::Finished(Err(
                                        KeychainBackendError::NotFound,
                                    ));
                                    let app_err = keychain_missing_on_generation_error(
                                        &normalized,
                                        had_stale_metadata,
                                    );
                                    (shared, LeaderDisposition::Return(Err(app_err)))
                                }
                                Err(err) => {
                                    let controlled = redact_backend_error_to_controlled(err);
                                    let shared = InFlightOutcome::Finished(Err(controlled.clone()));
                                    let app_err =
                                        map_keychain_error(controlled, "读取 API 密钥失败");
                                    (shared, LeaderDisposition::Return(Err(app_err)))
                                }
                            }
                        }
                    };

                    if should_clean_stale_disk_metadata {
                        self.clear_stale_disk_metadata_if_unconfigured(&normalized);
                    }

                    slot.complete(slot_outcome);

                    match disposition {
                        LeaderDisposition::Return(res) => return res,
                        LeaderDisposition::Retry => continue,
                    }
                }
                ReadPlan::Follow { observed_gen, slot } => {
                    let outcome = slot.wait_outcome();
                    let (current_gen, cleared, binding_check) = {
                        let mut guard = self.lock_state();
                        Self::purge_expired_locked(&mut guard, now);
                        let binding_res = match required_endpoint_fp {
                            Some(target_fp) => {
                                Self::verify_endpoint_binding_locked(&guard, &normalized, target_fp)
                            }
                            None => Ok(()),
                        };
                        (
                            guard.account_generation(&normalized),
                            guard.was_cleared_after(&normalized, observed_gen.1),
                            binding_res,
                        )
                    };

                    if current_gen != observed_gen || matches!(outcome, InFlightOutcome::Stale) {
                        drop(outcome);
                        if cleared {
                            return Err(cleared_during_read_error());
                        }
                        if attempt < MAX_READ_EPOCH_RETRIES {
                            continue;
                        }
                        binding_check?;
                        return Err(stale_concurrent_read_error());
                    }

                    match outcome {
                        InFlightOutcome::Finished(Ok(secret)) => {
                            if let Err(binding_err) = binding_check {
                                drop(secret);
                                return Err(binding_err);
                            }
                            return Ok(secret);
                        }
                        InFlightOutcome::Finished(Err(KeychainBackendError::NotFound)) => {
                            return Err(keychain_missing_on_generation_error(&normalized, false));
                        }
                        InFlightOutcome::Finished(Err(err)) => {
                            let controlled = redact_backend_error_to_controlled(err);
                            return Err(map_keychain_error(controlled, "读取 API 密钥失败"));
                        }
                        InFlightOutcome::LeaderPanicked => {
                            if attempt < MAX_READ_EPOCH_RETRIES {
                                continue;
                            }
                            return Err(AppError::io_error(
                                "读取 API 密钥失败：并发凭据读取任务异常中止",
                            ));
                        }
                        InFlightOutcome::Pending | InFlightOutcome::Stale => {
                            if attempt < MAX_READ_EPOCH_RETRIES {
                                continue;
                            }
                            return Err(stale_concurrent_read_error());
                        }
                    }
                }
            }
        }

        Err(stale_concurrent_read_error())
    }
}
