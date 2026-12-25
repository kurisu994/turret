use super::*;

/// 系统凭据与短期内存缓存管理器（非敏感元数据持久恢复 + 启动/设置严格零钥匙串读取 + 端点绑定硬护栏 + 首次 AI 生成按需读取 + 并发读合并 + 按账号串行写 + 短期 TTL 缓存）
pub struct KeychainManager {
    pub(super) backend: Arc<dyn KeychainBackend>,
    pub(super) service: String,
    pub(super) cache_ttl: Duration,
    metadata_path: Mutex<Option<PathBuf>>,
    pub(super) metadata_io_lock: Mutex<()>,
    account_write_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    state: Mutex<KeychainManagerState>,
}

impl Default for KeychainManager {
    fn default() -> Self {
        Self::new_default()
    }
}

impl fmt::Debug for KeychainManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (configured_count, bound_endpoint_count, cached_count, mutation_epoch) = {
            let guard = self.lock_state();
            (
                guard.configured_accounts.len(),
                guard.bound_endpoints.len(),
                guard.cache.len(),
                guard.mutation_epoch,
            )
        };
        let has_metadata_path = lock_unpoisoned(&self.metadata_path).is_some();
        f.debug_struct("KeychainManager")
            .field("service", &self.service)
            .field("cache_ttl", &self.cache_ttl)
            .field("has_metadata_path", &has_metadata_path)
            .field("configured_count", &configured_count)
            .field("bound_endpoint_count", &bound_endpoint_count)
            .field("cached_count", &cached_count)
            .field("mutation_epoch", &mutation_epoch)
            .finish()
    }
}

impl KeychainManager {
    /// 获取进程级全局共享 `KeychainManager` 实例（构造过程严格零钥匙串访问）
    pub fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<KeychainManager>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(Self::new_default()))
    }

    /// 使用生产默认进程内原生 `OsKeychainBackend`、固定 `KEYCHAIN_SERVICE` 与默认 5 分钟 TTL 构造管理器
    pub fn new_default() -> Self {
        let backend = Arc::new(OsKeychainBackend::new());
        Self::with_backend(backend, DEFAULT_SECRET_CACHE_TTL)
    }

    /// 使用自定义凭据后端与缓存 TTL 构造纯内存态管理器（生产固定绑定 `KEYCHAIN_SERVICE`，不读写宿主磁盘且零初始钥匙串读取）
    pub fn with_backend(backend: Arc<dyn KeychainBackend>, cache_ttl: Duration) -> Self {
        Self {
            backend,
            service: KEYCHAIN_SERVICE.to_string(),
            cache_ttl,
            metadata_path: Mutex::new(None),
            metadata_io_lock: Mutex::new(()),
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        }
    }

    /// 使用自定义凭据后端、缓存 TTL 与可注入的非敏感元数据文件路径构造管理器：
    /// 立即从非敏感元数据文件恢复已配置态与绑定端点指纹，全程严格 0 次调用底层系统钥匙串 `get_secret()`
    pub fn with_backend_and_metadata_path(
        backend: Arc<dyn KeychainBackend>,
        cache_ttl: Duration,
        metadata_path: impl Into<PathBuf>,
    ) -> Self {
        let manager = Self::with_backend(backend, cache_ttl);
        let path = metadata_path.into();
        if !path.as_os_str().is_empty() {
            let _ = manager.configure_metadata_path(path);
        }
        manager
    }

    /// 使用自定义凭据后端、缓存 TTL 与应用数据目录构造管理器（自动使用 `<app_data_dir>/ai-secret-metadata.json`，全程 0 次读取系统钥匙串）
    pub fn with_backend_and_app_data_dir(
        backend: Arc<dyn KeychainBackend>,
        cache_ttl: Duration,
        app_data_dir: impl AsRef<Path>,
    ) -> Self {
        Self::with_backend_and_metadata_path(
            backend,
            cache_ttl,
            app_data_dir.as_ref().join(KEYCHAIN_METADATA_FILE_NAME),
        )
    }

    /// 测试专用：允许指定自定义 Service 名称构造管理器（生产入口严禁替换固定 `KEYCHAIN_SERVICE`）
    #[cfg(test)]
    pub(crate) fn with_backend_and_service(
        backend: Arc<dyn KeychainBackend>,
        service: impl Into<String>,
        cache_ttl: Duration,
    ) -> Result<Self, AppError> {
        let normalized_service = normalize_service_name(&service.into())?;
        Ok(Self {
            backend,
            service: normalized_service,
            cache_ttl,
            metadata_path: Mutex::new(None),
            metadata_io_lock: Mutex::new(()),
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        })
    }

    /// 为已构造的管理器（如 `KeychainManager::shared()`）绑定非敏感元数据文件路径并从磁盘恢复配置态（严格 0 次调用 `get_secret()`）
    pub fn configure_metadata_path(
        &self,
        metadata_path: impl Into<PathBuf>,
    ) -> Result<(), AppError> {
        let path = metadata_path.into();
        if path.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据文件路径不能为空"));
        }

        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        *lock_unpoisoned(&self.metadata_path) = Some(path.clone());

        let disk_entries = match read_metadata_file(&path)? {
            ReadMetadataFileOutcome::Loaded(file) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                HashMap::new()
            }
        };

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        for (account, bound_fp) in disk_entries {
            // 若本进程尚未对该账号执行过写/清操作，则从持久化非敏感元数据安全恢复
            let locally_mutated = guard.account_epoch.get(&account).copied().unwrap_or(0) > 0
                || guard.cleared_at_epoch.contains_key(&account);
            if locally_mutated {
                continue;
            }
            guard.configured_accounts.insert(account.clone());
            if let Some(fp) = bound_fp {
                guard.bound_endpoints.insert(account, fp);
            } else {
                guard.bound_endpoints.remove(&account);
            }
        }
        Ok(())
    }

    /// 为已构造的管理器绑定应用数据目录（使用 `<app_data_dir>/ai-secret-metadata.json`）并恢复非敏感元数据（0 次读取系统钥匙串）
    pub fn configure_metadata_dir(&self, app_data_dir: impl AsRef<Path>) -> Result<(), AppError> {
        let dir = app_data_dir.as_ref();
        if dir.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据应用数据目录不能为空"));
        }
        self.configure_metadata_path(dir.join(KEYCHAIN_METADATA_FILE_NAME))
    }

    /// 返回当前绑定的非敏感元数据持久化路径（纯内存只读查询）
    pub fn metadata_path(&self) -> Option<PathBuf> {
        lock_unpoisoned(&self.metadata_path).clone()
    }

    /// 从当前绑定的非敏感元数据文件重新加载本 service 下的配置态（严格 0 次调用 `get_secret()`）
    pub fn reload_metadata_from_disk(&self) -> Result<(), AppError> {
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let Some(path) = self.metadata_path() else {
            return Ok(());
        };
        let disk_entries = match read_metadata_file(&path)? {
            ReadMetadataFileOutcome::Loaded(file) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                HashMap::new()
            }
        };

        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.configured_accounts.clear();
        guard.bound_endpoints.clear();
        for (account, bound_fp) in disk_entries {
            guard.configured_accounts.insert(account.clone());
            if let Some(fp) = bound_fp {
                guard.bound_endpoints.insert(account, fp);
            }
        }
        Ok(())
    }

    /// 返回当前管理器绑定的系统钥匙串 Service 名称
    pub fn service(&self) -> &str {
        &self.service
    }

    /// 返回短期内存密钥缓存有效期
    pub fn cache_ttl(&self) -> Duration {
        self.cache_ttl
    }

    /// 返回当前仍驻留在短期内存缓存中的账号数量（非敏感统计，不触碰后端或触发清理）
    pub fn cached_account_count(&self) -> usize {
        self.lock_state().cache.len()
    }

    #[cfg(test)]
    pub(super) fn in_flight_waiter_count(&self, account: &str) -> usize {
        let Ok(normalized) = normalize_account_name(account) else {
            return 0;
        };
        let guard = self.lock_state();
        guard
            .in_flight
            .get(&normalized)
            .map_or(0, |slot| slot.waiters.load(Ordering::SeqCst))
    }

    pub(super) fn lock_state(&self) -> MutexGuard<'_, KeychainManagerState> {
        lock_unpoisoned(&self.state)
    }

    pub(super) fn account_write_lock(&self, normalized_account: &str) -> Arc<Mutex<()>> {
        let mut locks = lock_unpoisoned(&self.account_write_locks);
        Arc::clone(
            locks
                .entry(normalized_account.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub(super) fn purge_expired_locked(state: &mut KeychainManagerState, now: Instant) -> usize {
        let expired_keys: Vec<String> = state
            .cache
            .iter()
            .filter(|(_, entry)| now >= entry.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired_keys.len();
        for key in expired_keys {
            // 移出并立即 Drop CachedSecret -> SecretString::drop 挥发清零
            drop(state.cache.remove(&key));
        }
        count
    }

    /// 持 `metadata_io_lock` 更新或删除磁盘非敏感元数据文件中的单个账号记录（绝不写入任何明文密钥）
    pub(super) fn persist_account_metadata_locked(
        &self,
        normalized_account: &str,
        entry: Option<SecretAccountMetadata>,
    ) -> Result<(), AppError> {
        let Some(path) = self.metadata_path() else {
            return Ok(());
        };
        let mut file = match read_metadata_file(&path)? {
            ReadMetadataFileOutcome::Loaded(existing) => existing,
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                SecretMetadataFile {
                    version: KEYCHAIN_METADATA_SCHEMA_VERSION,
                    services: HashMap::new(),
                }
            }
        };

        match entry {
            Some(meta) if meta.configured => {
                file.services
                    .entry(self.service.clone())
                    .or_default()
                    .insert(normalized_account.to_string(), meta);
            }
            _ => {
                if let Some(svc_map) = file.services.get_mut(&self.service) {
                    svc_map.remove(normalized_account);
                    if svc_map.is_empty() {
                        file.services.remove(&self.service);
                    }
                }
            }
        }

        file.version = KEYCHAIN_METADATA_SCHEMA_VERSION;
        let encoded = serde_json::to_vec_pretty(&file).map_err(|err| {
            AppError::serialization_error(format!("序列化 AI 凭据非敏感元数据失败: {err}"))
        })?;
        atomic_write_metadata_file(&path, &encoded)
    }

    /// 在锁外自愈清理陈旧磁盘元数据：仅当复核内存态仍未重新配置该账号时才从磁盘移除，避免误删并发新写入
    pub(super) fn clear_stale_disk_metadata_if_unconfigured(&self, normalized_account: &str) {
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        if self.metadata_path().is_none() {
            return;
        }
        let still_unconfigured = {
            let guard = self.lock_state();
            !guard.configured_accounts.contains(normalized_account)
        };
        if still_unconfigured {
            let _ = self.persist_account_metadata_locked(normalized_account, None);
        }
    }

    /// 清理全表所有已过期短期缓存条目并立即挥发清零，返回本次清理的条目数
    pub fn purge_expired(&self) -> usize {
        self.purge_expired_at(Instant::now())
    }

    /// 按指定时钟时刻清理全表所有已过期短期缓存条目并立即挥发清零，返回本次清理的条目数
    pub fn purge_expired_at(&self, now: Instant) -> usize {
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, now)
    }

    /// 从非敏感应用元数据灌入已配置账号集合（严格零系统钥匙串访问，不触发授权弹窗）
    pub fn seed_configured_accounts(&self, accounts: impl IntoIterator<Item = String>) {
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        for account in accounts {
            if let Ok(normalized) = normalize_account_name(&account) {
                guard.cleared_at_epoch.remove(&normalized);
                guard.configured_accounts.insert(normalized);
            }
        }
    }

    /// 从非敏感应用元数据灌入单个带规范化端点绑定的已配置账号（严格零系统钥匙串访问）
    pub fn seed_configured_account_with_endpoint(
        &self,
        account: &str,
        base_url: &str,
    ) -> Result<String, AppError> {
        let normalized = normalize_account_name(account)?;
        let fingerprint = normalize_endpoint_fingerprint(base_url)?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        guard.cleared_at_epoch.remove(&normalized);
        guard.configured_accounts.insert(normalized.clone());
        guard
            .bound_endpoints
            .insert(normalized, fingerprint.clone());
        Ok(fingerprint)
    }

    /// 查询指定账号是否已配置密钥（仅读内存/已加载的非敏感元数据，启动与打开设置页严格 0 次调用底层 `get_secret()`）
    pub fn is_configured(&self, account: &str) -> Result<bool, AppError> {
        let normalized = normalize_account_name(account)?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        if guard.configured_accounts.contains(&normalized) {
            return Ok(true);
        }
        if guard.cache.contains_key(&normalized) {
            guard.configured_accounts.insert(normalized);
            return Ok(true);
        }
        Ok(false)
    }

    /// 查询指定账号是否已配置密钥（与 `is_configured` 同源，启动与打开设置页严格 0 次调用底层 `get_secret()`）
    pub fn has_secret_configured(&self, account: &str) -> Result<bool, AppError> {
        self.is_configured(account)
    }

    /// 查询指定账号的非敏感元数据（配置态 + 绑定端点指纹；绝不触碰底层系统钥匙串）
    pub fn secret_metadata(&self, account: &str) -> Result<SecretAccountMetadata, AppError> {
        let normalized = normalize_account_name(account)?;
        let mut guard = self.lock_state();
        Self::purge_expired_locked(&mut guard, Instant::now());
        let configured = if guard.configured_accounts.contains(&normalized) {
            true
        } else if guard.cache.contains_key(&normalized) {
            guard.configured_accounts.insert(normalized.clone());
            true
        } else {
            false
        };
        let bound_endpoint_fingerprint = if configured {
            guard.bound_endpoints.get(&normalized).cloned()
        } else {
            None
        };
        Ok(SecretAccountMetadata {
            configured,
            bound_endpoint_fingerprint,
        })
    }

    /// 查询指定账号保存密钥时绑定的权威规范化端点指纹（严格 0 次调用底层 `get_secret()`）
    pub fn bound_endpoint_fingerprint(&self, account: &str) -> Result<Option<String>, AppError> {
        Ok(self.secret_metadata(account)?.bound_endpoint_fingerprint)
    }
}
