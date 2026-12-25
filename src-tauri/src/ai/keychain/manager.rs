use super::*;

static SHARED_KEYCHAIN_MANAGER: OnceLock<Arc<KeychainManager>> = OnceLock::new();

/// AI 凭据非敏感元数据的持久化绑定状态（明确区分纯内存单测模式与生产初始化失败阻断态，P1-09）
#[derive(Debug, Clone)]
enum MetadataPersistenceState {
    /// 纯内存模式：从未配置持久化目录或路径（供无磁盘单元测试使用）
    InMemory,
    /// 已成功绑定并加载持久化元数据文件路径
    Bound(PathBuf),
    /// 已请求持久化到目标路径但初始化读取失败（fail-closed：阻断后续写入直至重新绑定或重载成功）
    InitFailed {
        target_path: PathBuf,
        error: AppError,
    },
}

/// 系统凭据与短期内存缓存管理器（非敏感元数据持久恢复 + 启动/设置严格零钥匙串读取 + 端点绑定硬护栏 + 首次 AI 生成按需读取 + 并发读合并 + 按账号串行写 + 短期 TTL 缓存）
///
/// 统一锁序约定（严禁逆序加锁）：`backend(R/W)` -> `account_write_lock` -> `metadata_io_lock` -> `state` -> `metadata_persistence`
pub struct KeychainManager {
    backend: RwLock<Arc<dyn KeychainBackend>>,
    pub(super) service: String,
    pub(super) cache_ttl: Duration,
    metadata_persistence: Mutex<MetadataPersistenceState>,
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
        let (has_metadata_path, metadata_init_failed) =
            match &*lock_unpoisoned(&self.metadata_persistence) {
                MetadataPersistenceState::InMemory => (false, false),
                MetadataPersistenceState::Bound(_) => (true, false),
                MetadataPersistenceState::InitFailed { .. } => (false, true),
            };
        f.debug_struct("KeychainManager")
            .field("service", &self.service)
            .field("cache_ttl", &self.cache_ttl)
            .field("has_metadata_path", &has_metadata_path)
            .field("metadata_init_failed", &metadata_init_failed)
            .field("configured_count", &configured_count)
            .field("bound_endpoint_count", &bound_endpoint_count)
            .field("cached_count", &cached_count)
            .field("mutation_epoch", &mutation_epoch)
            .finish()
    }
}

impl KeychainManager {
    /// 获取进程级全局共享 `KeychainManager` 实例（构造过程严格零钥匙串访问；隔离启动模式下已在对外发布前初始化隔离后端）
    pub fn shared() -> &'static Arc<Self> {
        SHARED_KEYCHAIN_MANAGER.get_or_init(|| Arc::new(Self::new_default()))
    }

    /// 在全局共享 `KeychainManager` 对外发布前完成隔离文件后端与隔离元数据目录的原子初始化（P2-02）；
    /// 若共享实例此前已被提前访问，则通过独占写锁原子完成切换、缓存清理与元数据目录重绑定。
    pub fn init_shared_isolated(
        keychain_dir: impl AsRef<Path>,
        app_data_dir: impl AsRef<Path>,
    ) -> Result<&'static Arc<Self>, AppError> {
        let keychain_dir = keychain_dir.as_ref();
        let app_data_dir = app_data_dir.as_ref();
        if app_data_dir.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据应用数据目录不能为空"));
        }

        if let Some(existing) = SHARED_KEYCHAIN_MANAGER.get() {
            existing.configure_isolated_runtime(keychain_dir, app_data_dir)?;
            return Ok(existing);
        }

        let isolated_backend = IsolatedFileKeychainBackend::new(keychain_dir)?;
        let manager = Self::with_backend(Arc::new(isolated_backend), DEFAULT_SECRET_CACHE_TTL);
        manager.configure_metadata_dir(app_data_dir)?;
        let candidate = Arc::new(manager);

        match SHARED_KEYCHAIN_MANAGER.set(candidate) {
            Ok(()) => Ok(SHARED_KEYCHAIN_MANAGER
                .get()
                .expect("shared keychain manager initialized")),
            Err(_) => {
                let existing = SHARED_KEYCHAIN_MANAGER
                    .get()
                    .expect("shared keychain manager initialized concurrently");
                existing.configure_isolated_runtime(keychain_dir, app_data_dir)?;
                Ok(existing)
            }
        }
    }

    /// 使用生产默认进程内原生 `OsKeychainBackend`、固定 `KEYCHAIN_SERVICE` 与默认 5 分钟 TTL 构造管理器
    pub fn new_default() -> Self {
        let backend = Arc::new(OsKeychainBackend::new());
        Self::with_backend(backend, DEFAULT_SECRET_CACHE_TTL)
    }

    /// 使用自定义凭据后端与缓存 TTL 构造纯内存态管理器（生产固定绑定 `KEYCHAIN_SERVICE`，不读写宿主磁盘且零初始钥匙串读取）
    pub fn with_backend(backend: Arc<dyn KeychainBackend>, cache_ttl: Duration) -> Self {
        Self {
            backend: RwLock::new(backend),
            service: KEYCHAIN_SERVICE.to_string(),
            cache_ttl,
            metadata_persistence: Mutex::new(MetadataPersistenceState::InMemory),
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
            backend: RwLock::new(backend),
            service: normalized_service,
            cache_ttl,
            metadata_persistence: Mutex::new(MetadataPersistenceState::InMemory),
            metadata_io_lock: Mutex::new(()),
            account_write_locks: Mutex::new(HashMap::new()),
            state: Mutex::new(KeychainManagerState::new()),
        })
    }

    /// 获取底层凭据后端的共享读守卫（贯穿单次读/写/删全过程，确保在途操作绝不跨越后端切换边界，P2-02）
    pub(super) fn read_backend(&self) -> RwLockReadGuard<'_, Arc<dyn KeychainBackend>> {
        read_unpoisoned(&self.backend)
    }

    /// 原子切换底层凭据后端：持独占写锁排空全部在途读/写/删操作，同时清空全部内存密钥缓存与在途/配置态并推进全局失效代际
    pub fn switch_backend(&self, backend: Arc<dyn KeychainBackend>) {
        let mut backend_guard = write_unpoisoned(&self.backend);
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let mut guard = self.lock_state();
        *backend_guard = backend;
        guard.cache.clear();
        guard.in_flight.clear();
        guard.configured_accounts.clear();
        guard.bound_endpoints.clear();
        guard.account_epoch.clear();
        guard.cleared_at_epoch.clear();
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        guard.global_invalidation_epoch = guard.global_invalidation_epoch.wrapping_add(1);
    }

    /// 一次性原子完成隔离文件凭据后端切换、内存缓存清空与隔离元数据目录重绑定（P2-02）：
    /// 若凭据目录校验或元数据文件读取失败，保持既有后端、元数据路径与内存状态完全不变。
    pub fn configure_isolated_runtime(
        &self,
        keychain_dir: impl AsRef<Path>,
        app_data_dir: impl AsRef<Path>,
    ) -> Result<(), AppError> {
        let dir = app_data_dir.as_ref();
        if dir.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据应用数据目录不能为空"));
        }
        let isolated_backend = IsolatedFileKeychainBackend::new(keychain_dir)?;
        let meta_path = dir.join(KEYCHAIN_METADATA_FILE_NAME);

        let mut backend_guard = write_unpoisoned(&self.backend);
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let disk_entries = match read_metadata_file(&meta_path)? {
            ReadMetadataFileOutcome::Loaded(file) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson => {
                HashMap::new()
            }
        };

        let mut guard = self.lock_state();
        *backend_guard = Arc::new(isolated_backend);
        *lock_unpoisoned(&self.metadata_persistence) = MetadataPersistenceState::Bound(meta_path);
        guard.cache.clear();
        guard.in_flight.clear();
        guard.configured_accounts.clear();
        guard.bound_endpoints.clear();
        guard.account_epoch.clear();
        guard.cleared_at_epoch.clear();
        guard.mutation_epoch = guard.mutation_epoch.wrapping_add(1);
        guard.global_invalidation_epoch = guard.global_invalidation_epoch.wrapping_add(1);
        for (account, bound_fp) in disk_entries {
            guard.configured_accounts.insert(account.clone());
            if let Some(fp) = bound_fp {
                guard.bound_endpoints.insert(account, fp);
            }
        }
        Ok(())
    }

    /// 将管理器切换到受控隔离文件凭据目录（`<root>/keychain`），同时原子清空内存缓存并重置配置态：
    /// 供显式隔离启动或单测切换使用，确保后续一切读写删除均落在隔离目录内且绝不触碰系统钥匙串。
    pub fn configure_isolated_keychain_dir(
        &self,
        keychain_dir: impl AsRef<Path>,
    ) -> Result<(), AppError> {
        let isolated_backend = IsolatedFileKeychainBackend::new(keychain_dir)?;
        self.switch_backend(Arc::new(isolated_backend));
        Ok(())
    }

    /// 为已构造的管理器（如 `KeychainManager::shared()`）绑定非敏感元数据文件路径并从磁盘恢复配置态（严格 0 次调用 `get_secret()`）：
    /// 若读取磁盘元数据失败，保留持久化初始化失败态（fail-closed），使后续写入明确返回错误且绝不静默跳过落盘，直至重新绑定或重载成功（P1-09）。
    pub fn configure_metadata_path(
        &self,
        metadata_path: impl Into<PathBuf>,
    ) -> Result<(), AppError> {
        let path = metadata_path.into();
        if path.as_os_str().is_empty() {
            return Err(AppError::invalid_input("AI 凭据元数据文件路径不能为空"));
        }

        let _backend_guard = self.read_backend();
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let disk_entries = match read_metadata_file(&path) {
            Ok(ReadMetadataFileOutcome::Loaded(file)) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            Ok(ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson) => {
                HashMap::new()
            }
            Err(err) => {
                *lock_unpoisoned(&self.metadata_persistence) =
                    MetadataPersistenceState::InitFailed {
                        target_path: path,
                        error: err.clone(),
                    };
                return Err(err);
            }
        };

        let mut guard = self.lock_state();
        *lock_unpoisoned(&self.metadata_persistence) = MetadataPersistenceState::Bound(path);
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

    /// 返回当前已成功绑定的非敏感元数据持久化路径（纯内存只读查询；纯内存模式与初始化失败态返回 `None`）
    pub fn metadata_path(&self) -> Option<PathBuf> {
        match &*lock_unpoisoned(&self.metadata_persistence) {
            MetadataPersistenceState::Bound(path) => Some(path.clone()),
            MetadataPersistenceState::InMemory | MetadataPersistenceState::InitFailed { .. } => {
                None
            }
        }
    }

    /// 从当前绑定或此前初始化失败的非敏感元数据文件重新加载本 service 下的配置态（严格 0 次调用 `get_secret()`）：
    /// 若初始化失败后磁盘已修复，重新加载成功会自动恢复为已绑定持久化态。
    pub fn reload_metadata_from_disk(&self) -> Result<(), AppError> {
        let _backend_guard = self.read_backend();
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        let path = match lock_unpoisoned(&self.metadata_persistence).clone() {
            MetadataPersistenceState::InMemory => return Ok(()),
            MetadataPersistenceState::Bound(path) => path,
            MetadataPersistenceState::InitFailed { target_path, .. } => target_path,
        };
        let disk_entries = match read_metadata_file(&path) {
            Ok(ReadMetadataFileOutcome::Loaded(file)) => {
                sanitize_service_metadata_entries(&file, &self.service)
            }
            Ok(ReadMetadataFileOutcome::NotFound | ReadMetadataFileOutcome::CorruptJson) => {
                HashMap::new()
            }
            Err(err) => {
                *lock_unpoisoned(&self.metadata_persistence) =
                    MetadataPersistenceState::InitFailed {
                        target_path: path,
                        error: err.clone(),
                    };
                return Err(err);
            }
        };

        let mut guard = self.lock_state();
        *lock_unpoisoned(&self.metadata_persistence) = MetadataPersistenceState::Bound(path);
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

    /// 构造元数据初始化失败时的阻断错误（明确拒绝静默跳过持久化落盘，P1-09）
    fn build_metadata_init_failed_error(target_path: &Path, error: &AppError) -> AppError {
        AppError::io_error(format!(
            "AI 凭据非敏感元数据初始化失败，已阻断持久化写入 '{}': {}",
            target_path.display(),
            error.message
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "ai_metadata_init_failed",
        }))
    }

    /// 持 `metadata_io_lock` 检查持久化元数据是否可写（纯内存单测模式与已绑定态放行，初始化失败态 fail-closed 报错，P1-09）
    pub(super) fn ensure_metadata_persistence_ready_locked(&self) -> Result<(), AppError> {
        match &*lock_unpoisoned(&self.metadata_persistence) {
            MetadataPersistenceState::InMemory | MetadataPersistenceState::Bound(_) => Ok(()),
            MetadataPersistenceState::InitFailed { target_path, error } => {
                Err(Self::build_metadata_init_failed_error(target_path, error))
            }
        }
    }

    /// 持 `metadata_io_lock` 更新或删除磁盘非敏感元数据文件中的单个账号记录（绝不写入任何明文密钥）
    pub(super) fn persist_account_metadata_locked(
        &self,
        normalized_account: &str,
        entry: Option<SecretAccountMetadata>,
    ) -> Result<(), AppError> {
        let path = match lock_unpoisoned(&self.metadata_persistence).clone() {
            MetadataPersistenceState::InMemory => return Ok(()),
            MetadataPersistenceState::Bound(path) => path,
            MetadataPersistenceState::InitFailed { target_path, error } => {
                return Err(Self::build_metadata_init_failed_error(&target_path, &error));
            }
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

    /// 在锁外自愈清理陈旧磁盘元数据：仅当已成功绑定持久化路径且复核内存态仍未重新配置该账号时才从磁盘移除，避免误删并发新写入
    pub(super) fn clear_stale_disk_metadata_if_unconfigured(&self, normalized_account: &str) {
        let _io_guard = lock_unpoisoned(&self.metadata_io_lock);
        if !matches!(
            *lock_unpoisoned(&self.metadata_persistence),
            MetadataPersistenceState::Bound(_)
        ) {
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
