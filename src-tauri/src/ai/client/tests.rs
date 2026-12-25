use super::*;

use std::net::TcpListener;
use std::sync::atomic::AtomicUsize;
use std::sync::Barrier;

use crate::ai::keychain::{KeychainBackend, KeychainBackendError, DEFAULT_SECRET_CACHE_TTL};
use crate::ipc::{AiCommitMode, AppErrorCode};

/// 离线内存密钥后端（供单测验证按需读取与脱敏，绝不触碰真实系统钥匙串）
struct MemoryKeychainBackend {
    entries: Mutex<HashMap<(String, String), SecretString>>,
    get_calls: AtomicUsize,
}

impl MemoryKeychainBackend {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            get_calls: AtomicUsize::new(0),
        }
    }

    fn get_calls(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for MemoryKeychainBackend {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        let mut guard = self.entries.lock().unwrap();
        guard.insert((service.to_string(), account.to_string()), secret.clone());
        Ok(())
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        let guard = self.entries.lock().unwrap();
        guard
            .get(&(service.to_string(), account.to_string()))
            .cloned()
            .ok_or(KeychainBackendError::NotFound)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        let mut guard = self.entries.lock().unwrap();
        guard
            .remove(&(service.to_string(), account.to_string()))
            .map(|_| ())
            .ok_or(KeychainBackendError::NotFound)
    }
}

fn sample_context() -> AiCommitContext {
    AiCommitContext {
        commit_mode: AiCommitMode::Normal,
        base_ref_label: "HEAD".to_string(),
        base_oid: Some("1111111111111111111111111111111111111111".to_string()),
        snapshot_id: "snap-1".to_string(),
        index_version: 3,
        files: Vec::new(),
        recent_commit_titles: Vec::new(),
        stat_summary: " src/main.rs | 2 ++".to_string(),
        diff_body: "+println!(\"hi\");".to_string(),
        total_chars: 32,
        truncated: false,
        prompt_text: "Staged changes:\nsrc/main.rs (+2/-0)".to_string(),
    }
}

fn sample_identity() -> AiStreamIdentity {
    AiStreamIdentity {
        request_id: "req-10d3-1".to_string(),
        operation_id: "op-10d3-1".to_string(),
        repo_id: "repo-1".to_string(),
        index_version: 3,
        draft_revision: 1,
    }
}

fn read_request_until_end(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).expect("read mock request headers");
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = header_text
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let body_start = (header_end + 4).min(buf.len());
    while buf.len() < body_start + content_len {
        let n = stream.read(&mut tmp).expect("read mock request body");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// 严格校验对端已在时限内明确断连（P2-09：绝不将 `TimedOut` / `WouldBlock` 伪判为正常断连）
fn assert_peer_disconnected(stream: &mut TcpStream, timeout: Duration, context: &str) {
    let _ = stream.set_read_timeout(Some(timeout));
    let mut probe = [0u8; 16];
    let started = Instant::now();
    let res = stream.read(&mut probe);
    let elapsed = started.elapsed();
    match res {
        Ok(0) => {}
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted
            ) => {}
        Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            panic!("{context}: 客户端未在 {timeout:?} 内释放连接（收到超时错误: {err}）");
        }
        other => {
            panic!(
                "{context}: 预期明确断连 (EOF/ConnectionReset/BrokenPipe/ConnectionAborted)，实际收到: {other:?}"
            );
        }
    }
    assert!(
        elapsed < timeout,
        "{context}: 客户端断连耗时超出上限 ({elapsed:?} >= {timeout:?})"
    );
}

/// 模拟 `curl -K -` 双引号配置值解转义（用于验证 `build_https_curl_stdin_config` 无损往返）
fn unescape_curl_config_quoted(quoted: &str) -> String {
    let inner = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .expect("curl config value must be double-quoted");
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next().expect("dangling escape in curl config") {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[test]
fn normalize_chat_completions_url_handles_all_valid_and_invalid_combinations() {
    let cases = [
        (
            "http://127.0.0.1:8080",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "http://127.0.0.1:8080/",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "  http://127.0.0.1:8080///  ",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "http://127.0.0.1:8080/v1",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "http://127.0.0.1:8080/v1/",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "http://127.0.0.1:8080/v1/chat/completions",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "http://127.0.0.1:8080/v1/chat/completions/",
            "http://127.0.0.1:8080/v1/chat/completions",
        ),
        (
            "http://127.0.1.9:11434/v1",
            "http://127.0.1.9:11434/v1/chat/completions",
        ),
        (
            "http://localhost:11434/v1/",
            "http://localhost:11434/v1/chat/completions",
        ),
        (
            "http://LOCALHOST:11434",
            "http://LOCALHOST:11434/v1/chat/completions",
        ),
        (
            "http://[::1]:8080/v1/",
            "http://[::1]:8080/v1/chat/completions",
        ),
        (
            "https://proxy.example.com/openai/",
            "https://proxy.example.com/openai/v1/chat/completions",
        ),
        (
            "https://proxy.example.com/openai/v1/",
            "https://proxy.example.com/openai/v1/chat/completions",
        ),
        (
            "https://proxy.example.com/openai/v1/chat/completions",
            "https://proxy.example.com/openai/v1/chat/completions",
        ),
        (
            "HTTPS://proxy.example.com/openai//v1///",
            "https://proxy.example.com/openai/v1/chat/completions",
        ),
        (
            "https://proxy.example.com/openai/v10/",
            "https://proxy.example.com/openai/v10/v1/chat/completions",
        ),
        (
            "https://proxy.example.com/custom/chat/completions/",
            "https://proxy.example.com/custom/chat/completions",
        ),
    ];

    for (input, expected) in cases {
        let actual = normalize_chat_completions_url(input)
            .unwrap_or_else(|err| panic!("expected valid url for {input:?}, got {err}"));
        assert_eq!(actual, expected, "mismatch for input {input:?}");
        assert!(!actual.contains("/v1/v1"), "duplicate /v1 in {actual}");
        let after_scheme = actual.split_once("://").map(|(_, rest)| rest).unwrap_or("");
        assert!(!after_scheme.contains("//"), "duplicate // in {actual}");
    }

    // 严格拒绝空串、query、fragment、userinfo、花括号、非 IPv6 方括号、端口 0、控制字符及默认远程明文 HTTP
    let invalid_cases = [
        "",
        "   ",
        "127.0.0.1:8080",
        "ftp://example.com/v1",
        "ws://example.com/v1",
        "http://",
        "https:///v1",
        "http://:8080/v1",
        "http://127.0.0.1:0/v1",
        "https://api.openai.com:0/v1",
        "http://127.0.0.1:abc/v1",
        "http://[::1/v1",
        "https://[not-ipv6]/v1",
        "https://api.openai.com/v1/[1-3]",
        "https://api.{a,b}.example.com/v1",
        "https://api.openai.com/{v1,v2}",
        "http://127.0.0.1:8080/v1 bad",
        "https://api.openai.com/v1\r\nX-Test: 1",
        "\thttps://api.openai.com/v1",
        "https://api.openai.com/v1#frag",
        "https://api.openai.com/v1?api_key=sk-test",
        "https://proxy.example.com/v1/?api-version=2024-06-01",
        "https://user:secret@api.openai.com/v1",
        "https://@api.openai.com/v1",
        "http://api.openai.com/v1",
        "http://192.168.1.10:8080/v1",
        "http://0.0.0.0:8080/v1",
        "http://[fe80::1]:8080/v1",
        "http://127.1/v1",
        "https://api.openai.com/v1\\evil",
    ];

    for bad in invalid_cases {
        let err = match normalize_chat_completions_url(bad) {
            Ok(url) => panic!("expected InvalidInput for {bad:?}, got Ok({url:?})"),
            Err(err) => err,
        };
        assert_eq!(err.code, AppErrorCode::InvalidInput, "input: {bad:?}");
    }

    // 显式允许远程明文 HTTP 时仅放行合法远程 http://，仍拒绝 query / fragment / userinfo / 花括号
    let remote_allowed = parse_and_normalize_endpoint("http://remote.example.com:8080/v1/", true)
        .expect("explicit allow_insecure_remote_http must permit remote http");
    assert_eq!(
        remote_allowed.full_url,
        "http://remote.example.com:8080/v1/chat/completions"
    );
    assert!(parse_and_normalize_endpoint("http://remote.example.com/v1?key=1", true).is_err());
    assert!(parse_and_normalize_endpoint("http://remote.example.com/{a,b}", true).is_err());
}

#[test]
fn normalize_chat_completions_url_rejects_multilayer_encoded_and_matrix_credentials() {
    assert_eq!(MAX_BASE_URL_PERCENT_DECODE_ROUNDS, 16);
    assert!(BASE_URL_CREDENTIAL_KEYS.contains(&"credentials"));
    assert!(BASE_URL_CREDENTIAL_KEYS.contains(&"credential"));

    // 构造超 16 轮仍未收敛到不动点的深层百分号编码向量（17 轮编码）
    let nested_17_plain_a = format!("https://example.test/v1/{}61", "%25".repeat(16));
    let nested_17_api_key = format!("https://example.test/v1/api_{}6Bey=demo", "%25".repeat(16));
    let nested_17_non_ascii = format!("https://example.test/v1/{}E4", "%25".repeat(16));
    let nested_16_api_key = format!("https://example.test/v1/api_{}6Bey=demo", "%25".repeat(15));

    // 覆盖原始路径参数、凭据键编码（含 5 层 /api_%252525256Bey=demo 与 /credentials=demo）、
    // 16 轮内暴露凭据、超 16 轮未收敛编码与非法/不完整百分号序列
    let malicious_urls = [
        "https://example.test/v1;api_key=demo",
        "https://example.test/v1;API_KEY=demo",
        "https://example.test/v1;token=demo",
        "https://example.test/v1;Token=demo",
        "https://example.test/v1;key=demo",
        "https://example.test/v1;secret=demo",
        "https://example.test/v1;credentials=demo",
        "https://example.test/v1/api_key=demo",
        "https://example.test/v1/credentials=demo",
        "https://example.test/v1/CREDENTIALS=demo",
        "https://example.test/v1/credential=demo",
        "https://example.test/credentials=demo",
        // P0-04 核心向量：5 层编码键名本身，经 5 轮迭代解码露出 /api_key=demo 并拒绝
        "https://example.test/api_%252525256Bey=demo",
        "https://example.test/v1/api_%252525256Bey=demo",
        "https://example.test/v1%3Bapi_key%3Ddemo",
        "https://example.test/v1%3bapi_key%3ddemo",
        "https://example.test/v1%253Bapi_key%253Ddemo",
        "https://example.test/v1%25253Bapi_key%25253Ddemo",
        "https://example.test/v1%25253bTOKEN%25253ddemo",
        "https://example.test/v1%2525253Bkey%2525253Ddemo",
        // 5 层编码分隔符
        "https://example.test/v1%252525253Bapi_key%252525253Ddemo",
        "https://example.test/v1%252525253fapi_key=demo",
        "https://example.test/v1%2525252523frag",
        "https://user%2525252540example.test/v1",
        // 6 层编码及孤立 %25 链（解码后暴露不完整百分号序列）
        "https://example.test/v1%25252525253Bapi_key%25252525253Ddemo",
        "https://example.test/v1%252525252525",
        // 非法与不完整百分号序列（原始及解码中间态）
        "https://example.test/v1%",
        "https://example.test/v1%2",
        "https://example.test/v1%2G",
        "https://example.test/v1%ZZ/chat",
        "https://example.test/v1%G0/chat",
        "https://example.test/v1/%25ZZ",
        "https://example.test/v1/%25",
        // 16 轮刚好露出的凭据键 & 超 16 轮未收敛到不动点的深层编码
        nested_16_api_key.as_str(),
        nested_17_plain_a.as_str(),
        nested_17_api_key.as_str(),
        nested_17_non_ascii.as_str(),
        // 多层编码控制字符与单层 %3F / %23 / %40
        "https://example.test/v1%3Fapi_key%3Ddemo",
        "https://example.test/v1%23frag",
        "https://user%40example.test/v1",
        "https://example.test/v1%25250Ainjected",
    ];

    for bad in malicious_urls {
        let err = normalize_chat_completions_url(bad).expect_err(&format!(
            "multilayer/matrix credential URL must fail: {bad}"
        ));
        assert_eq!(err.code, AppErrorCode::InvalidInput, "input: {bad}");

        let cfg = AiClientConfig {
            base_url: bad.to_string(),
            ..AiClientConfig::default()
        };
        assert_eq!(
            cfg.validate()
                .expect_err(&format!("AiClientConfig::validate must reject {bad}"))
                .code,
            AppErrorCode::InvalidInput,
            "config input: {bad}"
        );
    }

    // 合法含非 ASCII UTF-8 百分号编码路径与普通路径在第 1 轮即收敛放行
    assert_eq!(
        normalize_chat_completions_url("https://example.test/proxy/%E4%B8%AD%E6%96%87/v1")
            .expect("UTF-8 percent-encoded path must be permitted"),
        "https://example.test/proxy/%E4%B8%AD%E6%96%87/v1/chat/completions"
    );
    assert_eq!(
        normalize_chat_completions_url("https://example.test/tokens/v1")
            .expect("plain path segment containing 'tokens' without assignment must pass"),
        "https://example.test/tokens/v1/chat/completions"
    );
}

#[test]
fn normalize_endpoint_fingerprint_canonicalizes_host_default_port_ipv6_and_path() {
    let openai_variants = [
        "https://api.openai.com",
        "https://api.openai.com/",
        "https://API.OPENAI.COM/v1/",
        "https://api.openai.com:443/v1",
        "HTTPS://Api.OpenAI.Com:443/v1/chat/completions/",
    ];
    for variant in openai_variants {
        assert_eq!(
            normalize_endpoint_fingerprint(variant).expect("valid openai variant"),
            "https://api.openai.com/v1/chat/completions",
            "variant={variant}"
        );
    }

    assert_eq!(
        normalize_endpoint_fingerprint("http://LOCALHOST:80/v1/")
            .expect("loopback default port omitted"),
        "http://localhost/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint_fingerprint("http://LOCALHOST:11434/v1/")
            .expect("loopback non-default port preserved"),
        "http://localhost:11434/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint_fingerprint("http://[0:0:0:0:0:0:0:1]:8080/v1")
            .expect("ipv6 compressed"),
        "http://[::1]:8080/v1/chat/completions"
    );
    assert_ne!(
        normalize_endpoint_fingerprint("https://private.corp.example/v1").unwrap(),
        normalize_endpoint_fingerprint("https://api.openai.com/v1").unwrap()
    );
    assert_eq!(
        normalize_endpoint_fingerprint("http://remote.example.com/v1")
            .expect_err("remote plaintext http rejected by default")
            .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        normalize_endpoint_fingerprint_with_options("http://REMOTE.EXAMPLE.COM:80/v1", true)
            .expect("explicit remote http allowed"),
        "http://remote.example.com/v1/chat/completions"
    );
}

#[test]
fn stream_commit_message_rejects_endpoint_binding_mismatch_with_zero_keychain_reads() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-private-endpoint-secret-9999"),
            "https://private-gateway.example.test/v1",
        )
        .expect("bind key to private endpoint");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    let mismatched_cfg = AiClientConfig {
        base_url: format!("http://{addr}/v1"),
        ..AiClientConfig::default()
    };
    let mut frames = Vec::new();
    let err = rt
        .block_on(stream_commit_message(
            &mismatched_cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            10,
            |frame| frames.push(frame),
        ))
        .expect_err("mismatched target endpoint must be rejected before keychain read");

    assert_eq!(err.code, AppErrorCode::AuthFailed);
    assert!(!err.retryable);
    assert_eq!(
        err.details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_endpoint_binding_mismatch")
    );
    assert_eq!(backend.get_calls(), 0);
    assert!(listener.accept().is_err());
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        &frames[0],
        IpcStreamFrame::Failed { seq: 1, error, .. } if error.code == AppErrorCode::AuthFailed
    ));
}

#[test]
fn stream_commit_message_rejects_unbound_credentials_with_zero_keychain_reads() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    // 已配置但未绑定任何端点的旧凭据必须被 stream_commit_message 直接拒绝，严禁读取密钥或发起网络请求
    keychain
        .set_api_key("default", SecretString::new("sk-unbound-legacy-key-8888"))
        .expect("seed unbound legacy key");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    let cfg = AiClientConfig {
        base_url: format!("http://{addr}/v1"),
        ..AiClientConfig::default()
    };
    let mut frames = Vec::new();
    let err = rt
        .block_on(stream_commit_message(
            &cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            11,
            |frame| frames.push(frame),
        ))
        .expect_err("unbound credentials must be rejected before reading keychain");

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
    assert_eq!(backend.get_calls(), 0);
    assert!(listener.accept().is_err());
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        &frames[0],
        IpcStreamFrame::Failed { seq: 1, error, .. } if error.code == AppErrorCode::AuthFailed
    ));
}

#[test]
fn config_default_and_validation_enforces_required_constraints() {
    let cfg = AiClientConfig::default();
    assert!(!cfg.allow_insecure_remote_http);
    assert!(cfg.validate().is_ok());

    let mut remote_http_default = cfg.clone();
    remote_http_default.base_url = "http://remote.example.com/v1".to_string();
    assert_eq!(
        remote_http_default.validate().unwrap_err().code,
        AppErrorCode::InvalidInput
    );

    let mut remote_http_explicit = remote_http_default;
    remote_http_explicit.allow_insecure_remote_http = true;
    assert!(remote_http_explicit.validate().is_ok());

    let mut bad_model = cfg.clone();
    bad_model.model = "   ".to_string();
    assert_eq!(
        bad_model.validate().unwrap_err().code,
        AppErrorCode::InvalidInput
    );

    let mut bad_connect = cfg.clone();
    bad_connect.connect_timeout_ms = 0;
    assert_eq!(
        bad_connect.validate().unwrap_err().code,
        AppErrorCode::InvalidInput
    );

    let mut bad_idle = cfg.clone();
    bad_idle.idle_timeout_ms = 0;
    assert_eq!(
        bad_idle.validate().unwrap_err().code,
        AppErrorCode::InvalidInput
    );

    let mut bad_account = cfg;
    bad_account.keychain_account = "bad\naccount".to_string();
    assert_eq!(
        bad_account.validate().unwrap_err().code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn strip_outer_commit_fence_and_parse_commit_message_match_ts_parity_corpus() {
    assert_eq!(
        strip_outer_commit_fence("```gitcommit\nfeat: add client\n```"),
        "feat: add client"
    );
    assert_eq!(
        strip_outer_commit_fence(
            "\n\n  ```text  \r\nfeat: crlf\r\n\r\nline 1\r\nline 2\r\n  ```  \r\n"
        ),
        "feat: crlf\n\nline 1\nline 2"
    );
    assert_eq!(
        strip_outer_commit_fence("~~~gitcommit\rfeat: cr only\r\rbody\r~~~"),
        "feat: cr only\n\nbody"
    );
    assert_eq!(
        strip_outer_commit_fence("```\nfix: bare fence\n```"),
        "fix: bare fence"
    );
    assert_eq!(
        strip_outer_commit_fence(
            "```markdown\nfeat: nested\n\nExample:\n```rust\nlet x = 1;\n```\n```"
        ),
        "feat: nested\n\nExample:\n```rust\nlet x = 1;\n```"
    );
    assert_eq!(
        strip_outer_commit_fence("````markdown\nfeat: quad fence\n\n```\ncode\n```\n````"),
        "feat: quad fence\n\n```\ncode\n```"
    );

    // 未闭合围栏、内嵌未闭合、仅内部代码块、独立双代码块、单行或行内反引号均必须原样保留
    let unclosed = "```gitcommit\nfeat: still streaming";
    assert_eq!(strip_outer_commit_fence(unclosed), unclosed);

    let unclosed_outer = "```gitcommit\nfeat: outer open\n\n```rust\nlet x = 1;\n```";
    assert_eq!(strip_outer_commit_fence(unclosed_outer), unclosed_outer);

    let inner_only = "feat: keep code block\n\n```rust\nfn demo() {}\n```";
    assert_eq!(strip_outer_commit_fence(inner_only), inner_only);

    let two_blocks = "```rust\nfn a() {}\n```\n\nmiddle\n\n```rust\nfn b() {}\n```";
    assert_eq!(strip_outer_commit_fence(two_blocks), two_blocks);

    assert_eq!(strip_outer_commit_fence("```"), "```");
    assert_eq!(
        strip_outer_commit_fence("```inline```\nbody\n```"),
        "```inline```\nbody\n```"
    );

    // P2-04：仅消费标题与正文之间唯一 1 行约定空白分隔符，完整保留正文首尾空行与内部换行
    let raw_with_extra_blanks = "\r\n```gitcommit\r\n  feat(ai): stream commit drafts  \r\n\r\n\r\nFirst paragraph line 1.\r\nFirst paragraph line 2.\r\n\r\n```rust\r\n    let value = 42;\r\n```\r\n\r\n```\r\n";
    let parsed = parse_commit_message(raw_with_extra_blanks);
    assert_eq!(parsed.subject, "feat(ai): stream commit drafts");
    assert_eq!(
        parsed.body,
        "\nFirst paragraph line 1.\nFirst paragraph line 2.\n\n```rust\n    let value = 42;\n```\n"
    );

    // 标准单空行分隔符：消费该空行后得到干净正文
    let standard = "```gitcommit\nfeat(ai): standard\n\nLine 1\n\nLine 2\n```";
    let parsed_std = parse_commit_message(standard);
    assert_eq!(parsed_std.subject, "feat(ai): standard");
    assert_eq!(parsed_std.body, "Line 1\n\nLine 2");

    // 无空行直接跟正文时：不丢弃首行正文，并保留尾空行
    let no_sep = "feat(ai): compact\nBody line 1\n\n";
    let parsed_compact = parse_commit_message(no_sep);
    assert_eq!(parsed_compact.subject, "feat(ai): compact");
    assert_eq!(parsed_compact.body, "Body line 1\n\n");

    // 标题后全为空白行 -> body 为空
    let subject_only = parse_commit_message("\n  chore: single line  \n\n");
    assert_eq!(subject_only.subject, "chore: single line");
    assert!(subject_only.body.is_empty());

    let empty = parse_commit_message("   \n\r\n  ");
    assert!(empty.subject.is_empty());
    assert!(empty.body.is_empty());
}

#[test]
fn sse_incremental_decoder_handles_whatwg_cr_lf_crlf_event_boundaries_and_limits() {
    let payload = concat!(
        "\u{FEFF}: keep-alive comment\r\n",
        "event: message\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"feat: 支持中文与表情 🚀\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":\n",
        "data: {\"content\":\"\\n\\n详细说明 ✨\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\" 结尾\"}}]}\r\r",
        "data: [DONE]\r\n\r\n",
        ": trailing comment after done\n\n"
    );

    // 逐字节（1 byte）切分喂入，验证 BOM、多字节 UTF-8、\r\n、\n、独立 \r 与空行事件边界
    let mut decoder = SseIncrementalDecoder::new();
    let mut assembled = String::new();
    for byte in payload.as_bytes() {
        let chunks = decoder
            .feed_bytes(std::slice::from_ref(byte))
            .expect("valid byte stream must decode cleanly");
        for chunk in chunks {
            assert!(!chunk.contains('\u{FFFD}'));
            assembled.push_str(&chunk);
        }
    }
    let trailing = decoder.finish().expect("finish after [DONE] must succeed");
    assert!(trailing.is_empty());
    assert!(decoder.is_done());
    assert_eq!(assembled, "feat: 支持中文与表情 🚀\n\n详细说明 ✨ 结尾");

    // P1-17：data 在前、event: error 在后，空行前绝不提前消费 data，空行时必须报错
    let mut reversed_err_decoder = SseIncrementalDecoder::new();
    let pre_blank = reversed_err_decoder
        .feed_bytes(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"must-not-emit\"}}]}\nevent: error\n",
        )
        .expect("must buffer until blank line");
    assert!(pre_blank.is_empty());
    let reversed_err = reversed_err_decoder.feed_bytes(b"\n").unwrap_err();
    assert_eq!(reversed_err.code, AppErrorCode::IoError);

    // 流结束时残留未闭合事件（缺少空行）必须返回错误
    let mut unclosed_event = SseIncrementalDecoder::new();
    assert!(unclosed_event
        .feed_bytes(b"data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n")
        .unwrap()
        .is_empty());
    assert_eq!(
        unclosed_event.finish().unwrap_err().code,
        AppErrorCode::IoError
    );

    // 流结束时残留截断 UTF-8 字节必须报错而非产生乱码
    let mut truncated = SseIncrementalDecoder::new();
    assert!(truncated.feed_bytes(&[0xE4, 0xB8]).unwrap().is_empty());
    let err = truncated.finish().unwrap_err();
    assert_eq!(err.code, AppErrorCode::SerializationError);

    // 流内返回 error 字段必须触发显式错误
    let mut err_decoder = SseIncrementalDecoder::new();
    let stream_err = err_decoder
        .feed_bytes(b"data: {\"error\":{\"message\":\"quota exceeded\"}}\n\n")
        .unwrap_err();
    assert_eq!(stream_err.code, AppErrorCode::IoError);
    assert!(stream_err.message.contains("quota exceeded"));

    // P1-20：单行超过 256 KiB 立即拒绝
    let mut line_overflow = SseIncrementalDecoder::new();
    let oversized_line = vec![b'a'; MAX_SSE_LINE_BYTES + 1];
    assert_eq!(
        line_overflow.feed_bytes(&oversized_line).unwrap_err().code,
        AppErrorCode::IoError
    );

    // P1-20：单事件多行累计超过 512 KiB 立即拒绝
    let mut event_overflow = SseIncrementalDecoder::new();
    let chunk_data = format!("data: {}\n", "x".repeat(200 * 1024));
    assert!(event_overflow
        .feed_bytes(chunk_data.as_bytes())
        .unwrap()
        .is_empty());
    assert!(event_overflow
        .feed_bytes(chunk_data.as_bytes())
        .unwrap()
        .is_empty());
    assert_eq!(
        event_overflow
            .feed_bytes(chunk_data.as_bytes())
            .unwrap_err()
            .code,
        AppErrorCode::IoError
    );
}

#[test]
fn stream_secret_guard_blocks_cross_chunk_raw_bearer_encoded_and_preserves_utf8() {
    // 1. 原始密钥跨分片拆分 + 中文多字节前缀：安全前缀可流出，密钥零字节流出
    let secret = "sk-split-secret-99887766";
    let mut guard = StreamSecretGuard::new(secret);
    let mut emitted = String::new();
    if let Some(s) = guard.push("feat(ai): 中文前缀 🚀 sk-split-").unwrap() {
        emitted.push_str(&s);
    }
    assert_eq!(emitted, "feat(ai): 中文前缀 🚀 ");
    assert!(guard.push("secret-99887766 suffix").is_err());
    assert!(!emitted.contains("sk-split-"));
    assert!(!emitted.contains(secret));

    // 2. Bearer <key>（含大小写变化）跨分片拆分：连带 "Bearer " 前缀一并扣留拦截
    let mut bearer_guard = StreamSecretGuard::new(secret);
    let mut bearer_emitted = String::new();
    if let Some(s) = bearer_guard.push("prefix bEaReR sk-split-").unwrap() {
        bearer_emitted.push_str(&s);
    }
    assert_eq!(bearer_emitted, "prefix ");
    assert!(bearer_guard.push("secret-99887766").is_err());
    assert!(!bearer_emitted.contains(secret));

    // 3. URL 百分号编码与 Base64 形态跨分片拆分均被拦截
    let special_secret = "sk-abc+def/123=xyz";
    let pct_upper = percent_encode_rfc3986(special_secret, true);
    let pct_mid = pct_upper.len() / 2;
    let mut pct_guard = StreamSecretGuard::new(special_secret);
    let _ = pct_guard
        .push(&format!("head {}", &pct_upper[..pct_mid]))
        .unwrap();
    assert!(pct_guard.push(&pct_upper[pct_mid..]).is_err());

    let b64 = encode_base64_standard(special_secret.as_bytes());
    let b64_mid = b64.len() / 2;
    let mut b64_guard = StreamSecretGuard::new(special_secret);
    let _ = b64_guard
        .push(&format!("head {}", &b64[..b64_mid]))
        .unwrap();
    assert!(b64_guard.push(&b64[b64_mid..]).is_err());

    // 4. 仅命中安全前缀但流正常结束时，finish() 完整无损冲刷尾部
    let mut safe_guard = StreamSecretGuard::new(secret);
    let mut safe_out = String::new();
    for ch_chunk in ["feat: 中文", "sk-not", " really"] {
        if let Some(s) = safe_guard.push(ch_chunk).unwrap() {
            safe_out.push_str(&s);
        }
    }
    if let Some(tail) = safe_guard.finish().unwrap() {
        safe_out.push_str(&tail);
    }
    assert_eq!(safe_out, "feat: 中文sk-not really");
}

#[test]
fn https_curl_command_and_stdin_config_hardening_has_zero_disk_payload() {
    let cmd = build_https_curl_command(Duration::from_millis(2_500))
        .expect("trusted system curl binary must resolve on host");
    let program_path = std::path::Path::new(cmd.get_program());
    assert!(
        program_path.is_absolute(),
        "curl binary must be resolved to a trusted absolute path, got: {}",
        program_path.display()
    );
    assert_ne!(cmd.get_program(), std::ffi::OsStr::new("curl"));

    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args.first().map(String::as_str), Some("-q"));
    assert!(args.iter().any(|a| a == "-g"));
    assert!(args
        .windows(2)
        .any(|w| w[0] == "--proto" && w[1] == "=https"));
    assert!(args.windows(2).any(|w| w[0] == "-K" && w[1] == "-"));
    assert!(!args.iter().any(|a| a.starts_with("--data")));
    assert!(!args.iter().any(|a| a.starts_with('@')));

    // 验证 env_clear() 生效：仅允许存在受信任最小 PATH，不继承任何敏感、代理或宿主自定义 PATH
    let expected_path = crate::platform::trusted_curl_path_env();
    let mut saw_path = false;
    for (key, val) in cmd.get_envs() {
        assert_eq!(key.to_string_lossy(), "PATH");
        assert_eq!(
            val.map(|v| v.to_string_lossy().into_owned()).as_deref(),
            Some(expected_path.as_str())
        );
        saw_path = true;
    }
    assert_eq!(saw_path, !expected_path.is_empty());

    // 验证 stdin -K - 内存配置转义与无损往返（含反斜杠、双引号、\n/\r/\t、中文与 @ 前缀防文件读取）
    let url = "https://api.openai.com/v1/chat/completions";
    let secret = "sk-curl-\"escaped\"\\secret-42";
    let body = serde_json::to_vec(&serde_json::json!({
        "model": "gpt-4o-mini",
        "stream": true,
        "messages": [
            {"role": "system", "content": "@not-a-file\nline2\t\"quoted\"\\path"},
            {"role": "user", "content": "diff --git a/src/lib.rs b/src/lib.rs\r\n+println!(\"中文 🚀\");"}
        ]
    }))
    .unwrap();

    let cfg_bytes = build_https_curl_stdin_config(url, secret, &body).unwrap();
    let cfg_text = std::str::from_utf8(cfg_bytes.as_slice()).unwrap();
    let cfg_lines: Vec<&str> = cfg_text.lines().collect();
    assert_eq!(cfg_lines.len(), 3);

    let url_val = cfg_lines[0].strip_prefix("url = ").unwrap();
    let header_val = cfg_lines[1].strip_prefix("header = ").unwrap();
    let data_val = cfg_lines[2].strip_prefix("data-raw = ").unwrap();

    assert_eq!(unescape_curl_config_quoted(url_val), url);
    assert_eq!(
        unescape_curl_config_quoted(header_val),
        format!("Authorization: Bearer {secret}")
    );
    assert_eq!(
        unescape_curl_config_quoted(data_val),
        std::str::from_utf8(&body).unwrap()
    );

    // 直接转义含原始 \n / \r / \t / " / \ 的字符串也必须可无损还原，且拒绝 NUL 等非法控制字符
    let raw_special = "a\nb\rc\td\"e\\f";
    let escaped_raw = escape_curl_config_data_raw(raw_special).unwrap();
    assert_eq!(
        unescape_curl_config_quoted(&format!("\"{escaped_raw}\"")),
        raw_special
    );
    assert!(escape_curl_config_data_raw("bad\0nul").is_err());
    assert!(escape_curl_config_value("bad\nheader").is_err());
}

#[test]
fn chunked_body_decoder_reassembles_fragmented_chunks_and_extensions() {
    let raw = b"4;ext=1\r\nWiki\r\n5\r\npedia\r\n0\r\nX-Trailer: ok\r\n\r\n";
    let mut decoder = ChunkedBodyDecoder::new();
    let mut out = Vec::new();
    for chunk in raw.chunks(2) {
        out.extend_from_slice(&decoder.feed(chunk).unwrap());
    }
    assert!(decoder.is_finished());
    assert_eq!(out, b"Wikipedia");

    // 缺少 0 长度终结块时 is_finished() 必须为 false
    let mut incomplete = ChunkedBodyDecoder::new();
    assert_eq!(incomplete.feed(b"4\r\nWiki\r\n").unwrap(), b"Wiki");
    assert!(!incomplete.is_finished());
}

#[test]
fn stream_frame_emitter_enforces_monotonic_seq_and_single_terminal_frame() {
    let mut frames = Vec::new();
    {
        let mut emitter = StreamFrameEmitter::new("req-1", "op-1", |frame| frames.push(frame));
        assert!(emitter.emit_delta("hel".to_string()));
        assert!(!emitter.emit_delta(String::new()));
        assert!(emitter.emit_delta("lo".to_string()));
        assert!(emitter.emit_completed(9).is_some());
        // 终态后任何增量或重复终态均必须被静默拦截
        assert!(!emitter.emit_delta("late".to_string()));
        assert!(emitter.emit_cancelled().is_none());
        assert!(emitter
            .emit_failed(AppError::internal_error("duplicate"))
            .is_none());
    }

    assert_eq!(frames.len(), 3);
    assert_eq!(
        frames[0],
        IpcStreamFrame::Delta {
            request_id: "req-1".to_string(),
            operation_id: "op-1".to_string(),
            seq: 1,
            chunk: "hel".to_string(),
        }
    );
    assert_eq!(
        frames[1],
        IpcStreamFrame::Delta {
            request_id: "req-1".to_string(),
            operation_id: "op-1".to_string(),
            seq: 2,
            chunk: "lo".to_string(),
        }
    );
    assert_eq!(
        frames[2],
        IpcStreamFrame::Completed {
            request_id: "req-1".to_string(),
            operation_id: "op-1".to_string(),
            seq: 3,
            state_version: 9,
        }
    );
}

#[test]
fn session_registry_registers_cancels_idempotently_and_removes() {
    let registry = AiStreamSessionRegistry::new();
    let handle = AiCancelHandle::new();

    assert_eq!(
        registry.register("   ", handle.clone()).unwrap_err().code,
        AppErrorCode::InvalidInput
    );
    registry.register("req-abc", handle.clone()).unwrap();
    assert!(registry.contains("req-abc"));
    assert!(!handle.is_cancelled());

    // 重复注册同一 request_id 返回 InvalidInput
    assert_eq!(
        registry
            .register("req-abc", AiCancelHandle::new())
            .unwrap_err()
            .code,
        AppErrorCode::InvalidInput
    );

    assert!(registry.cancel("req-abc"));
    assert!(handle.is_cancelled());
    assert!(registry.cancel("req-abc"));
    assert!(!registry.cancel("req-missing"));

    let removed = registry.remove("req-abc");
    assert!(removed.is_some());
    assert!(!registry.contains("req-abc"));
    assert!(registry.remove("req-abc").is_none());
}

#[test]
fn stream_commit_message_enforces_identity_context_binding_before_keychain_read() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-never-read-12345678"),
            &format!("http://{addr}"),
        )
        .unwrap();

    let cfg = AiClientConfig {
        base_url: format!("http://{addr}"),
        ..AiClientConfig::default()
    };

    // 1. index_version 错配 -> StaleState + 唯一 Failed 帧 + 零密钥读取 + 零连接
    let mut stale_id = sample_identity();
    stale_id.index_version = 99;
    let mut stale_frames = Vec::new();
    let stale_err = rt
        .block_on(stream_commit_message(
            &cfg,
            &stale_id,
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            42,
            |f| stale_frames.push(f),
        ))
        .unwrap_err();
    assert_eq!(stale_err.code, AppErrorCode::StaleState);
    assert_eq!(stale_err.latest_index_version, Some(3));
    assert_eq!(stale_frames.len(), 1);
    assert!(matches!(
        &stale_frames[0],
        IpcStreamFrame::Failed { seq: 1, .. }
    ));
    assert_eq!(backend.get_calls(), 0);
    assert!(listener.accept().is_err());

    // 2. repo_id 为空 -> InvalidInput + 唯一 Failed 帧 + 零密钥读取
    let mut empty_repo_id = sample_identity();
    empty_repo_id.repo_id = "  ".to_string();
    let mut empty_repo_frames = Vec::new();
    let empty_repo_err = rt
        .block_on(stream_commit_message(
            &cfg,
            &empty_repo_id,
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            42,
            |f| empty_repo_frames.push(f),
        ))
        .unwrap_err();
    assert_eq!(empty_repo_err.code, AppErrorCode::InvalidInput);
    assert_eq!(empty_repo_frames.len(), 1);
    assert!(matches!(
        &empty_repo_frames[0],
        IpcStreamFrame::Failed { seq: 1, .. }
    ));
    assert_eq!(backend.get_calls(), 0);

    // 3. 远程非回环 http:// 默认拒绝 -> InvalidInput + 唯一 Failed 帧 + 零密钥读取
    let remote_http_cfg = AiClientConfig {
        base_url: "http://remote.example.com/v1".to_string(),
        ..AiClientConfig::default()
    };
    let mut remote_frames = Vec::new();
    let remote_err = rt
        .block_on(stream_commit_message(
            &remote_http_cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            42,
            |f| remote_frames.push(f),
        ))
        .unwrap_err();
    assert_eq!(remote_err.code, AppErrorCode::InvalidInput);
    assert_eq!(remote_frames.len(), 1);
    assert_eq!(backend.get_calls(), 0);
}

#[test]
fn stream_commit_message_blocks_cross_chunk_secret_leak_in_http_200_stream() {
    let secret = "sk-cross-chunk-leak-guard-99887766";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let resp = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Connection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"feat(ai): 安全前缀\\n\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"sk-cross-chunk-\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"leak-guard-99887766\\n\"}}]}\n\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
        assert_peer_disconnected(
            &mut stream,
            Duration::from_secs(3),
            "cross-chunk secret leak abort",
        );
    });

    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new(secret),
            &format!("http://{addr}"),
        )
        .unwrap();

    let cfg = AiClientConfig {
        base_url: format!("http://{addr}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 5_000,
        ..AiClientConfig::default()
    };
    let identity = sample_identity();
    let mut frames = Vec::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let err = rt
        .block_on(stream_commit_message(
            &cfg,
            &identity,
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            10,
            |frame| frames.push(frame),
        ))
        .unwrap_err();

    server.join().unwrap();

    assert_eq!(err.code, AppErrorCode::IoError);
    assert_eq!(err.message, SECRET_LEAK_BLOCKED_MESSAGE);
    assert!(!err.retryable);

    assert_eq!(frames.len(), 2);
    assert_eq!(
        frames[0],
        IpcStreamFrame::Delta {
            request_id: identity.request_id.clone(),
            operation_id: identity.operation_id.clone(),
            seq: 1,
            chunk: "feat(ai): 安全前缀\n".to_string(),
        }
    );
    assert!(matches!(
        &frames[1],
        IpcStreamFrame::Failed { seq: 2, error, .. } if error.code == AppErrorCode::IoError
    ));

    let delta_concat: String = frames
        .iter()
        .filter_map(|f| match f {
            IpcStreamFrame::Delta { chunk, .. } => Some(chunk.as_str()),
            _ => None,
        })
        .collect();
    assert!(!delta_concat.contains("sk-cross-chunk-"));
    assert!(!delta_concat.contains("leak-guard-99887766"));
    assert!(!delta_concat.contains(secret));
    assert!(!serde_json::to_string(&err).unwrap().contains(secret));
    assert!(!serde_json::to_string(&frames).unwrap().contains(secret));
}

#[test]
fn stream_commit_message_rejects_truncated_http_missing_chunk_end_and_empty_subject() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    let responses: [(&str, String); 5] = [
        (
            "truncated-content-length-no-done",
            concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Content-Length: 1000\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"feat: partial\"}}]}\n\n"
            )
            .to_string(),
        ),
        (
            "truncated-content-length-with-done",
            concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Content-Length: 1000\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"feat: partial\"}}]}\n\n",
                "data: [DONE]\n\n"
            )
            .to_string(),
        ),
        (
            "chunked-missing-zero-terminator",
            {
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"feat: chunk\"}}]}\n\ndata: [DONE]\n\n";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n",
                    body.len(),
                    body
                )
            },
        ),
        (
            "http-200-empty-body",
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
        ),
        (
            "http-200-blank-subject",
            concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"   \\n\\n  \"}}]}\n\n",
                "data: [DONE]\n\n"
            )
            .to_string(),
        ),
    ];

    for (label, raw_response) in responses {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request_until_end(&mut stream);
            stream.write_all(raw_response.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let cfg = AiClientConfig {
            base_url: format!("http://{addr}"),
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            ..AiClientConfig::default()
        };
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-integrity-check-12345"),
                &cfg.base_url,
            )
            .unwrap();
        let mut frames = Vec::new();
        let err = match rt.block_on(stream_commit_message(
            &cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| frames.push(f),
        )) {
            Ok(ok) => panic!("case {label} must fail, got Ok({ok:?})"),
            Err(err) => err,
        };
        server.join().unwrap();

        assert_eq!(err.code, AppErrorCode::IoError, "case {label}");
        assert!(
            matches!(frames.last(), Some(IpcStreamFrame::Failed { .. })),
            "case {label} must end with Failed frame, got {frames:?}"
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(
                    f,
                    IpcStreamFrame::Completed { .. }
                        | IpcStreamFrame::Failed { .. }
                        | IpcStreamFrame::Cancelled { .. }
                ))
                .count(),
            1,
            "case {label} must emit strictly 1 terminal frame"
        );
    }
}

#[test]
fn stream_commit_message_handles_data_before_error_event_without_emitting_delta() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let resp = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Connection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"should-never-reach-ui\"}}]}\r\n",
            "event: error\r\n\r\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-whatwg-error-123456"),
            &format!("http://{addr}"),
        )
        .unwrap();

    let cfg = AiClientConfig {
        base_url: format!("http://{addr}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 2_000,
        ..AiClientConfig::default()
    };
    let mut frames = Vec::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let err = rt
        .block_on(stream_commit_message(
            &cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| frames.push(f),
        ))
        .unwrap_err();
    server.join().unwrap();

    assert_eq!(err.code, AppErrorCode::IoError);
    assert_eq!(frames.len(), 1);
    assert!(matches!(&frames[0], IpcStreamFrame::Failed { seq: 1, .. }));
}

#[test]
fn stream_commit_message_disconnects_on_bounded_buffer_overflow() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    // 1. 单行无换行超 256 KiB -> 立刻断连并仅发唯一 Failed
    let listener_line = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_line = listener_line.local_addr().unwrap();
    let server_line = thread::spawn(move || {
        let (mut stream, _) = listener_line.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        let block = vec![b'a'; 16 * 1024];
        let mut disconnected_during_write = false;
        for _ in 0..24 {
            if let Err(err) = stream.write_all(&block) {
                assert!(matches!(
                    err.kind(),
                    ErrorKind::BrokenPipe
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                ));
                disconnected_during_write = true;
                break;
            }
        }
        if !disconnected_during_write {
            let _ = stream.flush();
            assert_peer_disconnected(
                &mut stream,
                Duration::from_secs(3),
                "single SSE line overflow",
            );
        }
    });

    let cfg_line = AiClientConfig {
        base_url: format!("http://{addr_line}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 5_000,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-bounded-limit-123456"),
            &cfg_line.base_url,
        )
        .unwrap();
    let mut line_frames = Vec::new();
    let line_err = rt
        .block_on(stream_commit_message(
            &cfg_line,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| line_frames.push(f),
        ))
        .unwrap_err();
    server_line.join().unwrap();

    assert_eq!(line_err.code, AppErrorCode::IoError);
    assert_eq!(line_frames.len(), 1);
    assert!(matches!(
        &line_frames[0],
        IpcStreamFrame::Failed { seq: 1, .. }
    ));

    // 2. 累计正文超 2 MiB -> 立刻断连并发唯一 Failed
    let listener_total = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_total = listener_total.local_addr().unwrap();
    let server_total = thread::spawn(move || {
        let (mut stream, _) = listener_total.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        let payload_chunk = "x".repeat(32 * 1024);
        let event = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{payload_chunk}\"}}}}]}}\n\n"
        );
        let mut disconnected_during_write = false;
        for _ in 0..80 {
            if let Err(err) = stream.write_all(event.as_bytes()) {
                assert!(matches!(
                    err.kind(),
                    ErrorKind::BrokenPipe
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                ));
                disconnected_during_write = true;
                break;
            }
        }
        if !disconnected_during_write {
            let _ = stream.flush();
            assert_peer_disconnected(
                &mut stream,
                Duration::from_secs(3),
                "accumulated body > 2MiB overflow",
            );
        }
    });

    let cfg_total = AiClientConfig {
        base_url: format!("http://{addr_total}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 5_000,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-bounded-limit-123456"),
            &cfg_total.base_url,
        )
        .unwrap();
    let mut total_frames = Vec::new();
    let total_err = rt
        .block_on(stream_commit_message(
            &cfg_total,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| total_frames.push(f),
        ))
        .unwrap_err();
    server_total.join().unwrap();

    assert_eq!(total_err.code, AppErrorCode::IoError);
    assert!(matches!(
        total_frames.last(),
        Some(IpcStreamFrame::Failed { .. })
    ));
}

#[test]
fn terminal_state_machine_eliminates_cancel_vs_complete_race() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    // 场景 A：确定性屏障保证取消先于 Runner 原子进入 Finalizing(1) -> 必得 Cancelled
    let listener_a = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_a = listener_a.local_addr().unwrap();
    let server_a = thread::spawn(move || {
        let (mut stream, _) = listener_a.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let resp = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Connection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"feat: race test\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let cancel_a = AiCancelHandle::new();
    let cancel_a_thread = cancel_a.clone();
    let barrier_a_start = Arc::new(Barrier::new(2));
    let barrier_a_done = Arc::new(Barrier::new(2));
    let b_start_t = Arc::clone(&barrier_a_start);
    let b_done_t = Arc::clone(&barrier_a_done);
    let canceller_a = thread::spawn(move || {
        b_start_t.wait();
        let won = cancel_a_thread.try_cancel();
        b_done_t.wait();
        won
    });

    let cfg_a = AiClientConfig {
        base_url: format!("http://{addr_a}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 2_000,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-atomic-arb-123456"),
            &cfg_a.base_url,
        )
        .unwrap();
    let mut frames_a = Vec::new();
    let res_a = rt.block_on(stream_commit_message(
        &cfg_a,
        &sample_identity(),
        &sample_context(),
        &keychain,
        cancel_a.clone(),
        5,
        |frame| {
            if matches!(frame, IpcStreamFrame::Delta { .. }) {
                barrier_a_start.wait();
                barrier_a_done.wait();
            }
            frames_a.push(frame);
        },
    ));
    server_a.join().unwrap();
    assert!(canceller_a.join().unwrap());
    assert_eq!(res_a.unwrap_err().code, AppErrorCode::Cancelled);
    assert!(cancel_a.is_cancelled());
    assert_eq!(cancel_a.state_code(), STREAM_STATE_TERMINAL);
    assert!(matches!(
        frames_a.last(),
        Some(IpcStreamFrame::Cancelled { .. })
    ));

    // 场景 B：Runner 已原子进入 Finalizing(1) 并正在发射 Completed，迟到的取消必失败且不翻转结果
    let listener_b = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_b = listener_b.local_addr().unwrap();
    let server_b = thread::spawn(move || {
        let (mut stream, _) = listener_b.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let resp = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Connection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"feat: committed\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let cancel_b = AiCancelHandle::new();
    let cancel_b_thread = cancel_b.clone();
    let barrier_b_start = Arc::new(Barrier::new(2));
    let barrier_b_done = Arc::new(Barrier::new(2));
    let b_start_t = Arc::clone(&barrier_b_start);
    let b_done_t = Arc::clone(&barrier_b_done);
    let canceller_b = thread::spawn(move || {
        b_start_t.wait();
        let won = cancel_b_thread.try_cancel();
        b_done_t.wait();
        won
    });

    let cfg_b = AiClientConfig {
        base_url: format!("http://{addr_b}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 2_000,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-atomic-arb-123456"),
            &cfg_b.base_url,
        )
        .unwrap();
    let mut frames_b = Vec::new();
    let res_b = rt
        .block_on(stream_commit_message(
            &cfg_b,
            &sample_identity(),
            &sample_context(),
            &keychain,
            cancel_b.clone(),
            6,
            |frame| {
                if matches!(frame, IpcStreamFrame::Completed { .. }) {
                    barrier_b_start.wait();
                    barrier_b_done.wait();
                }
                frames_b.push(frame);
            },
        ))
        .expect("Runner claiming Finalizing first must complete cleanly");
    server_b.join().unwrap();
    assert!(!canceller_b.join().unwrap());
    assert!(!cancel_b.is_cancelled());
    assert_eq!(cancel_b.state_code(), STREAM_STATE_TERMINAL);
    assert_eq!(res_b.parsed.subject, "feat: committed");

    // 场景 C：多线程高竞争 CAS 压测，每轮严格只有唯一胜者
    for _ in 0..50 {
        let handle = AiCancelHandle::new();
        let h1 = handle.clone();
        let h2 = handle.clone();
        let gate = Arc::new(Barrier::new(2));
        let g1 = Arc::clone(&gate);
        let g2 = Arc::clone(&gate);

        let t1 = thread::spawn(move || {
            g1.wait();
            h1.try_cancel()
        });
        let t2 = thread::spawn(move || {
            g2.wait();
            h2.try_claim_terminal_for_runner().is_ok()
        });

        let cancel_won = t1.join().unwrap();
        let runner_won = t2.join().unwrap();
        assert_ne!(cancel_won, runner_won, "exact single winner required");
        handle.mark_terminal();
        assert_eq!(handle.state_code(), STREAM_STATE_TERMINAL);
        assert_eq!(handle.is_cancelled(), cancel_won);
    }
}

#[test]
fn connect_phase_cancellation_and_timeout_reclaim_resources_deterministically() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );

    // 1. 建连后等待响应头阶段被外部取消：在短时间内退出并确保服务端收到明确断连
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted_barrier = Arc::new(Barrier::new(2));
    let barrier_srv = Arc::clone(&accepted_barrier);
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        barrier_srv.wait();
        assert_peer_disconnected(
            &mut stream,
            Duration::from_secs(3),
            "pre-header connect/wait cancel",
        );
    });

    let cancel = AiCancelHandle::new();
    let cancel_trigger = cancel.clone();
    let canceller = thread::spawn(move || {
        accepted_barrier.wait();
        cancel_trigger.cancel();
    });

    let cfg = AiClientConfig {
        base_url: format!("http://localhost:{}", addr.port()),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 5_000,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-connect-cancel-12345"),
            &cfg.base_url,
        )
        .unwrap();
    let started = Instant::now();
    let mut frames = Vec::new();
    let err = rt
        .block_on(stream_commit_message(
            &cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            cancel.clone(),
            1,
            |f| frames.push(f),
        ))
        .unwrap_err();
    let elapsed = started.elapsed();

    canceller.join().unwrap();
    server.join().unwrap();

    assert_eq!(err.code, AppErrorCode::Cancelled);
    assert!(elapsed < Duration::from_secs(2));
    assert_eq!(cancel.state_code(), STREAM_STATE_TERMINAL);
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        &frames[0],
        IpcStreamFrame::Cancelled { seq: 1, .. }
    ));

    // 2. 已关闭端口快速失败，不陷入长阻塞
    let unused_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_addr = unused_listener.local_addr().unwrap();
    drop(unused_listener);

    let closed_cfg = AiClientConfig {
        base_url: format!("http://{closed_addr}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 2_000,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-connect-cancel-12345"),
            &closed_cfg.base_url,
        )
        .unwrap();
    let mut closed_frames = Vec::new();
    let closed_err = rt
        .block_on(stream_commit_message(
            &closed_cfg,
            &sample_identity(),
            &sample_context(),
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| closed_frames.push(f),
        ))
        .unwrap_err();
    assert_eq!(closed_err.code, AppErrorCode::IoError);
    assert_eq!(closed_frames.len(), 1);
    assert!(matches!(
        &closed_frames[0],
        IpcStreamFrame::Failed { seq: 1, .. }
    ));
}

#[test]
fn stream_commit_message_streams_chunked_http_with_non_static_callback() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let raw_req = read_request_until_end(&mut stream);
        assert!(raw_req.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(raw_req.contains("Authorization: Bearer custom-opaque-secret-9981\r\n"));

        // 故意在汉字“中”(E4 B8 AD)的多字节内部切断 HTTP chunk，验证跨字节无乱码
        let part1 = b"data: {\"choices\":[{\"delta\":{\"content\":\"```gitcommit\\nfeat: \xe4\xb8";
        let part2 = b"\xad\xe6\x96\x87\\n\\nbody line\\n```\"}}]}\n\ndata: [DONE]\n\n";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
            part1.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.write_all(part1).unwrap();
        stream
            .write_all(format!("\r\n{:x}\r\n", part2.len()).as_bytes())
            .unwrap();
        stream.write_all(part2).unwrap();
        stream.write_all(b"\r\n0\r\n\r\n").unwrap();
        stream.flush().unwrap();
    });

    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("custom-opaque-secret-9981"),
            &format!("http://{addr}/"),
        )
        .unwrap();

    let config = AiClientConfig {
        base_url: format!("http://{addr}/"),
        model: "gpt-4o-mini".to_string(),
        system_prompt: "Generate commit".to_string(),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 2_000,
        keychain_account: "default".to_string(),
        allow_insecure_remote_http: false,
    };
    let identity = sample_identity();
    let context = sample_context();
    let cancel = AiCancelHandle::new();

    // 故意借用局部变量 `collected`（非 'static 闭包）以编译期验证 F 不要求 'static
    let mut collected = Vec::new();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let result = rt
        .block_on(stream_commit_message(
            &config,
            &identity,
            &context,
            &keychain,
            cancel,
            42,
            |frame| collected.push(frame),
        ))
        .expect("chunked SSE stream must succeed");

    server.join().unwrap();

    assert_eq!(backend.get_calls(), 1);
    assert_eq!(result.parsed.subject, "feat: 中文");
    assert_eq!(result.parsed.body, "body line");
    assert_eq!(
        result.terminal_frame,
        IpcStreamFrame::Completed {
            request_id: identity.request_id.clone(),
            operation_id: identity.operation_id.clone(),
            seq: 2,
            state_version: 42,
        }
    );
    assert_eq!(collected.len(), 2);
    assert_eq!(collected[1], result.terminal_frame);
}

#[test]
fn stream_commit_message_redacts_secret_on_401_and_handles_early_cancel_and_idle_timeout() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let context = sample_context();
    let identity = sample_identity();

    // 1. 身份为空时直接报错且零帧发射
    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    let mut bad_id = identity.clone();
    bad_id.request_id = "  ".to_string();
    let mut zero_frames = Vec::new();
    let bad_err = rt
        .block_on(stream_commit_message(
            &AiClientConfig::default(),
            &bad_id,
            &context,
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| zero_frames.push(f),
        ))
        .unwrap_err();
    assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
    assert!(zero_frames.is_empty());

    // 2. 提前取消：绝不触发钥匙串读取，精确发射 1 帧 Cancelled
    let early_cancel = AiCancelHandle::new();
    early_cancel.cancel();
    let mut cancel_frames = Vec::new();
    let cancel_err = rt
        .block_on(stream_commit_message(
            &AiClientConfig::default(),
            &identity,
            &context,
            &keychain,
            early_cancel,
            1,
            |f| cancel_frames.push(f),
        ))
        .unwrap_err();
    assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
    assert_eq!(backend.get_calls(), 0);
    assert_eq!(
        cancel_frames,
        vec![IpcStreamFrame::Cancelled {
            request_id: identity.request_id.clone(),
            operation_id: identity.operation_id.clone(),
            seq: 1,
        }]
    );

    // 3. HTTP 401 回显明文自定义密钥：返回 AuthFailed 且消息与 Failed 帧彻底脱敏
    let secret_literal = "opaque-provider-secret-never-leak-777";
    let listener_401 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_401 = listener_401.local_addr().unwrap();
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new(secret_literal),
            &format!("http://{addr_401}"),
        )
        .unwrap();
    let server_401 = thread::spawn(move || {
        let (mut stream, _) = listener_401.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let body = format!(
            "{{\"error\":{{\"message\":\"invalid api_key={secret_literal} Bearer {secret_literal}\"}}}}"
        );
        let resp = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let cfg_401 = AiClientConfig {
        base_url: format!("http://{addr_401}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 2_000,
        ..AiClientConfig::default()
    };
    let mut err_frames = Vec::new();
    let auth_err = rt
        .block_on(stream_commit_message(
            &cfg_401,
            &identity,
            &context,
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| err_frames.push(f),
        ))
        .unwrap_err();
    server_401.join().unwrap();

    assert_eq!(auth_err.code, AppErrorCode::AuthFailed);
    assert_eq!(err_frames.len(), 1);
    let serialized_err = serde_json::to_string(&auth_err).unwrap();
    let serialized_frames = serde_json::to_string(&err_frames).unwrap();
    assert!(!serialized_err.contains(secret_literal));
    assert!(!serialized_frames.contains(secret_literal));

    // 4. 空闲超时：断开连接并精确发射 1 帧 Failed（P2-09 严格断言真实断连）
    let listener_idle = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_idle = listener_idle.local_addr().unwrap();
    let server_idle = thread::spawn(move || {
        let (mut stream, _) = listener_idle.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        stream.flush().unwrap();
        assert_peer_disconnected(&mut stream, Duration::from_secs(3), "idle timeout");
    });

    let cfg_idle = AiClientConfig {
        base_url: format!("http://{addr_idle}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 100,
        ..AiClientConfig::default()
    };
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new(secret_literal),
            &cfg_idle.base_url,
        )
        .unwrap();
    let mut idle_frames = Vec::new();
    let idle_err = rt
        .block_on(stream_commit_message(
            &cfg_idle,
            &identity,
            &context,
            &keychain,
            AiCancelHandle::new(),
            1,
            |f| idle_frames.push(f),
        ))
        .unwrap_err();
    server_idle.join().unwrap();

    assert_eq!(idle_err.code, AppErrorCode::IoError);
    assert!(idle_err.retryable);
    assert_eq!(idle_frames.len(), 1);
    assert!(matches!(
        &idle_frames[0],
        IpcStreamFrame::Failed { seq: 1, .. }
    ));
}

#[test]
fn stream_commit_message_cancels_mid_stream_and_closes_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request_until_end(&mut stream);
        let first = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Connection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"
        );
        stream.write_all(first.as_bytes()).unwrap();
        stream.flush().unwrap();
        assert_peer_disconnected(&mut stream, Duration::from_secs(3), "mid-stream cancel");
    });

    let backend = Arc::new(MemoryKeychainBackend::new());
    let keychain = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    keychain
        .set_api_key_for_endpoint(
            "default",
            SecretString::new("sk-cancel-mid-12345678"),
            &format!("http://{addr}"),
        )
        .unwrap();

    let cfg = AiClientConfig {
        base_url: format!("http://{addr}"),
        connect_timeout_ms: 2_000,
        idle_timeout_ms: 5_000,
        ..AiClientConfig::default()
    };
    let identity = sample_identity();
    let context = sample_context();
    let cancel = AiCancelHandle::new();
    let cancel_in_cb = cancel.clone();
    let mut frames = Vec::new();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let err = rt
        .block_on(stream_commit_message(
            &cfg,
            &identity,
            &context,
            &keychain,
            cancel,
            7,
            |frame| {
                if matches!(frame, IpcStreamFrame::Delta { .. }) {
                    cancel_in_cb.cancel();
                }
                frames.push(frame);
            },
        ))
        .unwrap_err();

    server.join().unwrap();

    assert_eq!(err.code, AppErrorCode::Cancelled);
    assert_eq!(
        frames,
        vec![
            IpcStreamFrame::Delta {
                request_id: identity.request_id.clone(),
                operation_id: identity.operation_id.clone(),
                seq: 1,
                chunk: "partial".to_string(),
            },
            IpcStreamFrame::Cancelled {
                request_id: identity.request_id.clone(),
                operation_id: identity.operation_id.clone(),
                seq: 2,
            },
        ]
    );
}
