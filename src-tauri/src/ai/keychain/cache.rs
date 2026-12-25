use super::*;

/// 短期内存缓存条目（到期或移出即自动触发 `SecretString` 挥发清零）
#[derive(Clone)]
pub(super) struct CachedSecret {
    pub(super) secret: SecretString,
    pub(super) expires_at: Instant,
}

impl fmt::Debug for CachedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedSecret")
            .field("secret", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone)]
pub(super) enum InFlightOutcome {
    Pending,
    Finished(Result<SecretString, KeychainBackendError>),
    Stale,
    LeaderPanicked,
}

pub(super) struct InFlightSlot {
    pub(super) observed_generation: (u64, u64),
    state: Mutex<InFlightOutcome>,
    done: Condvar,
    pub(super) waiters: AtomicUsize,
}

impl InFlightSlot {
    pub(super) fn new(observed_generation: (u64, u64)) -> Self {
        Self {
            observed_generation,
            state: Mutex::new(InFlightOutcome::Pending),
            done: Condvar::new(),
            waiters: AtomicUsize::new(0),
        }
    }

    pub(super) fn complete(&self, outcome: InFlightOutcome) {
        let mut guard = lock_unpoisoned(&self.state);
        *guard = outcome;
        self.done.notify_all();
    }

    pub(super) fn wait_outcome(&self) -> InFlightOutcome {
        let mut guard = lock_unpoisoned(&self.state);
        self.waiters.fetch_add(1, Ordering::SeqCst);
        while matches!(*guard, InFlightOutcome::Pending) {
            guard = self
                .done
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        guard.clone()
    }
}

pub(super) struct InFlightLeaderGuard<'a> {
    pub(super) manager: &'a KeychainManager,
    pub(super) account: String,
    pub(super) slot: Arc<InFlightSlot>,
    pub(super) finished: bool,
}

impl Drop for InFlightLeaderGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // Leader 发生 panic 时强制移除 in-flight 槽并唤醒全部等待者，彻底避免死等
        {
            let mut guard = self.manager.lock_state();
            if let Some(existing) = guard.in_flight.get(&self.account) {
                if Arc::ptr_eq(existing, &self.slot) {
                    guard.in_flight.remove(&self.account);
                }
            }
        }
        self.slot.complete(InFlightOutcome::LeaderPanicked);
    }
}

pub(super) struct KeychainManagerState {
    pub(super) configured_accounts: HashSet<String>,
    /// 按规范化账号记录的非敏感绑定端点指纹（仅在 `configured_accounts` 存在时有效）
    pub(super) bound_endpoints: HashMap<String, String>,
    pub(super) cache: HashMap<String, CachedSecret>,
    pub(super) mutation_epoch: u64,
    pub(super) global_invalidation_epoch: u64,
    pub(super) account_epoch: HashMap<String, u64>,
    pub(super) cleared_at_epoch: HashMap<String, u64>,
    pub(super) in_flight: HashMap<String, Arc<InFlightSlot>>,
}

impl KeychainManagerState {
    pub(super) fn new() -> Self {
        Self {
            configured_accounts: HashSet::new(),
            bound_endpoints: HashMap::new(),
            cache: HashMap::new(),
            mutation_epoch: 0,
            global_invalidation_epoch: 0,
            account_epoch: HashMap::new(),
            cleared_at_epoch: HashMap::new(),
            in_flight: HashMap::new(),
        }
    }

    pub(super) fn account_generation(&self, normalized_account: &str) -> (u64, u64) {
        let acct_epoch = self
            .account_epoch
            .get(normalized_account)
            .copied()
            .unwrap_or(0);
        (self.global_invalidation_epoch, acct_epoch)
    }

    pub(super) fn bump_account_epoch(&mut self, normalized_account: &str) -> u64 {
        let entry = self
            .account_epoch
            .entry(normalized_account.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }

    pub(super) fn was_cleared_after(
        &self,
        normalized_account: &str,
        observed_account_epoch: u64,
    ) -> bool {
        self.cleared_at_epoch
            .get(normalized_account)
            .is_some_and(|&cleared_ep| cleared_ep > observed_account_epoch)
    }
}

pub(super) fn compute_cache_expiry(now: Instant, ttl: Duration) -> Option<Instant> {
    if ttl.is_zero() {
        return None;
    }
    now.checked_add(ttl)
}

pub(super) fn cleared_during_read_error() -> AppError {
    AppError::auth_failed(
        "读取 API 密钥失败：该账号凭证已在读取期间被清除",
        Some("category=NotFound".to_string()),
    )
}

pub(super) fn stale_concurrent_read_error() -> AppError {
    AppError::stale_state(
        "读取 API 密钥失败：并发变更导致凭据代际持续漂移，请重试",
        None,
        None,
        None,
    )
}

pub(super) fn keychain_missing_on_generation_error(
    normalized_account: &str,
    stale_metadata_cleared: bool,
) -> AppError {
    AppError::auth_failed(
        "读取 API 密钥失败：系统钥匙串中未配置或已删除该账号的 API 密钥，请前往设置重新保存",
        Some("category=NotFound".to_string()),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "keychain_missing",
        "category": "NotFound",
        "stderr": "category=NotFound",
        "account": normalized_account,
        "staleMetadataCleared": stale_metadata_cleared,
    }))
}
