use super::*;

use std::sync::Barrier;

use crate::ipc::AppErrorCode;

type OnGetHook = Box<dyn Fn(usize) + Send + Sync>;

#[derive(Default)]
struct MockKeychainState {
    entries: HashMap<(String, String), SecretString>,
    forced_get_error: Option<KeychainBackendError>,
    forced_set_error: Option<KeychainBackendError>,
    forced_delete_error: Option<KeychainBackendError>,
    on_get_barrier: Option<Arc<Barrier>>,
    on_get_after_barrier: Option<Arc<Barrier>>,
    on_set_barrier: Option<Arc<Barrier>>,
    on_set_after_barrier: Option<Arc<Barrier>>,
    panic_on_next_get: bool,
    on_get_hook: Option<OnGetHook>,
}

struct MockKeychainBackend {
    state: Mutex<MockKeychainState>,
    get_calls: AtomicUsize,
    set_calls: AtomicUsize,
    delete_calls: AtomicUsize,
}

impl MockKeychainBackend {
    fn new() -> Self {
        Self {
            state: Mutex::new(MockKeychainState::default()),
            get_calls: AtomicUsize::new(0),
            set_calls: AtomicUsize::new(0),
            delete_calls: AtomicUsize::new(0),
        }
    }

    fn insert_raw(&self, service: &str, account: &str, secret: &str) {
        let mut guard = self.state.lock().unwrap();
        let key = (service.to_string(), account.to_string());
        guard.entries.insert(key, SecretString::new(secret));
    }

    fn has_entry(&self, service: &str, account: &str) -> bool {
        let guard = self.state.lock().unwrap();
        guard
            .entries
            .contains_key(&(service.to_string(), account.to_string()))
    }

    fn set_forced_get_error(&self, err: Option<KeychainBackendError>) {
        self.state.lock().unwrap().forced_get_error = err;
    }

    fn set_forced_set_error(&self, err: Option<KeychainBackendError>) {
        self.state.lock().unwrap().forced_set_error = err;
    }

    fn set_forced_delete_error(&self, err: Option<KeychainBackendError>) {
        self.state.lock().unwrap().forced_delete_error = err;
    }

    fn set_get_barriers(&self, enter: Arc<Barrier>, resume: Arc<Barrier>) {
        let mut guard = self.state.lock().unwrap();
        guard.on_get_barrier = Some(enter);
        guard.on_get_after_barrier = Some(resume);
    }

    fn set_set_barriers(&self, enter: Arc<Barrier>, resume: Arc<Barrier>) {
        let mut guard = self.state.lock().unwrap();
        guard.on_set_barrier = Some(enter);
        guard.on_set_after_barrier = Some(resume);
    }

    fn set_panic_on_next_get(&self, should_panic: bool) {
        self.state.lock().unwrap().panic_on_next_get = should_panic;
    }

    fn set_on_get_hook(&self, hook: OnGetHook) {
        self.state.lock().unwrap().on_get_hook = Some(hook);
    }

    fn get_calls(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }

    fn set_calls(&self) -> usize {
        self.set_calls.load(Ordering::SeqCst)
    }

    fn delete_calls(&self) -> usize {
        self.delete_calls.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for MockKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);
        let (enter_barrier, resume_barrier) = {
            let mut guard = self.state.lock().unwrap();
            (
                guard.on_set_barrier.take(),
                guard.on_set_after_barrier.take(),
            )
        };

        if let Some(enter) = enter_barrier {
            enter.wait();
        }
        if let Some(resume) = resume_barrier {
            resume.wait();
        }

        let mut guard = self.state.lock().unwrap();
        if let Some(err) = guard.forced_set_error.clone() {
            return Err(err);
        }
        let key = (service.to_string(), account.to_string());
        guard.entries.insert(key, secret.clone());
        Ok(())
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        let call_num = self.get_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let (enter_barrier, resume_barrier, should_panic, result) = {
            let mut guard = self.state.lock().unwrap();
            let enter = guard.on_get_barrier.take();
            let resume = guard.on_get_after_barrier.take();
            let do_panic = std::mem::take(&mut guard.panic_on_next_get);
            let res = if let Some(err) = guard.forced_get_error.clone() {
                Err(err)
            } else {
                let key = (service.to_string(), account.to_string());
                guard
                    .entries
                    .get(&key)
                    .cloned()
                    .ok_or(KeychainBackendError::NotFound)
            };
            (enter, resume, do_panic, res)
        };

        if let Some(enter) = enter_barrier {
            enter.wait();
        }
        if let Some(resume) = resume_barrier {
            resume.wait();
        }
        if should_panic {
            panic!("simulated backend panic inside get_secret");
        }
        {
            let guard = self.state.lock().unwrap();
            if let Some(hook) = guard.on_get_hook.as_ref() {
                hook(call_num);
            }
        }
        result
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        self.delete_calls.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.state.lock().unwrap();
        if let Some(err) = guard.forced_delete_error.clone() {
            return Err(err);
        }
        let key = (service.to_string(), account.to_string());
        match guard.entries.remove(&key) {
            Some(_) => Ok(()),
            None => Err(KeychainBackendError::NotFound),
        }
    }
}

fn wait_for_waiters(manager: &KeychainManager, account: &str, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while manager.in_flight_waiter_count(account) < expected {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} in-flight waiters on {account}"
        );
        std::thread::yield_now();
    }
}

#[test]
fn constants_and_account_normalization_enforce_bounds_case_and_control_chars() {
    assert_eq!(KEYCHAIN_SERVICE, "cn.turret.desktop.ai");
    assert_eq!(DEFAULT_SECRET_CACHE_TTL, Duration::from_secs(300));
    assert_eq!(MAX_ACCOUNT_NAME_BYTES, 256);

    let default_manager = KeychainManager::default();
    assert_eq!(default_manager.service(), KEYCHAIN_SERVICE);
    assert_eq!(default_manager.cache_ttl(), DEFAULT_SECRET_CACHE_TTL);

    // 账号名称统一裁剪空白并转为 ASCII 小写（确保跨平台与缓存身份完全一致）
    let normalized = normalize_account_name("  OpenAI-Default  ").unwrap();
    assert_eq!(normalized, "openai-default");
    assert_eq!(normalize_account_name("OPENAI").unwrap(), "openai");

    let exact_limit = "A".repeat(MAX_ACCOUNT_NAME_BYTES);
    assert_eq!(
        normalize_account_name(&exact_limit).unwrap(),
        "a".repeat(MAX_ACCOUNT_NAME_BYTES)
    );

    let too_long = "a".repeat(MAX_ACCOUNT_NAME_BYTES + 1);
    let too_long_err = normalize_account_name(&too_long).unwrap_err();
    assert_eq!(too_long_err.code, AppErrorCode::InvalidInput);

    let assert_invalid = |raw: &str| {
        let err = normalize_account_name(raw).unwrap_err();
        assert_eq!(
            err.code,
            AppErrorCode::InvalidInput,
            "expected InvalidInput for account {raw:?}"
        );
    };
    assert_invalid("");
    assert_invalid("   ");
    assert_invalid("\t\r\n ");
    assert_invalid("acct\0null");
    assert_invalid("acct\nnewline");
    assert_invalid("acct\rcr");
    assert_invalid("acct\x1besc");
    assert_invalid("acct\u{0085}nel");
    assert_invalid("acct\u{009f}ctrl");

    let backend = Arc::new(MockKeychainBackend::new());
    let custom = KeychainManager::with_backend_and_service(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        "  CN.Turret.Custom  ",
        Duration::from_secs(60),
    )
    .unwrap();
    assert_eq!(custom.service(), "cn.turret.custom");
    assert_eq!(custom.cache_ttl(), Duration::from_secs(60));

    let bad_service =
        KeychainManager::with_backend_and_service(backend, "bad\nservice", Duration::from_secs(60))
            .unwrap_err();
    assert_eq!(bad_service.code, AppErrorCode::InvalidInput);
}

#[test]
fn secret_string_redacts_debug_display_zeroizes_and_validates_native_bytes() {
    let raw_token = "sk-test-never-leak-1234567890";
    let secret = SecretString::new(raw_token);
    assert_eq!(secret.expose_secret(), raw_token);
    assert_eq!(secret.len(), raw_token.len());
    assert!(!secret.is_empty());
    assert_eq!(secret, SecretString::from(raw_token));
    assert_ne!(secret, SecretString::from("sk-test-different-9876543210"));

    let debug_text = format!("{secret:?}");
    let display_text = format!("{secret}");
    assert_eq!(debug_text, "[REDACTED]");
    assert_eq!(display_text, "[REDACTED]");
    assert!(!debug_text.contains(raw_token));
    assert!(!display_text.contains(raw_token));

    let mut buffer = raw_token.as_bytes().to_vec();
    zeroize_slice(&mut buffer);
    assert!(buffer.iter().all(|&b| b == 0));

    let mut owned = raw_token.as_bytes().to_vec();
    owned.reserve(16);
    zeroize_bytes(&mut owned);
    assert!(owned.is_empty());

    let backend = Arc::new(MockKeychainBackend::new());
    backend.insert_raw(KEYCHAIN_SERVICE, "openai", raw_token);
    let manager = KeychainManager::with_backend(backend, DEFAULT_SECRET_CACHE_TTL);
    let _ = manager
        .read_api_key_for_generation_at("openai", Instant::now())
        .unwrap();
    let manager_debug = format!("{manager:?}");
    assert!(!manager_debug.contains(raw_token));

    let decoded = decode_native_secret_bytes(b"sk-native-ok-123456".to_vec()).unwrap();
    assert_eq!(decoded.expose_secret(), "sk-native-ok-123456");
    assert_eq!(
        decode_native_secret_bytes(Vec::new()),
        Err(KeychainBackendError::NotFound)
    );
    assert!(matches!(
        decode_native_secret_bytes(b"sk-with-newline\n".to_vec()),
        Err(KeychainBackendError::Io(_))
    ));
    assert!(matches!(
        decode_native_secret_bytes(vec![0xff, 0xfe]),
        Err(KeychainBackendError::Io(_))
    ));
}

#[test]
fn startup_and_settings_configuration_checks_never_read_keychain() {
    let backend = Arc::new(MockKeychainBackend::new());
    backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-live-secret-0001");
    backend.insert_raw(KEYCHAIN_SERVICE, "legacy-untracked", "sk-legacy-only-0002");
    let manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    manager.seed_configured_accounts([
        "  OpenAI  ".to_string(),
        "Anthropic".to_string(),
        "".to_string(),
        "bad\0account".to_string(),
    ]);

    assert!(manager.is_configured("openai").unwrap());
    assert!(manager.has_secret_configured("  OPENAI ").unwrap());
    assert!(manager.is_configured("anthropic").unwrap());
    // 严格零密钥读取：未配置或仅有历史底层密钥但无非敏感元数据的账号查询必须保持 0 次 get_secret()
    assert!(!manager.is_configured("gemini").unwrap());
    assert!(!manager.has_secret_configured("gemini").unwrap());
    assert!(!manager.is_configured("legacy-untracked").unwrap());
    assert_eq!(
        manager.secret_metadata("gemini").unwrap(),
        SecretAccountMetadata {
            configured: false,
            bound_endpoint_fingerprint: None,
        }
    );
    assert_eq!(backend.get_calls(), 0);
    assert_eq!(backend.set_calls(), 0);
    assert_eq!(backend.delete_calls(), 0);
}

#[test]
fn on_demand_read_caches_within_ttl_refreshes_and_purges_expired_entries() {
    let backend = Arc::new(MockKeychainBackend::new());
    backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-first-key-111111");
    backend.insert_raw(KEYCHAIN_SERVICE, "anthropic", "sk-anth-key-111111");
    let ttl = Duration::from_secs(300);
    let manager =
        KeychainManager::with_backend(Arc::clone(&backend) as Arc<dyn KeychainBackend>, ttl);

    let t0 = Instant::now();
    let first = manager
        .read_api_key_for_generation_at("  OpenAI ", t0)
        .unwrap();
    assert_eq!(first.expose_secret(), "sk-first-key-111111");
    assert_eq!(backend.get_calls(), 1);
    assert!(manager.is_configured("openai").unwrap());

    // 稍晚缓存另一账号，验证到期清理仅清除已过期条目并保留未过期条目
    let _ = manager
        .read_api_key_for_generation_at("anthropic", t0 + Duration::from_secs(100))
        .unwrap();
    assert_eq!(manager.cached_account_count(), 2);

    // 后端密钥轮换，但在 TTL 窗口内仍应命中短期内存缓存而不触发钥匙串读取
    backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-rotated-key-222222");
    let cached_edge = manager
        .read_api_key_for_generation_at("OPENAI", t0 + Duration::from_secs(299))
        .unwrap();
    assert_eq!(cached_edge.expose_secret(), "sk-first-key-111111");
    assert_eq!(backend.get_calls(), 2);

    // 达到 openai TTL 边界后，主动调用 purge_expired_at 立即清理 openai 并挥发清零
    let purged = manager.purge_expired_at(t0 + Duration::from_secs(300));
    assert_eq!(purged, 1);
    assert_eq!(manager.cached_account_count(), 1);

    // 再次读取 openai 必须从后端获取轮换后的最新密钥
    let refreshed = manager
        .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(300))
        .unwrap();
    assert_eq!(refreshed.expose_secret(), "sk-rotated-key-222222");
    assert_eq!(backend.get_calls(), 3);

    // 超过两者 TTL 后全表清理归零
    let purged_all = manager.purge_expired_at(t0 + Duration::from_secs(700));
    assert_eq!(purged_all, 2);
    assert_eq!(manager.cached_account_count(), 0);

    // TTL 为 0 时不缓存，每次读取都直达后端
    let zero_ttl_manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        Duration::ZERO,
    );
    let _ = zero_ttl_manager
        .read_api_key_for_generation_at("openai", t0)
        .unwrap();
    let _ = zero_ttl_manager
        .read_api_key_for_generation_at("openai", t0)
        .unwrap();
    assert_eq!(backend.get_calls(), 5);
    assert_eq!(zero_ttl_manager.cached_account_count(), 0);
}

#[test]
fn set_clear_invalidate_enforce_case_normalization_and_reject_control_chars() {
    let backend = Arc::new(MockKeychainBackend::new());
    backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-old-value-111111");
    backend.insert_raw(KEYCHAIN_SERVICE, "anthropic", "sk-anth-value-111111");
    let manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    let t0 = Instant::now();
    let initial_openai = manager
        .read_api_key_for_generation_at("OpenAI", t0)
        .unwrap();
    assert_eq!(initial_openai.expose_secret(), "sk-old-value-111111");

    // 同账号不同大小写读取直接命中缓存
    let case_hit = manager
        .read_api_key_for_generation_at("OPENAI", t0 + Duration::from_secs(5))
        .unwrap();
    assert_eq!(case_hit.expose_secret(), "sk-old-value-111111");
    assert_eq!(backend.get_calls(), 1);

    let initial_anth = manager
        .read_api_key_for_generation_at("anthropic", t0)
        .unwrap();
    assert_eq!(initial_anth.expose_secret(), "sk-anth-value-111111");
    assert_eq!(backend.get_calls(), 2);

    // P2-06：拒绝空串、纯空白及任意控制字符（\0 / \r / \n / \t / ESC）且不触碰后端
    for bad_secret in [
        "",
        "   ",
        "abc\0def",
        "sk-trailing-lf\n",
        "sk-trailing-cr\r",
        "sk-crlf\r\n",
        "sk-tab\tkey",
        "sk-esc\x1bkey",
    ] {
        let err = manager
            .set_api_key("openai", SecretString::new(bad_secret))
            .unwrap_err();
        assert_eq!(
            err.code,
            AppErrorCode::InvalidInput,
            "expected InvalidInput for secret {bad_secret:?}"
        );
    }
    assert_eq!(backend.set_calls(), 0);

    // set_api_key 成功后立即失效该账号缓存（大小写无关），不影响其他账号缓存
    manager
        .set_api_key("OpenAI", SecretString::new("sk-new-value-222222"))
        .unwrap();
    assert_eq!(backend.set_calls(), 1);
    assert!(manager.is_configured("openai").unwrap());
    assert!(manager.is_configured("OPENAI").unwrap());

    let anth_cached = manager
        .read_api_key_for_generation_at("anthropic", t0 + Duration::from_secs(10))
        .unwrap();
    assert_eq!(anth_cached.expose_secret(), "sk-anth-value-111111");
    assert_eq!(backend.get_calls(), 2);

    let openai_updated = manager
        .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(10))
        .unwrap();
    assert_eq!(openai_updated.expose_secret(), "sk-new-value-222222");
    assert_eq!(backend.get_calls(), 3);

    // P1-26e：缓存 OpenAI 后用小写 openai 清除必须必然命中并彻底失效
    manager.clear_api_key("openai").unwrap();
    assert_eq!(backend.delete_calls(), 1);
    assert!(!manager.is_configured("OpenAI").unwrap());
    assert!(!manager.is_configured("openai").unwrap());

    // 重复清除保持幂等成功
    manager.clear_api_key("OPENAI").unwrap();
    assert_eq!(backend.delete_calls(), 2);

    // 清除后按需读取必须返回 AuthFailed，绝不命中旧缓存
    let missing_err = manager
        .read_api_key_for_generation_at("OpenAI", t0 + Duration::from_secs(20))
        .unwrap_err();
    assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
    assert!(!manager.is_configured("openai").unwrap());
}

#[test]
fn controlled_errors_debug_display_and_diagnostic_sanitization_never_leak_secrets() {
    let backend = Arc::new(MockKeychainBackend::new());
    let manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    manager.seed_configured_accounts(["openai".to_string()]);

    // 验证 OsKeychainBackend 手动 Debug 输出无敏感字段且标识进程内原生 FFI
    let os_debug = format!("{:?}", OsKeychainBackend::new());
    assert!(os_debug.contains("in-process-native-ffi"));
    assert!(!os_debug.contains("powershell"));
    assert!(!os_debug.contains("/usr/bin/security"));

    // 模拟携带引号值、空白、-w 参数与多种令牌格式的原始错误：
    // Debug / Display / AppError JSON 均只暴露受控错误分类与安全数字状态码，零原文透传！
    let raw_secret = "opaqueExampleSecret99";
    let spaced_secret = "spaced secret value 42";
    let leaked_sk = "sk-live-secret1234567890";
    let noisy_detail =
        format!("TURRET_KC_SECRET=\"{raw_secret}\" -w \"{spaced_secret}\" token={leaked_sk}");
    let err_obj = KeychainBackendError::AccessDenied(noisy_detail);
    let err_debug = format!("{err_obj:?}");
    let err_display = format!("{err_obj}");
    for text in [&err_debug, &err_display] {
        assert!(!text.contains(raw_secret));
        assert!(!text.contains(spaced_secret));
        assert!(!text.contains(leaked_sk));
        assert!(text.contains("AccessDenied"));
    }

    backend.set_forced_get_error(Some(err_obj));
    let app_err = manager
        .read_api_key_for_generation_at("openai", Instant::now())
        .unwrap_err();
    assert_eq!(app_err.code, AppErrorCode::AuthFailed);
    assert!(app_err.retryable);
    // 拒绝授权不应误清本地已配置状态，允许用户解锁后重试
    assert!(manager.is_configured("openai").unwrap());

    let serialized = serde_json::to_string(&app_err).unwrap();
    assert!(!serialized.contains(raw_secret));
    assert!(!serialized.contains(spaced_secret));
    assert!(!serialized.contains(leaked_sk));
    assert!(serialized.contains("category=AccessDenied"));

    // set_api_key 与 clear_api_key 的后端错误同样只返回受控分类，绝不透传原始详情
    let set_secret_plain = "custom-provider-raw-secret-42";
    let set_noisy = format!("TURRET_KC_SECRET=\"{set_secret_plain}\" denied");
    backend.set_forced_set_error(Some(KeychainBackendError::AccessDenied(set_noisy)));
    let set_err = manager
        .set_api_key("openai", SecretString::new(set_secret_plain))
        .unwrap_err();
    assert_eq!(set_err.code, AppErrorCode::AuthFailed);
    let set_json = serde_json::to_string(&set_err).unwrap();
    assert!(!set_json.contains(set_secret_plain));
    assert!(set_json.contains("category=AccessDenied"));
    backend.set_forced_set_error(None);

    let del_noisy = format!("delete failed with -w \"{spaced_secret}\"");
    backend.set_forced_delete_error(Some(KeychainBackendError::Io(del_noisy)));
    let del_err = manager.clear_api_key("openai").unwrap_err();
    assert_eq!(del_err.code, AppErrorCode::IoError);
    assert!(!del_err.message.contains(spaced_secret));
    assert!(del_err.message.contains("category=Io"));
    backend.set_forced_delete_error(None);

    // 安全数字状态码（os_status=<i32>）应完整保留到受控输出
    let coded = map_native_keychain_error(NativeKeychainError::AccessDenied(-25308));
    assert_eq!(coded.category(), "AccessDenied");
    assert_eq!(coded.safe_status_code(), Some(-25308));
    assert!(format!("{coded:?}").contains("-25308"));
    let coded_app = map_keychain_error(coded, "读取 API 密钥失败");
    assert_eq!(coded_app.code, AppErrorCode::AuthFailed);
    assert!(serde_json::to_string(&coded_app)
        .unwrap()
        .contains("category=AccessDenied, status=-25308"));

    let unavail_coded = map_native_keychain_error(NativeKeychainError::Unavailable(-25291));
    let unavail_app = map_keychain_error(unavail_coded, "读取 API 密钥失败");
    assert_eq!(unavail_app.code, AppErrorCode::IoError);
    assert!(unavail_app
        .message
        .contains("category=Unavailable, status=-25291"));

    let io_coded = map_native_keychain_error(NativeKeychainError::Io(5));
    let io_app = map_keychain_error(io_coded, "保存 API 密钥失败");
    assert_eq!(io_app.code, AppErrorCode::IoError);
    assert!(io_app.message.contains("category=Io, status=5"));

    // 专项校验 sanitize_keychain_diagnostic 对引号、转义引号、空白、-w 与非标准密钥的彻底擦除
    let cases = [
        ("TURRET_KC_SECRET=\"opaqueExample\"", "opaqueExample"),
        (
            "TURRET_KC_SECRET='opaque with spaces'",
            "opaque with spaces",
        ),
        (
            "TURRET_KC_SECRET=\\\"escaped\\\\\\\"quote secret\\\"",
            "quote secret",
        ),
        (
            "TURRET_KC_SECRET = \"spaced assignment secret\"",
            "spaced assignment secret",
        ),
        (
            "OPENAI_API_KEY=\"custom-non-sk-opaque-token\"",
            "custom-non-sk-opaque-token",
        ),
        (
            "security add-generic-password -w \"secret with spaces\" -s svc",
            "secret with spaces",
        ),
        (
            "security add-generic-password -w 'single quoted secret'",
            "single quoted secret",
        ),
        (
            "security add-generic-password -w \\\"escaped flag secret\\\"",
            "escaped flag secret",
        ),
        (
            "security add-generic-password -w bare-opaque-9981",
            "bare-opaque-9981",
        ),
        (
            "helper --password \"cli-pass with space\" failed",
            "cli-pass with space",
        ),
    ];
    for (raw_line, forbidden) in cases {
        let cleaned = sanitize_keychain_diagnostic(raw_line, &[]);
        assert!(
            !cleaned.contains(forbidden),
            "sanitize_keychain_diagnostic leaked {forbidden:?} in {cleaned:?}"
        );
        assert!(
            cleaned.contains("[REDACTED]"),
            "sanitize_keychain_diagnostic did not redact {raw_line:?} -> {cleaned:?}"
        );
    }
}

#[test]
fn concurrent_reads_coalesce_into_single_backend_call_and_recover_from_leader_panic() {
    // 1. 4 个并发读取同一未缓存账号合并为单次后端 get_secret
    let backend = Arc::new(MockKeychainBackend::new());
    backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-coalesced-key-111111");
    let enter_barrier = Arc::new(Barrier::new(2));
    let resume_barrier = Arc::new(Barrier::new(2));
    backend.set_get_barriers(Arc::clone(&enter_barrier), Arc::clone(&resume_barrier));

    let manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));
    let t0 = Instant::now();

    let m_leader = Arc::clone(&manager);
    let leader = std::thread::spawn(move || {
        m_leader
            .read_api_key_for_generation_at("openai", t0)
            .unwrap()
    });
    enter_barrier.wait();

    let mut followers = Vec::new();
    for _ in 0..3 {
        let m = Arc::clone(&manager);
        followers.push(std::thread::spawn(move || {
            m.read_api_key_for_generation_at("OpenAI", t0).unwrap()
        }));
    }
    wait_for_waiters(&manager, "openai", 3);
    resume_barrier.wait();

    assert_eq!(
        leader.join().unwrap().expose_secret(),
        "sk-coalesced-key-111111"
    );
    for handle in followers {
        assert_eq!(
            handle.join().unwrap().expose_secret(),
            "sk-coalesced-key-111111"
        );
    }
    assert_eq!(backend.get_calls(), 1);

    // 2. Leader 发生 panic 时 Drop 守卫必须清理 in-flight 槽并唤醒等待者成功重试
    let panic_backend = Arc::new(MockKeychainBackend::new());
    panic_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-after-panic-222222");
    let p_enter = Arc::new(Barrier::new(2));
    let p_resume = Arc::new(Barrier::new(2));
    panic_backend.set_get_barriers(Arc::clone(&p_enter), Arc::clone(&p_resume));
    panic_backend.set_panic_on_next_get(true);

    let panic_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&panic_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));

    let pm_leader = Arc::clone(&panic_manager);
    let panicked_leader =
        std::thread::spawn(move || pm_leader.read_api_key_for_generation_at("openai", t0));
    p_enter.wait();

    let pm_follower = Arc::clone(&panic_manager);
    let recovering_follower = std::thread::spawn(move || {
        pm_follower
            .read_api_key_for_generation_at("openai", t0)
            .unwrap()
    });
    wait_for_waiters(&panic_manager, "openai", 1);
    p_resume.wait();

    assert!(panicked_leader.join().is_err());
    let recovered = recovering_follower.join().unwrap();
    assert_eq!(recovered.expose_secret(), "sk-after-panic-222222");
    assert_eq!(panic_backend.get_calls(), 2);
}

#[test]
fn in_flight_read_never_returns_stale_secret_after_clear_replace_or_drift() {
    let t0 = Instant::now();

    // 1. 读期间账号被 clear_api_key 清除：绝不返回旧密钥、绝不缓存，返回 AuthFailed
    let clear_backend = Arc::new(MockKeychainBackend::new());
    clear_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-cleared-old-111111");
    let c_enter = Arc::new(Barrier::new(2));
    let c_resume = Arc::new(Barrier::new(2));
    clear_backend.set_get_barriers(Arc::clone(&c_enter), Arc::clone(&c_resume));

    let clear_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&clear_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));
    let cm_reader = Arc::clone(&clear_manager);
    let clear_reader =
        std::thread::spawn(move || cm_reader.read_api_key_for_generation_at("openai", t0));

    c_enter.wait();
    clear_manager.clear_api_key("OpenAI").unwrap();
    c_resume.wait();

    let clear_err = clear_reader
        .join()
        .unwrap()
        .expect_err("read concurrent with clear_api_key must NEVER return stale secret");
    assert_eq!(clear_err.code, AppErrorCode::AuthFailed);
    assert_eq!(clear_manager.cached_account_count(), 0);
    assert!(!clear_manager.is_configured("openai").unwrap());

    // 2. 读期间账号被 set_api_key 替换为新密钥：绝不返回旧密钥，自动重读并返回最新密钥
    let replace_backend = Arc::new(MockKeychainBackend::new());
    replace_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-stale-key-111111");
    let r_enter = Arc::new(Barrier::new(2));
    let r_resume = Arc::new(Barrier::new(2));
    replace_backend.set_get_barriers(Arc::clone(&r_enter), Arc::clone(&r_resume));

    let replace_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&replace_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));
    let rm_reader = Arc::clone(&replace_manager);
    let replace_reader = std::thread::spawn(move || {
        rm_reader
            .read_api_key_for_generation_at("openai", t0)
            .unwrap()
    });

    r_enter.wait();
    replace_manager
        .set_api_key("openai", SecretString::new("sk-fresh-key-222222"))
        .unwrap();
    r_resume.wait();

    let fresh_from_reader = replace_reader.join().unwrap();
    assert_eq!(fresh_from_reader.expose_secret(), "sk-fresh-key-222222");
    assert_eq!(replace_backend.get_calls(), 2);

    // 新密钥已正确进入缓存，后续读取直接命中
    let cached_fresh = replace_manager
        .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(1))
        .unwrap();
    assert_eq!(cached_fresh.expose_secret(), "sk-fresh-key-222222");
    assert_eq!(replace_backend.get_calls(), 2);

    // 3. 持续并发漂移超过有界重试上限时返回 StaleState，绝不返回旧密钥或死循环
    let drift_backend = Arc::new(MockKeychainBackend::new());
    drift_backend.insert_raw(KEYCHAIN_SERVICE, "openai", "sk-drifting-key-333333");
    let drift_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&drift_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));
    let hook_mgr = Arc::clone(&drift_manager);
    drift_backend.set_on_get_hook(Box::new(move |_| {
        hook_mgr.invalidate_cache(Some("openai"));
    }));

    let drift_err = drift_manager
        .read_api_key_for_generation_at("openai", t0)
        .expect_err("persistent concurrent epoch drift must return StaleState");
    assert_eq!(drift_err.code, AppErrorCode::StaleState);
    assert_eq!(drift_backend.get_calls(), MAX_READ_EPOCH_RETRIES + 1);
}

#[test]
fn per_account_mutations_serialize_backend_io_and_state_publication() {
    let backend = Arc::new(MockKeychainBackend::new());
    let set_enter = Arc::new(Barrier::new(2));
    let set_resume = Arc::new(Barrier::new(2));
    backend.set_set_barriers(Arc::clone(&set_enter), Arc::clone(&set_resume));

    let manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));

    let set_mgr = Arc::clone(&manager);
    let set_thread = std::thread::spawn(move || {
        set_mgr
            .set_api_key("OpenAI", SecretString::new("sk-serialized-key-111111"))
            .unwrap();
    });

    // 等待 set_api_key 持有账号写锁并进入后端调用后，再并发发起同账号 clear_api_key
    set_enter.wait();

    let clear_mgr = Arc::clone(&manager);
    let clear_thread = std::thread::spawn(move || {
        clear_mgr.clear_api_key("openai").unwrap();
    });

    // 给 clear_thread 短暂调度窗口，验证其在账号写锁前排队，未抢跑删除
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(backend.delete_calls(), 0);

    set_resume.wait();
    set_thread.join().unwrap();
    clear_thread.join().unwrap();

    // 后发的 clear 在 set 完整发布后顺序执行：系统后端与内存已配置状态 100% 一致
    assert_eq!(backend.set_calls(), 1);
    assert_eq!(backend.delete_calls(), 1);
    assert!(!backend.has_entry(KEYCHAIN_SERVICE, "openai"));
    assert!(!manager.is_configured("openai").unwrap());
}

#[test]
fn cross_instance_restart_recovers_metadata_zero_read_guards_endpoint_and_cleans_stale_entry() {
    let app_data = platform::ExclusiveTempDir::new("turret-keychain-meta-restart")
        .expect("create isolated metadata dir");
    let meta_file_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
    let backend = Arc::new(MockKeychainBackend::new());
    let secret_plain = "sk-persisted-across-restart-99";
    let private_url = "https://private.gateway.example:8443/v1/";
    let expected_fp = "https://private.gateway.example:8443/v1/chat/completions";

    // 1. 首个 KeychainManager 实例绑定私有端点保存密钥后销毁（模拟进程退出），持久化非敏感元数据文件绝不含明文密钥
    {
        let first_instance = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        let fp = first_instance
            .set_api_key_for_endpoint("default", SecretString::new(secret_plain), private_url)
            .expect("first instance must save secret with bound endpoint");
        assert_eq!(fp, expected_fp);
        assert!(first_instance.is_configured("default").unwrap());
        assert_eq!(
            first_instance
                .bound_endpoint_fingerprint("default")
                .unwrap(),
            Some(expected_fp.to_string())
        );
        assert_eq!(backend.get_calls(), 0);
    }

    let raw_meta_json =
        fs::read_to_string(&meta_file_path).expect("metadata file must exist on disk");
    assert!(!raw_meta_json.contains(secret_plain));
    assert!(raw_meta_json.contains(expected_fp));

    // 2. 重启后的全新 KeychainManager 实例：构造与打开设置查询状态严格 0 次调用 get_secret()，直接从非敏感元数据恢复配置态与绑定端点
    let restarted = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert_eq!(backend.get_calls(), 0);
    assert!(restarted.is_configured("default").unwrap());
    assert!(restarted.has_secret_configured("DEFAULT").unwrap());
    assert_eq!(
        restarted.secret_metadata("default").unwrap(),
        SecretAccountMetadata {
            configured: true,
            bound_endpoint_fingerprint: Some(expected_fp.to_string()),
        }
    );
    assert!(!restarted.is_configured("missing-acct").unwrap());
    assert_eq!(backend.get_calls(), 0);
    assert_eq!(restarted.cached_account_count(), 0);

    // 3. 端点绑定硬护栏：若目标端点回落默认 https://api.openai.com/v1，拒绝生成且 0 次调用 get_secret()
    let mismatch_err = restarted
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect_err("endpoint mismatch must be rejected before reading keychain");
    assert_eq!(mismatch_err.code, AppErrorCode::AuthFailed);
    assert!(!mismatch_err.retryable);
    assert_eq!(
        mismatch_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_endpoint_binding_mismatch")
    );
    assert_eq!(backend.get_calls(), 0);

    // 4. 端点匹配（含大小写与尾斜杠等价变体）实际触发生成：首次才按需调用 1 次 get_secret() 并写入短期缓存
    let recovered = restarted
        .resolve_api_key_for_endpoint("default", "https://PRIVATE.GATEWAY.EXAMPLE:8443/v1")
        .expect("matching endpoint must read persisted secret on demand");
    assert_eq!(recovered.expose_secret(), secret_plain);
    assert_eq!(backend.get_calls(), 1);
    assert_eq!(restarted.cached_account_count(), 1);

    // 二次生成命中缓存，不再访问底层系统钥匙串
    let cached = restarted
        .resolve_api_key_for_endpoint("default", private_url)
        .expect("second generation must hit memory cache");
    assert_eq!(cached.expose_secret(), secret_plain);
    assert_eq!(backend.get_calls(), 1);

    // 5. 模拟外部从系统钥匙串删除密钥后重启：启动查询仍 0 次读取，首次生成返回清晰未配置错误并自愈清理内存与磁盘陈旧元数据
    backend.delete_secret(KEYCHAIN_SERVICE, "default").unwrap();
    let after_external_delete = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(after_external_delete.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 1);

    let missing_err = after_external_delete
        .resolve_api_key_for_endpoint("default", private_url)
        .expect_err("externally deleted keychain entry must return AuthFailed");
    assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("keychain_missing")
    );
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("staleMetadataCleared"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(backend.get_calls(), 2);
    assert!(!after_external_delete.is_configured("default").unwrap());
    assert_eq!(
        after_external_delete
            .bound_endpoint_fingerprint("default")
            .unwrap(),
        None
    );

    // 再次重启确认磁盘上的陈旧元数据已被彻底清理（且仍 0 次调用 get_secret()）
    let restarted_after_cleanup = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(!restarted_after_cleanup.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 2);

    // 6. 实际生成读取遇到 AccessDenied 与 Unavailable 必须映射为对应结构化错误且不误清元数据
    restarted_after_cleanup
        .set_api_key_for_endpoint("default", SecretString::new(secret_plain), private_url)
        .unwrap();
    backend.set_forced_get_error(Some(KeychainBackendError::AccessDenied(
        "os_status=-25308".to_string(),
    )));
    let denied_err = restarted_after_cleanup
        .resolve_api_key_for_endpoint("default", private_url)
        .expect_err("AccessDenied must propagate as AuthFailed");
    assert_eq!(denied_err.code, AppErrorCode::AuthFailed);
    assert!(serde_json::to_string(&denied_err)
        .unwrap()
        .contains("category=AccessDenied"));
    assert!(restarted_after_cleanup.is_configured("default").unwrap());

    backend.set_forced_get_error(Some(KeychainBackendError::Unavailable(
        "os_status=-25291".to_string(),
    )));
    let unavail_err = restarted_after_cleanup
        .resolve_api_key_for_endpoint("default", private_url)
        .expect_err("Unavailable must propagate as IoError");
    assert_eq!(unavail_err.code, AppErrorCode::IoError);
    assert!(unavail_err.message.contains("category=Unavailable"));
    backend.set_forced_get_error(None);

    // 7. 清除密钥同步移除持久化元数据；重启实例查询返回 false 且 0 次调用 get_secret()
    let calls_before_clear = backend.get_calls();
    restarted_after_cleanup.clear_api_key("default").unwrap();
    let after_clear = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(!after_clear.is_configured("default").unwrap());
    assert_eq!(
        after_clear.bound_endpoint_fingerprint("default").unwrap(),
        None
    );
    assert_eq!(backend.get_calls(), calls_before_clear);

    // 8. 损坏元数据文件安全回退未配置，严格 0 次调用 get_secret()
    fs::write(&meta_file_path, b"{corrupt json!!!").expect("corrupt metadata file");
    let after_corrupt = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(!after_corrupt.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), calls_before_clear);
}

#[test]
fn unbound_credentials_are_rejected_with_zero_keychain_reads_until_bound() {
    let app_data = platform::ExclusiveTempDir::new("turret-keychain-unbound-reject")
        .expect("create isolated metadata dir");
    let backend = Arc::new(MockKeychainBackend::new());
    let manager = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );

    // 1. 未配置且未绑定账号直接触发绑定校验与读取：严格拒绝且 0 次 get_secret()
    let unconfigured_err = manager
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect_err("unconfigured unbound account must be rejected");
    assert_eq!(unconfigured_err.code, AppErrorCode::AuthFailed);
    assert!(!unconfigured_err.retryable);
    assert_eq!(
        unconfigured_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_endpoint_binding_missing")
    );
    assert_eq!(
        unconfigured_err
            .details
            .as_ref()
            .and_then(|d| d.get("configured"))
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    assert_eq!(backend.get_calls(), 0);

    // 2. 已配置但未绑定端点的旧凭据（set_api_key 无端点 + 重启磁盘旧元数据恢复）：
    // 查询状态保持 configured=true 且 0 次 get_secret()，但任何目标端点生成一律拒绝
    manager
        .set_api_key("default", SecretString::new("sk-legacy-unbound-secret-42"))
        .expect("legacy unbound set_api_key succeeds without binding");
    assert!(manager.is_configured("default").unwrap());
    assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
    assert_eq!(backend.get_calls(), 0);

    let restarted = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert_eq!(
        restarted.secret_metadata("default").unwrap(),
        SecretAccountMetadata {
            configured: true,
            bound_endpoint_fingerprint: None,
        }
    );
    assert_eq!(backend.get_calls(), 0);

    for target in [
        "https://api.openai.com/v1",
        "https://private.corp.example/v1",
    ] {
        let err = restarted
            .resolve_api_key_for_endpoint("default", target)
            .expect_err("configured but unbound secret must be rejected");
        assert_eq!(err.code, AppErrorCode::AuthFailed);
        assert!(!err.retryable);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_missing")
        );
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("configured"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("hasBoundEndpoint"))
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
    }
    assert_eq!(
        backend.get_calls(),
        0,
        "rejecting unbound credentials must perform strictly 0 OS keychain get_secret calls"
    );

    // 3. 重新保存密钥并建立端点绑定后，仅匹配端点允许生成且首次按需读取 1 次
    let private_url = "https://private.corp.example/v1";
    restarted
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-bound-after-resave-99"),
            private_url,
        )
        .expect("re-save key with explicit endpoint binding");
    let resolved = restarted
        .resolve_api_key_for_endpoint("default", private_url)
        .expect("bound matching endpoint must succeed");
    assert_eq!(resolved.expose_secret(), "sk-bound-after-resave-99");
    assert_eq!(backend.get_calls(), 1);

    let mismatch = restarted
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect_err("mismatched endpoint after binding must still be rejected");
    assert_eq!(mismatch.code, AppErrorCode::AuthFailed);
    assert_eq!(
        mismatch
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_endpoint_binding_mismatch")
    );
    assert_eq!(backend.get_calls(), 1);
}

#[test]
fn credential_update_metadata_or_backend_failure_remains_fail_closed_across_restart() {
    let app_data = platform::ExclusiveTempDir::new("turret-keychain-update-fail-closed")
        .expect("create isolated metadata dir");
    let meta_file_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
    let backend = Arc::new(MockKeychainBackend::new());
    let manager = Arc::new(KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    ));

    let url_a = "https://endpoint-a.example.test/v1";
    let url_b = "https://endpoint-b.example.test/v1";

    // 先建立端点 A 有效绑定并填充短期内存缓存
    manager
        .set_api_key_for_endpoint("default", SecretString::new("sk-endpoint-a-old"), url_a)
        .expect("initial bind to endpoint A");
    let initial = manager
        .resolve_api_key_for_endpoint("default", url_a)
        .expect("read initial endpoint A key");
    assert_eq!(initial.expose_secret(), "sk-endpoint-a-old");
    assert_eq!(backend.get_calls(), 1);
    assert_eq!(manager.cached_account_count(), 1);

    // 1. 阶段 2 系统凭据写失败：必须清空内存缓存、配置态、绑定及磁盘旧绑定，后续生成必拒
    backend.set_forced_set_error(Some(KeychainBackendError::AccessDenied(
        "os_status=-25308".to_string(),
    )));
    let backend_fail_err = manager
        .set_api_key_for_endpoint("default", SecretString::new("sk-endpoint-b-new"), url_b)
        .expect_err("backend set_secret failure must propagate");
    assert_eq!(backend_fail_err.code, AppErrorCode::AuthFailed);
    backend.set_forced_set_error(None);

    assert!(!manager.is_configured("default").unwrap());
    assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
    assert_eq!(manager.cached_account_count(), 0);
    for target in [url_a, url_b] {
        let err = manager
            .resolve_api_key_for_endpoint("default", target)
            .expect_err("generation after backend update failure must be blocked");
        assert_eq!(err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_missing")
        );
    }
    assert_eq!(backend.get_calls(), 1);

    let restarted_after_backend_fail = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(!restarted_after_backend_fail
        .is_configured("default")
        .unwrap());
    assert_eq!(
        restarted_after_backend_fail
            .bound_endpoint_fingerprint("default")
            .unwrap(),
        None
    );

    // 2. 阶段 2 系统凭据写成功，但阶段 3 最终元数据持久化失败：
    // 即使系统钥匙串已写入端点 B 新密钥，阶段 1 已擦除旧磁盘绑定且阶段 3 失败撤销内存态，绝不放行向 A 或 B 生成
    manager
        .set_api_key_for_endpoint("default", SecretString::new("sk-endpoint-a-v2"), url_a)
        .expect("re-establish endpoint A binding");
    let cached_a = manager
        .resolve_api_key_for_endpoint("default", url_a)
        .expect("warm cache for endpoint A");
    assert_eq!(cached_a.expose_secret(), "sk-endpoint-a-v2");
    assert_eq!(backend.get_calls(), 2);
    assert_eq!(manager.cached_account_count(), 1);

    let set_enter = Arc::new(Barrier::new(2));
    let set_resume = Arc::new(Barrier::new(2));
    backend.set_set_barriers(Arc::clone(&set_enter), Arc::clone(&set_resume));

    let update_mgr = Arc::clone(&manager);
    let update_thread = std::thread::spawn(move || {
        update_mgr.set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-endpoint-b-partial-commit"),
            url_b,
        )
    });

    // 等待进入阶段 2（此时阶段 1 已清空内存与磁盘旧绑定）
    set_enter.wait();
    let disk_during_stage2 =
        fs::read_to_string(&meta_file_path).expect("metadata file exists during stage 2");
    assert!(
        !disk_during_stage2.contains("endpoint-a.example.test"),
        "stage 1 must revoke old disk binding before writing new OS secret"
    );
    // 用同名目录替换元数据文件，触发阶段 3 真实磁盘 I/O 失败
    fs::remove_file(&meta_file_path).expect("remove metadata file before fault injection");
    fs::create_dir(&meta_file_path).expect("create blocking directory at metadata path");
    set_resume.wait();

    let meta_fail_err = update_thread
        .join()
        .unwrap()
        .expect_err("stage 3 metadata write failure must return IoError");
    assert_eq!(meta_fail_err.code, AppErrorCode::IoError);

    // 内存处于严格 fail-closed 不可生成态，且绝不再调用 get_secret()
    assert!(!manager.is_configured("default").unwrap());
    assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
    assert_eq!(manager.cached_account_count(), 0);
    for target in [url_a, url_b] {
        let err = manager
            .resolve_api_key_for_endpoint("default", target)
            .expect_err("generation after stage 3 metadata write failure must be blocked");
        assert_eq!(err.code, AppErrorCode::AuthFailed);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_missing")
        );
    }
    assert_eq!(backend.get_calls(), 2);

    // 移除故障目录模拟磁盘恢复后重启：仍处于未绑定/不可生成态，直至用户重新保存建立绑定
    fs::remove_dir(&meta_file_path).expect("remove blocking directory");
    let restarted_after_meta_fail = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(!restarted_after_meta_fail.is_configured("default").unwrap());
    assert_eq!(
        restarted_after_meta_fail
            .resolve_api_key_for_endpoint("default", url_a)
            .expect_err("restarted instance after failed metadata write must block endpoint A")
            .code,
        AppErrorCode::AuthFailed
    );
    assert_eq!(
        restarted_after_meta_fail
            .resolve_api_key_for_endpoint("default", url_b)
            .expect_err("restarted instance after failed metadata write must block endpoint B")
            .code,
        AppErrorCode::AuthFailed
    );
    assert_eq!(backend.get_calls(), 2);

    // 重新正常保存绑定到端点 B 后恢复可用，仅端点 B 放行
    restarted_after_meta_fail
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-endpoint-b-recovered"),
            url_b,
        )
        .expect("re-save to endpoint B after recovery must succeed");
    let recovered = restarted_after_meta_fail
        .resolve_api_key_for_endpoint("default", url_b)
        .expect("endpoint B generation must succeed after clean re-save");
    assert_eq!(recovered.expose_secret(), "sk-endpoint-b-recovered");
    assert_eq!(backend.get_calls(), 3);
}

#[test]
fn production_metadata_init_failure_blocks_save_until_rebound_and_preserves_atomic_isolated_switch()
{
    let app_data = platform::ExclusiveTempDir::new("turret-p1-09-meta-init-fail")
        .expect("create isolated test dir");
    let meta_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
    let url_a = "https://prod-a.example.test/v1";
    let url_b = "https://prod-b.example.test/v1";
    let expected_fp_a = "https://prod-a.example.test/v1/chat/completions";
    let expected_fp_b = "https://prod-b.example.test/v1/chat/completions";

    // 1. 制造生产启动读取 AI 元数据发生 I/O 失败（同名阻塞目录跨平台稳定触发读取失败）
    fs::create_dir(&meta_path).expect("create blocking directory at metadata file path");

    let backend = Arc::new(MockKeychainBackend::new());
    let manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    // 模拟 setup_tauri_app_core() 调用 configure_metadata_dir 失败后继续运行的生产场景
    let init_err = manager
        .configure_metadata_dir(app_data.path())
        .expect_err("configure_metadata_dir must fail on metadata I/O error");
    assert_eq!(init_err.code, AppErrorCode::IoError);
    assert_eq!(manager.metadata_path(), None);
    assert!(!manager.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 0);

    // 2. 初始化失败后，后续保存 API Key 必须明确返回错误：绝不静默跳过元数据落盘、绝不提前写入底层凭据、绝不发布已配置态
    let save_err = manager
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-blocked-on-init-fail"),
            url_b,
        )
        .expect_err("saving API key after metadata init failure must fail closed");
    assert_eq!(save_err.code, AppErrorCode::IoError);
    assert_eq!(
        save_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_metadata_init_failed")
    );
    assert_eq!(
        backend.set_calls(),
        0,
        "failed metadata init must block save before mutating underlying keychain"
    );
    assert!(!manager.is_configured("default").unwrap());
    assert_eq!(manager.bound_endpoint_fingerprint("default").unwrap(), None);
    assert_eq!(manager.cached_account_count(), 0);

    let plain_save_err = manager
        .set_api_key("default", SecretString::new("sk-blocked-plain"))
        .expect_err("set_api_key must also fail closed when metadata init failed");
    assert_eq!(plain_save_err.code, AppErrorCode::IoError);
    assert_eq!(backend.set_calls(), 0);

    // 即使外部故障目录已移除，在重新绑定或重载元数据之前仍必须阻断保存，避免在未恢复历史元数据前静默覆盖
    fs::remove_dir(&meta_path).expect("remove blocking directory");
    let still_blocked_err = manager
        .set_api_key_for_endpoint("default", SecretString::new("sk-still-blocked"), url_b)
        .expect_err("save must remain blocked until metadata is rebound or reloaded");
    assert_eq!(still_blocked_err.code, AppErrorCode::IoError);
    assert_eq!(backend.set_calls(), 0);
    assert!(!manager.is_configured("default").unwrap());

    // 3. 修复后重新绑定（假设磁盘原本已有端点 A 历史元数据）：完整恢复旧绑定，且随后保存新密钥与重启恢复均正常
    let historical_json = serde_json::json!({
        "version": 1,
        "services": {
            KEYCHAIN_SERVICE: {
                "default": {
                    "configured": true,
                    "boundEndpointFingerprint": expected_fp_a,
                }
            }
        }
    });
    fs::write(
        &meta_path,
        serde_json::to_vec_pretty(&historical_json).expect("serialize historical metadata"),
    )
    .expect("write historical metadata");

    manager
        .configure_metadata_dir(app_data.path())
        .expect("rebind metadata dir after repair must succeed");
    assert_eq!(manager.metadata_path(), Some(meta_path.clone()));
    assert!(manager.is_configured("default").unwrap());
    assert_eq!(
        manager.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp_a.to_string())
    );

    let fp_b = manager
        .set_api_key_for_endpoint("default", SecretString::new("sk-prod-recovered-key"), url_b)
        .expect("save after rebind must succeed and persist metadata");
    assert_eq!(fp_b, expected_fp_b);
    assert_eq!(backend.set_calls(), 1);
    let persisted_raw = fs::read_to_string(&meta_path).expect("read persisted metadata");
    assert!(persisted_raw.contains(expected_fp_b));
    assert!(!persisted_raw.contains("sk-prod-recovered-key"));

    // 重启新实例验证零钥匙串读取恢复配置态与绑定端点，并按需读取最新密钥
    let restarted = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert_eq!(backend.get_calls(), 0);
    assert!(restarted.is_configured("default").unwrap());
    assert_eq!(
        restarted.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp_b.to_string())
    );
    let resolved = restarted
        .resolve_api_key_for_endpoint("default", url_b)
        .expect("restarted instance must resolve persisted key for endpoint B");
    assert_eq!(resolved.expose_secret(), "sk-prod-recovered-key");
    assert_eq!(backend.get_calls(), 1);

    // 4. with_backend_and_app_data_dir 构造期读取失败同样保留 InitFailed 阻断态，reload_metadata_from_disk 修复后可恢复
    let faulty_dir = app_data.path().join("faulty-ctor-dir");
    fs::create_dir_all(&faulty_dir).expect("create faulty ctor dir");
    let faulty_meta = faulty_dir.join(KEYCHAIN_METADATA_FILE_NAME);
    fs::create_dir(&faulty_meta).expect("create blocking dir for ctor test");
    let ctor_backend = Arc::new(MockKeychainBackend::new());
    let ctor_mgr = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&ctor_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        &faulty_dir,
    );
    assert_eq!(ctor_mgr.metadata_path(), None);
    let ctor_save_err = ctor_mgr
        .set_api_key_for_endpoint("default", SecretString::new("sk-ctor-blocked"), url_a)
        .expect_err("constructor init failure must block subsequent save");
    assert_eq!(ctor_save_err.code, AppErrorCode::IoError);
    assert_eq!(ctor_backend.set_calls(), 0);

    fs::remove_dir(&faulty_meta).expect("remove ctor blocking dir");
    ctor_mgr
        .reload_metadata_from_disk()
        .expect("reload_metadata_from_disk should recover after disk issue is fixed");
    assert_eq!(ctor_mgr.metadata_path(), Some(faulty_meta));
    ctor_mgr
        .set_api_key_for_endpoint("default", SecretString::new("sk-ctor-recovered"), url_a)
        .expect("save must succeed after reload recovery");
    assert_eq!(ctor_backend.set_calls(), 1);

    // 5. 纯内存管理器（从未请求持久化）保持正常可用
    let in_memory_backend = Arc::new(MockKeychainBackend::new());
    let in_memory_mgr = KeychainManager::with_backend(
        Arc::clone(&in_memory_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    assert_eq!(in_memory_mgr.metadata_path(), None);
    in_memory_mgr
        .set_api_key_for_endpoint("default", SecretString::new("sk-in-memory-ok"), url_a)
        .expect("pure in-memory manager must continue to allow saves");
    assert!(in_memory_mgr.is_configured("default").unwrap());
    assert_eq!(in_memory_backend.set_calls(), 1);

    // 6. 对照：configure_isolated_runtime 切换失败时，保持原有后端、元数据路径与内存状态完全不变
    let bad_iso_kc = app_data.path().join("bad-iso-kc");
    let bad_iso_app = app_data.path().join("bad-iso-app");
    fs::create_dir_all(&bad_iso_kc).expect("create bad iso kc dir");
    fs::create_dir_all(&bad_iso_app).expect("create bad iso app dir");
    fs::create_dir(bad_iso_app.join(KEYCHAIN_METADATA_FILE_NAME))
        .expect("create blocking dir in bad iso app-data");

    let switch_err = restarted
        .configure_isolated_runtime(&bad_iso_kc, &bad_iso_app)
        .expect_err("configure_isolated_runtime must fail on unreadable metadata");
    assert_eq!(switch_err.code, AppErrorCode::IoError);
    assert_eq!(
        restarted.metadata_path(),
        Some(meta_path.clone()),
        "failed isolated switch must keep original bound metadata_path intact"
    );
    assert!(restarted.is_configured("default").unwrap());
    assert_eq!(
        restarted.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp_b.to_string())
    );
    restarted
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-after-failed-switch"),
            url_a,
        )
        .expect("original bound manager must remain functional after failed isolated switch");
    assert_eq!(
        restarted.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp_a.to_string())
    );
}

#[test]
fn production_metadata_init_failure_blocks_clear_without_side_effects() {
    let app_data = platform::ExclusiveTempDir::new("turret-p1-09-clear-init-fail")
        .expect("create isolated test dir");
    let meta_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
    let url_a = "https://prod-clear-a.example.test/v1";
    let expected_fp_a = "https://prod-clear-a.example.test/v1/chat/completions";
    let preexisting_secret = "sk-preexisting-clear-guard-42";

    // 1. 预置底层旧凭据，并在元数据路径制造读取 I/O 失败（同名阻塞目录）
    fs::create_dir(&meta_path).expect("create blocking directory at metadata file path");
    let backend = Arc::new(MockKeychainBackend::new());
    backend.insert_raw(KEYCHAIN_SERVICE, "default", preexisting_secret);

    let manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    let init_err = manager
        .configure_metadata_dir(app_data.path())
        .expect_err("configure_metadata_dir must fail on metadata I/O error");
    assert_eq!(init_err.code, AppErrorCode::IoError);
    assert_eq!(manager.metadata_path(), None);
    assert_eq!(backend.get_calls(), 0);

    // 2. 初始化失败状态下调用 clear_api_key：必须前置阻断、零副作用（不删旧凭据、不改内存态、不推进账号代际）
    let clear_err = manager
        .clear_api_key("default")
        .expect_err("clear_api_key after metadata init failure must fail closed");
    assert_eq!(clear_err.code, AppErrorCode::IoError);
    assert_eq!(
        clear_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_metadata_init_failed")
    );
    assert_eq!(
        backend.delete_calls(),
        0,
        "InitFailed clear_api_key must not call backend delete_secret"
    );
    assert!(
        backend.has_entry(KEYCHAIN_SERVICE, "default"),
        "preexisting secret must remain intact in backend when clear_api_key is blocked"
    );
    assert!(!manager.is_configured("default").unwrap());
    {
        let state = manager.lock_state();
        assert_eq!(state.mutation_epoch, 0);
        assert!(state.account_epoch.is_empty());
        assert!(state.cleared_at_epoch.is_empty());
    }

    // 即使移除阻塞目录，在重新绑定元数据前仍保持阻断且零副作用
    fs::remove_dir(&meta_path).expect("remove blocking directory");
    let still_blocked = manager
        .clear_api_key("default")
        .expect_err("clear_api_key must remain blocked until metadata is rebound or reloaded");
    assert_eq!(still_blocked.code, AppErrorCode::IoError);
    assert_eq!(
        still_blocked
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_metadata_init_failed")
    );
    assert_eq!(backend.delete_calls(), 0);
    assert!(backend.has_entry(KEYCHAIN_SERVICE, "default"));

    // 3. 写入历史元数据并重新绑定：因此前未推进账号代际，历史绑定与旧凭据可完整恢复
    let historical_json = serde_json::json!({
        "version": 1,
        "services": {
            KEYCHAIN_SERVICE: {
                "default": {
                    "configured": true,
                    "boundEndpointFingerprint": expected_fp_a,
                }
            }
        }
    });
    fs::write(
        &meta_path,
        serde_json::to_vec_pretty(&historical_json).expect("serialize historical metadata"),
    )
    .expect("write historical metadata");

    manager
        .configure_metadata_dir(app_data.path())
        .expect("rebind metadata dir after repair must succeed");
    assert!(manager.is_configured("default").unwrap());
    assert_eq!(
        manager.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp_a.to_string())
    );
    let resolved = manager
        .resolve_api_key_for_endpoint("default", url_a)
        .expect("preexisting secret must still be readable after rebind");
    assert_eq!(resolved.expose_secret(), preexisting_secret);
    assert_eq!(backend.get_calls(), 1);
    assert_eq!(manager.cached_account_count(), 1);

    // 4. 对照：在已有内存配置态、绑定端点与短期缓存时，若重绑到故障目录进入 InitFailed，
    // clear_api_key 同样不得修改内存配置态、缓存或推进账号代际，且不删除底层凭据
    let faulty_dir = app_data.path().join("faulty-rebind-for-clear");
    fs::create_dir_all(&faulty_dir).expect("create faulty rebind dir");
    fs::create_dir(faulty_dir.join(KEYCHAIN_METADATA_FILE_NAME))
        .expect("create blocking dir in faulty rebind dir");
    let (epoch_before, account_epoch_before, cleared_before) = {
        let state = manager.lock_state();
        (
            state.mutation_epoch,
            state.account_epoch.get("default").copied(),
            state.cleared_at_epoch.get("default").copied(),
        )
    };

    let rebind_fail = manager
        .configure_metadata_dir(&faulty_dir)
        .expect_err("rebind to faulty dir must enter InitFailed");
    assert_eq!(rebind_fail.code, AppErrorCode::IoError);

    let blocked_with_mem = manager
        .clear_api_key("default")
        .expect_err("clear_api_key under InitFailed must preserve existing in-memory state");
    assert_eq!(blocked_with_mem.code, AppErrorCode::IoError);
    assert_eq!(
        blocked_with_mem
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_metadata_init_failed")
    );
    assert_eq!(backend.delete_calls(), 0);
    assert!(backend.has_entry(KEYCHAIN_SERVICE, "default"));
    assert!(manager.is_configured("default").unwrap());
    assert_eq!(
        manager.bound_endpoint_fingerprint("default").unwrap(),
        Some(expected_fp_a.to_string())
    );
    assert_eq!(manager.cached_account_count(), 1);
    {
        let state = manager.lock_state();
        assert_eq!(state.mutation_epoch, epoch_before);
        assert_eq!(
            state.account_epoch.get("default").copied(),
            account_epoch_before
        );
        assert_eq!(
            state.cleared_at_epoch.get("default").copied(),
            cleared_before
        );
    }

    // 5. 重新绑定回健康目录后，clear_api_key 恢复正常执行并清除底层凭据与元数据
    manager
        .configure_metadata_dir(app_data.path())
        .expect("rebind back to healthy dir must succeed");
    manager
        .clear_api_key("default")
        .expect("clear_api_key must succeed after recovery");
    assert_eq!(backend.delete_calls(), 1);
    assert!(!backend.has_entry(KEYCHAIN_SERVICE, "default"));
    assert!(!manager.is_configured("default").unwrap());
}

#[test]
fn keychain_production_submodules_reject_subprocess_artifacts_and_platform_cfg() {
    fn collect_production_rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .expect("read keychain module directory")
            .map(|entry| entry.expect("read keychain module entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.is_dir() {
                if name != "tests" {
                    collect_production_rust_files(&path, out);
                }
            } else if name != "tests.rs"
                && path.extension().and_then(|ext| ext.to_str()) == Some("rs")
            {
                out.push(path);
            }
        }
    }

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut production_files = vec![manifest_dir.join("src/ai/keychain.rs")];
    let mut submodule_files = Vec::new();
    collect_production_rust_files(&manifest_dir.join("src/ai/keychain"), &mut submodule_files);
    assert!(
        !submodule_files.is_empty(),
        "expected production Rust submodules under src/ai/keychain"
    );
    production_files.extend(submodule_files);

    let forbidden_artifacts = [
        "std::process::Command",
        "Command::new",
        "powershell.exe",
        "/usr/bin/security",
        "secret-tool",
        "TrailingArg",
        "SecretDelivery",
        "OsKeychainCommandSpec",
        "build_windows_powershell_script",
    ];
    let forbidden_cfgs = [
        concat!("#[", "cfg(target_os"),
        concat!("#[", "cfg(windows"),
        concat!("#[", "cfg(unix"),
    ];
    assert!(!forbidden_artifacts.is_empty());
    assert!(!forbidden_cfgs.is_empty());
    for path in &production_files {
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        assert!(
            !source.is_empty(),
            "production source {} must not be empty",
            path.display()
        );
        for forbidden in forbidden_artifacts {
            assert!(
                !source.contains(forbidden),
                "{} must not contain subprocess artifact {forbidden:?}",
                path.display()
            );
        }
        for forbidden_cfg in forbidden_cfgs {
            assert!(
                !source.contains(forbidden_cfg),
                "{} must not contain platform cfg {forbidden_cfg:?}",
                path.display()
            );
        }
    }
}
