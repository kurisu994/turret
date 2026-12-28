use super::*;

#[test]
fn sanitize_diagnostic_redacts_all_credential_patterns() {
    let samples = [
        "fatal: unable to access 'https://alice:s3cr3tPass@github.com/org/repo.git/': 403",
        "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def",
        "http header Basic dXNlcjpwYXNz failed",
        "remote error token=tok_live_123456 and password=\"p@ss!word\" and api_key: secret_val",
        "OpenAI key sk-proj-1234567890abcdef rejected",
        "GitHub token ghp_1234567890abcdefghij1234 and github_pat_11ABCDEF1234567890",
    ];

    let sensitive_literals = [
        "s3cr3tPass",
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def",
        "dXNlcjpwYXNz",
        "tok_live_123456",
        "p@ss!word",
        "secret_val",
        "sk-proj-1234567890abcdef",
        "ghp_1234567890abcdefghij1234",
        "github_pat_11ABCDEF1234567890",
    ];

    for sample in samples {
        let err = AppError::git_error(
            sample,
            Some(128),
            Some(sample.to_string()),
            Some("op-git-sanitize".to_string()),
            Some(11),
            Some(4),
        );
        assert_eq!(err.code, AppErrorCode::GitCliFailed);
        assert_eq!(err.operation_id.as_deref(), Some("op-git-sanitize"));
        assert_eq!(err.latest_state_version, Some(11));
        assert_eq!(err.latest_index_version, Some(4));
        let stderr_text = err
            .details
            .as_ref()
            .and_then(|d| d.get("stderr"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        for secret in sensitive_literals {
            assert!(
                !err.message.contains(secret),
                "Secret {secret} leaked in err.message: {}",
                err.message
            );
            assert!(
                !stderr_text.contains(secret),
                "Secret {secret} leaked in stderr: {stderr_text}"
            );
        }
    }
}

#[test]
fn sanitize_diagnostic_redacts_json_credentials_and_spaced_assignments() {
    let json_payload = r#"{"token": "tok_json_1", "password" : "pw_json_2", "apiKey": "ak_json_3", "api_key" : 'ak_json_4', "secret": "sec_json_5", "clientSecret": "cs_json_6", "authorization": "Bearer jwt_json_7", "accessToken": "at_json_8", "refreshToken": "rt_json_9", \"token\": \"tok_esc_10\"}"#;
    let cleaned_json = sanitize_diagnostic(json_payload);
    for secret in [
        "tok_json_1",
        "pw_json_2",
        "ak_json_3",
        "ak_json_4",
        "sec_json_5",
        "cs_json_6",
        "jwt_json_7",
        "at_json_8",
        "rt_json_9",
        "tok_esc_10",
    ] {
        assert!(
            !cleaned_json.contains(secret),
            "JSON secret {secret} leaked in: {cleaned_json}"
        );
    }

    let spaced = "token = tok_eq_1 password = \"pw_eq_2\" api_key = ak_eq_3 apiKey : 'ak_colon_4' secret = sec_eq_5 authorization = Token auth_eq_6 tokenizer = safe_word token_count = 7";
    let cleaned_spaced = sanitize_diagnostic(spaced);
    for secret in [
        "tok_eq_1",
        "pw_eq_2",
        "ak_eq_3",
        "ak_colon_4",
        "sec_eq_5",
        "auth_eq_6",
    ] {
        assert!(
            !cleaned_spaced.contains(secret),
            "Spaced assignment secret {secret} leaked in: {cleaned_spaced}"
        );
    }
    assert!(cleaned_spaced.contains("tokenizer = safe_word"));
    assert!(cleaned_spaced.contains("token_count = 7"));
}

#[test]
fn sanitize_diagnostic_redacts_env_vars_custom_headers_at_url_and_nested_details() {
    let raw = concat!(
        "OPENAI_API_KEY=opaque_value_42 ",
        "GITHUB_TOKEN=opaque_value_42 ",
        "CUSTOM_SERVICE_SECRET=\"quoted secret 99\" ",
        "X-API-Key: custom_x_api_key_88 ",
        "X-Auth-Token: custom_x_auth_77 ",
        "X-Custom-Token: custom_hdr_66 ",
        "Proxy-Authorization: Basic cHJveHk6c2VjcmV0 ",
        "https://alice:p@ss!w0rd@git.example.com/org/repo.git ",
        "sk-live-abcdef123456"
    );
    let cleaned = sanitize_diagnostic(raw);
    for leaked in [
        "opaque_value_42",
        "quoted secret 99",
        "custom_x_api_key_88",
        "custom_x_auth_77",
        "custom_hdr_66",
        "cHJveHk6c2VjcmV0",
        "p@ss!w0rd",
        "sk-live-abcdef123456",
    ] {
        assert!(
            !cleaned.contains(leaked),
            "Sensitive value '{leaked}' leaked in: {cleaned}"
        );
    }

    let err = AppError::internal_error("failed with OPENAI_API_KEY=env_secret_123")
        .with_sanitized_details(serde_json::json!({
            "nested": {
                "OPENAI_API_KEY": "nested_key_456",
                "X-API-Key": "nested_hdr_789",
                "headers": [
                    "Authorization: Bearer nested_bearer_001",
                    "GITHUB_TOKEN=nested_gh_002"
                ],
                "safeCount": 3,
                "tokenizer": "safe_tok"
            }
        }));
    let err_json = serde_json::to_string(&err).expect("serialize sanitized AppError");
    for leaked in [
        "env_secret_123",
        "nested_key_456",
        "nested_hdr_789",
        "nested_bearer_001",
        "nested_gh_002",
    ] {
        assert!(
            !err_json.contains(leaked),
            "Nested detail secret '{leaked}' leaked in: {err_json}"
        );
    }
    assert!(err_json.contains("safe_tok"));
}

#[test]
fn layout_snapshot_resolves_column_widths_without_overflow_at_900px() {
    let layout = LayoutSnapshot::default_main();
    assert!(layout.has_valid_column_ratios());
    assert_eq!(layout.sidebar_ratio, 0.1875);
    assert_eq!(layout.middle_ratio, 0.4375);
    assert_eq!(layout.right_ratio, 0.375);
    const {
        assert!(
            MIN_SIDEBAR_WIDTH + MIN_MIDDLE_WIDTH + MIN_RIGHT_PANEL_WIDTH + SPLITTER_TOTAL_WIDTH
                <= 880
        );
    }

    for width in [900_u32, 1024, 1280, 1440] {
        let cols = layout.resolve_column_widths(width);
        assert!(cols.sidebar_width >= MIN_SIDEBAR_WIDTH);
        assert!(cols.middle_width >= MIN_MIDDLE_WIDTH);
        assert!(cols.right_width >= MIN_RIGHT_PANEL_WIDTH);
        assert_eq!(
            cols.sidebar_width + cols.middle_width + cols.right_width + cols.splitter_width,
            width
        );
    }
}

#[test]
fn app_error_git_error_and_cancelled_carry_rescan_versions() {
    let git_err = AppError::git_error(
        "git commit failed",
        Some(128),
        Some("fatal: lock".to_string()),
        Some("op-commit-7".to_string()),
        Some(22),
        Some(11),
    );
    assert_eq!(git_err.code, AppErrorCode::GitCliFailed);
    assert_eq!(git_err.operation_id.as_deref(), Some("op-commit-7"));
    assert_eq!(git_err.latest_state_version, Some(22));
    assert_eq!(git_err.latest_index_version, Some(11));

    let cancel_err = AppError::cancelled(
        Some("op-cancel-8".to_string()),
        "cancelled by user",
        Some(23),
        Some(12),
    );
    assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
    assert_eq!(cancel_err.operation_id.as_deref(), Some("op-cancel-8"));
    assert_eq!(cancel_err.latest_state_version, Some(23));
    assert_eq!(cancel_err.latest_index_version, Some(12));
}

#[test]
fn app_bootstrap_with_data_dir_rejects_missing_dir_without_relative_fallback() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime must initialize");
    rt.block_on(async {
        let err = app_bootstrap_with_data_dir(Err("platform dir unavailable".to_string()))
            .await
            .expect_err("missing app_data_dir must fail explicitly");
        assert_eq!(err.code, AppErrorCode::IoError);
        assert!(!err.message.contains(".turret-data"));

        let ok = app_bootstrap_with_data_dir(Ok(std::env::temp_dir()))
            .await
            .expect("valid app_data_dir should succeed");
        assert_eq!(ok.app_name, "Turret");
        assert_eq!(ok.default_layout, LayoutSnapshot::default_main());
    });
}

#[test]
fn probe_git_version_command_preserves_controlled_git_env_and_strips_others() {
    let env_state = crate::env_fix::EnvFixState::shared();
    let cmd = build_git_version_probe_command(env_state, platform::current_platform());
    assert!(cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
    }));
    assert!(cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_ASKPASS") && v == Some(std::ffi::OsStr::new(""))
    }));
    assert!(cmd
        .get_envs()
        .any(|(k, v)| k == std::ffi::OsStr::new("GIT_DIR") && v.is_none()));
}

#[test]
fn sanitize_diagnostic_redacts_env_style_variants_and_hyphen_headers_without_false_positives() {
    let raw = concat!(
        "OPENAI_API_KEY=env_val_01 ",
        "OPENAI_API_KEY_PROD=env_val_02 ",
        "MY_SECRET_V2=env_val_03 ",
        "GITHUB_TOKEN_BACKUP=env_val_04 ",
        "DB_PASSWORD_PRIMARY=env_val_05 ",
        "SVC_PASSWD_2=env_val_06 ",
        "CLOUD_CREDENTIAL_STAGING=env_val_07 ",
        "X-Api-Key: hdr_val_08 ",
        "X-Auth-Token: hdr_val_09 ",
        "X-Custom-Secret-Header: hdr_val_10 ",
        "X-Api-Key-Prod: hdr_val_11 ",
        "X-Auth-Token: Token hdr_scheme_val_12 ",
        "tokenize=safe_tokenize_val ",
        "keyboard=us_qwerty ",
        "keyboard_layout=colemak ",
        "token_count=42 ",
        "MAX_TOKEN_LIMIT=8192"
    );
    let cleaned = sanitize_diagnostic(raw);

    for secret in [
        "env_val_01",
        "env_val_02",
        "env_val_03",
        "env_val_04",
        "env_val_05",
        "env_val_06",
        "env_val_07",
        "hdr_val_08",
        "hdr_val_09",
        "hdr_val_10",
        "hdr_val_11",
        "hdr_scheme_val_12",
    ] {
        assert!(
            !cleaned.contains(secret),
            "Secret '{secret}' leaked in sanitized diagnostic: {cleaned}"
        );
    }

    for safe in [
        "tokenize=safe_tokenize_val",
        "keyboard=us_qwerty",
        "keyboard_layout=colemak",
        "token_count=42",
        "MAX_TOKEN_LIMIT=8192",
    ] {
        assert!(
            cleaned.contains(safe),
            "Safe text '{safe}' was falsely redacted in: {cleaned}"
        );
    }
}

#[test]
fn layout_snapshot_optional_writer_fields_preserve_default_golden_json() {
    let default_json =
        serde_json::to_value(LayoutSnapshot::default_main()).expect("serialize default layout");
    let obj = default_json.as_object().expect("layout JSON object");
    assert!(!obj.contains_key("writeSequence"));
    assert!(!obj.contains_key("writerId"));
    assert!(!obj.contains_key("writeEpoch"));
    assert!(!obj.contains_key("expectedBaseWriterId"));
    assert!(!obj.contains_key("expectedBaseEpoch"));
    assert!(!obj.contains_key("expectedBaseSequence"));

    // 旧版不含基线字段的 JSON 必须向后兼容反序列化为 None
    let legacy_decoded: LayoutSnapshot =
        serde_json::from_value(default_json).expect("deserialize legacy default layout");
    assert_eq!(legacy_decoded, LayoutSnapshot::default_main());

    let mut versioned = LayoutSnapshot::default_main();
    versioned.write_sequence = Some(3);
    versioned.writer_id = Some("win-main-1".to_string());
    versioned.write_epoch = Some(2);
    versioned.expected_base_writer_id = Some("win-main-0".to_string());
    versioned.expected_base_epoch = Some(1);
    versioned.expected_base_sequence = Some(2);
    let encoded = serde_json::to_value(&versioned).expect("serialize versioned layout");
    assert_eq!(encoded["writeSequence"], serde_json::json!(3));
    assert_eq!(encoded["writerId"], serde_json::json!("win-main-1"));
    assert_eq!(encoded["writeEpoch"], serde_json::json!(2));
    assert_eq!(
        encoded["expectedBaseWriterId"],
        serde_json::json!("win-main-0")
    );
    assert_eq!(encoded["expectedBaseEpoch"], serde_json::json!(1));
    assert_eq!(encoded["expectedBaseSequence"], serde_json::json!(2));

    let decoded: LayoutSnapshot =
        serde_json::from_value(encoded).expect("deserialize versioned layout");
    assert_eq!(decoded, versioned);
}

#[test]
fn ai_generate_commit_request_optional_binding_fields_preserve_backward_compatibility() {
    let legacy_json = serde_json::json!({
        "repoId": "repo-1",
        "requestId": "ai-req-legacy",
        "operationId": "op-ai-legacy",
        "indexVersion": 3,
        "commitMode": "normal",
        "baseOid": "0123456789abcdef0123456789abcdef01234567",
        "draftRevision": 1
    });
    let legacy_req: AiGenerateCommitRequest =
        serde_json::from_value(legacy_json.clone()).expect("deserialize legacy ai request");
    assert_eq!(legacy_req.config_version, None);
    assert_eq!(legacy_req.expected_base_url, None);
    assert_eq!(legacy_req.expected_model, None);
    assert_eq!(
        serde_json::to_value(&legacy_req).expect("re-serialize legacy ai request"),
        legacy_json
    );

    let bound_req = AiGenerateCommitRequest {
        repo_id: "repo-1".to_string(),
        request_id: "ai-req-bound".to_string(),
        operation_id: "op-ai-bound".to_string(),
        index_version: 5,
        commit_mode: AiCommitMode::Amend,
        base_oid: Some("abcdef0123456789abcdef0123456789abcdef01".to_string()),
        draft_revision: 2,
        config_version: Some(7),
        expected_base_url: Some("https://private.example.com/v1".to_string()),
        expected_model: Some("custom-model-v2".to_string()),
    };
    let encoded = serde_json::to_value(&bound_req).expect("serialize bound ai request");
    assert_eq!(encoded["configVersion"], serde_json::json!(7));
    assert_eq!(
        encoded["expectedBaseUrl"],
        serde_json::json!("https://private.example.com/v1")
    );
    assert_eq!(
        encoded["expectedModel"],
        serde_json::json!("custom-model-v2")
    );
    let roundtrip: AiGenerateCommitRequest =
        serde_json::from_value(encoded).expect("deserialize bound ai request");
    assert_eq!(roundtrip, bound_req);
}

#[test]
fn sanitize_diagnostic_redacts_shared_key_colon_headers_hyphen_patterns_and_is_idempotent() {
    let exact_cases = [
        (
            "X-Auth-Token: SharedKey demo:YWJjZA==",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "x-auth-token: sharedkey demo:YWJjZA==",
            "x-auth-token: [REDACTED]",
        ),
        (
            "Authorization: SharedKey account:YWJjZA==",
            "Authorization: [REDACTED]",
        ),
        (
            "Proxy-Authorization: SharedKey proxyacct:YWJjZA==",
            "Proxy-Authorization: [REDACTED]",
        ),
        (
            "X-Auth-Token: SharedKeyLite liteacct:YWJjZA==",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "X-Auth-Token: SharedKey demo:YWJjZA== extra_sig:9988==",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "X-Auth-Token: [REDACTED] demo:YWJjZA==",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "X-Api-Key: SharedKey apiacct:c2VjcmV0PQ==",
            "X-Api-Key: [REDACTED]",
        ),
        (
            "X-Access-Token: CustomScheme acc:dG9rZW4=",
            "X-Access-Token: [REDACTED]",
        ),
        (
            "X-Custom-Secret: SharedKey svc:c2VjcmV0X3ZhbA==",
            "X-Custom-Secret: [REDACTED]",
        ),
        (
            "X-Service-Credential: CustomScheme cred_user:Y3JlZF9wYXNz== extra_part",
            "X-Service-Credential: [REDACTED]",
        ),
        (
            "X-Custom-Key: MyKeyScheme kid:a2V5X3ZhbA==",
            "X-Custom-Key: [REDACTED]",
        ),
        (
            "X-Service-Auth: SharedKey tenant:YXV0aF92YWw=",
            "X-Service-Auth: [REDACTED]",
        ),
        (
            "X-User-Password: my secret:p@ss&w0rd==",
            "X-User-Password: [REDACTED]",
        ),
        (
            "X-Auth-Token: Basic dXNlcjpwYXNz==",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "X-Auth-Token: Digest username=\"alice\", realm=\"api\", nonce=\"abc123\", response=\"deadbeef\"",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "X-Auth-Token: AWS4-HMAC-SHA256 Credential=AKIA1234/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=cafebabe",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            r#"{"error": "X-Auth-Token: SharedKey demo:YWJjZA==", "ok": true}"#,
            r#"{"error": "X-Auth-Token: [REDACTED]", "ok": true}"#,
        ),
        (
            r#"{"error": "Authorization: SharedKey account:YWJjZA==", "ok": true}"#,
            r#"{"error": "Authorization: [REDACTED]", "ok": true}"#,
        ),
        (
            r#"{"error": "X-Auth-Token: Digest username=\"alice\", response=\"deadbeef\"", "ok": true}"#,
            r#"{"error": "X-Auth-Token: [REDACTED]", "ok": true}"#,
        ),
        (
            r#"\"error\": \"X-Auth-Token: SharedKey demo:YWJjZA==\", \"ok\": true"#,
            r#"\"error\": \"X-Auth-Token: [REDACTED]\", \"ok\": true"#,
        ),
        (
            r#"X-Auth-Token: Digest username=\"alice\", response=\"deadbeef\""#,
            "X-Auth-Token: [REDACTED]",
        ),
        (
            r#"{"error": "token=Basic ", "ok": true}"#,
            r#"{"error": "token=[REDACTED] ", "ok": true}"#,
        ),
        (
            "failed (X-Auth-Token: SharedKey demo:YWJjZA==) status=401",
            "failed (X-Auth-Token: [REDACTED]) status=401",
        ),
        (
            "headers=[X-Auth-Token: SharedKey demo:YWJjZA==, X-Safe: ok]",
            "headers=[X-Auth-Token: [REDACTED], X-Safe: ok]",
        ),
        (
            "X-Auth-Token: SharedKey demo:YWJjZA==\nCo-authored-by: Alice <alice@example.com>\nX-Safe-Header: visible_ok",
            "X-Auth-Token: [REDACTED]\nCo-authored-by: Alice <alice@example.com>\nX-Safe-Header: visible_ok",
        ),
    ];

    let forbidden_fragments = [
        "demo:YWJjZA==",
        "account:YWJjZA==",
        "YWJjZA==",
        "demo:",
        "account:",
        "proxyacct",
        "liteacct",
        "extra_sig",
        "9988==",
        "apiacct",
        "c2VjcmV0PQ==",
        "dG9rZW4=",
        "c2VjcmV0X3ZhbA==",
        "cred_user",
        "Y3JlZF9wYXNz==",
        "extra_part",
        "a2V5X3ZhbA==",
        "YXV0aF92YWw=",
        "p@ss&w0rd==",
        "dXNlcjpwYXNz==",
        "deadbeef",
        "AKIA1234",
        "cafebabe",
    ];

    for (raw, expected) in exact_cases {
        let pass1 = sanitize_diagnostic(raw);
        let pass2 = sanitize_diagnostic(&pass1);
        let pass3 = sanitize_diagnostic(&pass2);

        assert_eq!(pass1, expected, "first redaction pass mismatch for {raw:?}");
        assert_eq!(
            pass2, pass1,
            "second redaction pass must be strictly idempotent for {raw:?}"
        );
        assert_eq!(
            pass3, pass1,
            "third redaction pass must be strictly idempotent for {raw:?}"
        );
        assert!(
            !pass1.contains("[REDACTED][REDACTED]") && !pass1.contains("[REDACTED] [REDACTED]"),
            "placeholder inflation detected in {pass1:?}"
        );
        for secret in forbidden_fragments {
            assert!(
                !pass1.contains(secret),
                "secret fragment {secret:?} leaked in {pass1:?} from {raw:?}"
            );
        }
    }

    // 结构化 JSON 嵌套对象同样覆盖自定义连字符敏感头键与含冒号认证头日志字符串
    let nested = sanitize_json_value(serde_json::json!({
        "X-Custom-Key": "kid:secret_key_val==",
        "X-Service-Auth": "SharedKey tenant:auth_secret==",
        "X-Service-Credential": "CustomScheme user:cred_secret==",
        "X-Custom-Secret": "svc:custom_secret==",
        "logs": [
            "X-Auth-Token: SharedKey demo:YWJjZA==",
            "Authorization: SharedKey account:YWJjZA=="
        ],
        "Co-authored-by": "Alice <alice@example.com>"
    }));
    let nested_str = serde_json::to_string(&nested).expect("serialize sanitized nested json");
    for leaked in [
        "secret_key_val==",
        "auth_secret==",
        "cred_secret==",
        "custom_secret==",
        "demo:YWJjZA==",
        "account:YWJjZA==",
        "YWJjZA==",
    ] {
        assert!(
            !nested_str.contains(leaked),
            "nested json leaked {leaked:?}: {nested_str}"
        );
    }
    assert!(nested_str.contains("Alice <alice@example.com>"));
}

#[test]
fn sanitize_diagnostic_redacts_http_headers_base64_padding_multiparam_and_is_strictly_idempotent() {
    let samples = [
        "X-Auth-Token: Token YWJjZA==",
        "x-auth-token: token YWJjZA==",
        "X-Api-Key: Token YWJjZA==",
        "X-Api-Key: ApiKey c2VjcmV0PQ==",
        "X-Api-Key: CustomScheme YWJjZA==",
        "X-Api-Key: part1_secret; extra=part2_secret",
        "Authorization: Token YWJjZA==",
        "authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig==",
        "Authorization: Digest username=\"alice\", realm=\"api\", nonce=\"abc123\", response=\"deadbeef\"",
        "Authorization: AWS4-HMAC-SHA256 Credential=AKIA1234/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=cafebabe",
        "Proxy-Authorization: Basic dXNlcjpwYXNz==",
        "Cookie: session=YWJjZA==; csrftoken=csrf_secret_99",
        "Set-Cookie: sid=YWJjZA==; Path=/; HttpOnly; Secure",
        "X-Auth-Token: Token YWJjZA==\nX-Api-Key: raw_key_val\nCookie: a=1; b=2\nX-Safe-Header: visible_ok",
        "token=tok_val_1 api_key=key_val_2 [token=bracketed_3] (Bearer bearer_4)",
        "https://alice:p@ss==@example.com/v1 Basic dXNlcjpwYXNz== sk-proj-1234567890abcdef",
    ];

    let forbidden_secrets = [
        "YWJjZA==",
        "c2VjcmV0PQ==",
        "part1_secret",
        "part2_secret",
        "eyJhbGciOiJIUzI1NiJ9.payload.sig==",
        "deadbeef",
        "AKIA1234",
        "cafebabe",
        "dXNlcjpwYXNz==",
        "csrf_secret_99",
        "raw_key_val",
        "tok_val_1",
        "key_val_2",
        "bracketed_3",
        "bearer_4",
        "p@ss==",
        "sk-proj-1234567890abcdef",
    ];

    for raw in samples {
        let once = sanitize_diagnostic(raw);
        let twice = sanitize_diagnostic(&once);
        let thrice = sanitize_diagnostic(&twice);

        assert_eq!(
            twice, once,
            "sanitize_diagnostic must be strictly idempotent for {raw:?}: once={once:?}, twice={twice:?}"
        );
        assert_eq!(thrice, once, "third pass must remain identical for {raw:?}");
        assert!(
            !once.contains("[REDACTED]]")
                || raw.contains('[') && once.contains("[[REDACTED]]")
                || raw.contains("[token=") && once.contains("[token=[REDACTED]]"),
            "unexpected trailing bracket artifact in {once:?} from {raw:?}"
        );

        for secret in forbidden_secrets {
            assert!(
                !once.contains(secret),
                "secret {secret:?} leaked in {once:?} from {raw:?}"
            );
        }
    }

    // 显式核对关键整值脱敏与多行隔离
    assert_eq!(
        sanitize_diagnostic("X-Auth-Token: Token YWJjZA=="),
        "X-Auth-Token: [REDACTED]"
    );
    assert_eq!(
        sanitize_diagnostic("Authorization: Token YWJjZA=="),
        "Authorization: [REDACTED]"
    );
    assert_eq!(
        sanitize_diagnostic("Cookie: session=YWJjZA==; csrftoken=xyz"),
        "Cookie: [REDACTED]"
    );
    assert_eq!(
        sanitize_diagnostic("Set-Cookie: sid=YWJjZA==; Path=/; HttpOnly"),
        "Set-Cookie: [REDACTED]"
    );
    assert_eq!(
        sanitize_diagnostic("X-Auth-Token: Token YWJjZA==\nX-Safe: ok"),
        "X-Auth-Token: [REDACTED]\nX-Safe: ok"
    );
    assert_eq!(sanitize_diagnostic("token=[REDACTED]"), "token=[REDACTED]");
    assert_eq!(
        sanitize_diagnostic("[token=secret123]"),
        "[token=[REDACTED]]"
    );
    assert_eq!(
        sanitize_diagnostic(&sanitize_diagnostic("[token=secret123]")),
        "[token=[REDACTED]]"
    );
}

#[test]
fn diff_request_and_response_optional_commit_parent_fields_preserve_m10_golden_json() {
    let legacy_req = DiffRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "src/lib.rs".to_string(),
        basis: DiffBasis::Unstaged,
        ignore_whitespace: true,
        state_version: 4,
        index_version: 2,
        request_id: Some("diff-req-1".to_string()),
        hunk_index: Some(0),
        chunk_index: Some(0),
        commit_oid: None,
        parent_oid: None,
    };
    let encoded_req = serde_json::to_value(&legacy_req).expect("serialize legacy DiffRequest");
    let req_obj = encoded_req.as_object().expect("DiffRequest JSON object");
    assert!(!req_obj.contains_key("commitOid"));
    assert!(!req_obj.contains_key("parentOid"));
    let decoded_req: DiffRequest =
        serde_json::from_value(encoded_req).expect("deserialize legacy DiffRequest");
    assert_eq!(decoded_req, legacy_req);

    let commit_req = DiffRequest {
        basis: DiffBasis::Commit,
        commit_oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
        parent_oid: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
        ..legacy_req
    };
    let encoded_commit_req =
        serde_json::to_value(&commit_req).expect("serialize commit DiffRequest");
    assert_eq!(
        encoded_commit_req["commitOid"],
        serde_json::json!("cccccccccccccccccccccccccccccccccccccccc")
    );
    assert_eq!(
        encoded_commit_req["parentOid"],
        serde_json::json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    let decoded_commit_req: DiffRequest =
        serde_json::from_value(encoded_commit_req).expect("deserialize commit DiffRequest");
    assert_eq!(decoded_commit_req, commit_req);

    let root_req_json = serde_json::json!({
        "repoId": "repo-1",
        "repoPath": "README.md",
        "basis": "Commit",
        "ignoreWhitespace": false,
        "stateVersion": 11,
        "indexVersion": 4,
        "requestId": "commit-diff-req-root",
        "hunkIndex": 0,
        "chunkIndex": 0,
        "commitOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "parentOid": null
    });
    let root_req: DiffRequest =
        serde_json::from_value(root_req_json).expect("deserialize root commit DiffRequest");
    assert_eq!(
        root_req.commit_oid.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(root_req.parent_oid, None);

    let legacy_res = DiffResponse {
        repo_id: "repo-1".to_string(),
        repo_path: "src/main.ts".to_string(),
        display_path: "src/main.ts".to_string(),
        basis: DiffBasis::Unstaged,
        kind: DiffKind::Text,
        state_version: 5,
        index_version: 3,
        request_id: Some("diff-req-text-1".to_string()),
        ignore_whitespace: false,
        source_fingerprint: "sha256:text-sample".to_string(),
        total_lines: 0,
        total_bytes: 0,
        max_line_chars: 0,
        summary_only: false,
        truncated_reasons: Vec::new(),
        old_mode: Some("100644".to_string()),
        new_mode: Some("100644".to_string()),
        old_path: None,
        new_path: None,
        hunk_count: 0,
        chunk_index: 0,
        total_chunks: 1,
        offset_lines: 0,
        offset_bytes: 0,
        lines: Vec::new(),
        chunks: Vec::new(),
        content_text: None,
        image_diff: None,
        commit_oid: None,
        parent_oid: None,
    };
    let encoded_res = serde_json::to_value(&legacy_res).expect("serialize legacy DiffResponse");
    let res_obj = encoded_res.as_object().expect("DiffResponse JSON object");
    assert!(!res_obj.contains_key("commitOid"));
    assert!(!res_obj.contains_key("parentOid"));
    let decoded_res: DiffResponse =
        serde_json::from_value(encoded_res).expect("deserialize legacy DiffResponse");
    assert_eq!(decoded_res, legacy_res);
}

#[test]
fn app_bootstrap_response_isolated_mode_is_optional_strict_bool_and_matches_process_runner() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("构建单线程 Tokio 测试运行时必须成功");
    rt.block_on(async {
        let temp_root = platform::ExclusiveTempDir::new_or_panic("turret-ipc-bootstrap-iso");
        let app_data = temp_root.path().join("app-data");
        let fake_bin = temp_root.path().join("bin");
        std::fs::create_dir_all(&app_data).expect("创建临时应用数据目录必须成功");
        std::fs::create_dir_all(&fake_bin).expect("创建受控临时 bin 目录必须成功");

        // 1. 使用完全独立的 EnvFixState 与受控探针（不触碰共享 EnvFixState、不触发宿主登录 Shell 或真实 Git 探针）
        let non_iso_env = crate::env_fix::EnvFixState::new_with_initial_system_path(
            fake_bin.as_os_str().to_os_string(),
        );
        let non_iso_runner = crate::env_fix::ProcessRunner::new(non_iso_env.clone());
        let non_isolated = app_bootstrap_with_env_and_probe(
            Ok(app_data.clone()),
            &non_iso_env,
            false,
            |_| async { (true, Some("git version 2.54.0-stub".to_string())) },
        )
        .await
        .expect("受控非隔离引导必须成功");
        assert_eq!(
            non_isolated.isolated_mode,
            Some(non_iso_runner.is_d0_isolated()),
            "非隔离引导响应的 isolatedMode 必须与同一 EnvFixState 下 ProcessRunner 的隔离判定严格一致"
        );
        assert_eq!(
            non_isolated.git_version.as_deref(),
            Some("git version 2.54.0-stub"),
            "应直接使用受控探针返回结果而非调用宿主真实 Git"
        );

        // 2. 在独立 EnvFixState 上启用 D0 隔离配置后，响应 isolated_mode 必须与同源 ProcessRunner 均为 true，
        //    且即使开启后台刷新开关也不触发宿主登录 Shell（EnvFixState 仍停留在 Fallback 状态）
        let iso_root = temp_root.path().join("iso-root");
        let iso_cfg = crate::prepare_isolated_runtime_from_value(Some(iso_root.as_os_str()))
            .expect("准备临时 D0 隔离配置必须成功")
            .expect("传入临时隔离根路径时必须返回启用后的隔离配置");
        let iso_env = crate::env_fix::EnvFixState::new_with_initial_system_path(
            fake_bin.as_os_str().to_os_string(),
        );
        iso_env.configure_isolation(iso_cfg.git_env_overrides());
        let iso_runner = crate::env_fix::ProcessRunner::new(iso_env.clone());
        assert!(
            iso_runner.is_d0_isolated(),
            "已配置隔离态的独立 EnvFixState 构造出的 ProcessRunner 必须处于 D0 隔离模式"
        );

        let isolated = app_bootstrap_with_env_and_probe(
            Ok(iso_cfg.app_data_dir.clone()),
            &iso_env,
            true,
            |_| async { (true, Some("git version 2.54.0-isolated-stub".to_string())) },
        )
        .await
        .expect("受控隔离引导必须成功");
        assert_eq!(
            isolated.isolated_mode,
            Some(true),
            "隔离引导响应必须返回 isolatedMode == Some(true)"
        );
        assert_eq!(
            isolated.isolated_mode,
            Some(iso_runner.is_d0_isolated()),
            "隔离引导响应的 isolatedMode 必须与同源 ProcessRunner 一致"
        );
        assert_eq!(
            iso_env.snapshot().status,
            crate::env_fix::EnvPathStatus::Fallback,
            "隔离模式下引导绝不得触发真实宿主登录 Shell 刷新"
        );

        let encoded_iso = serde_json::to_value(&isolated).expect("序列化隔离引导响应必须成功");
        assert_eq!(encoded_iso["isolatedMode"], serde_json::json!(true));

        // 3. 省略 isolatedMode 的旧 JSON 向后兼容反序列化为 None，且重序列化不写出该字段
        let mut legacy_val = encoded_iso.clone();
        legacy_val
            .as_object_mut()
            .expect("引导响应 JSON 必须是对象")
            .remove("isolatedMode");
        let legacy_decoded: AppBootstrapResponse =
            serde_json::from_value(legacy_val.clone()).expect("缺省 isolatedMode 的旧响应必须兼容反序列化");
        assert_eq!(legacy_decoded.isolated_mode, None);
        assert_eq!(
            serde_json::to_value(&legacy_decoded).expect("重新序列化旧引导响应必须成功"),
            legacy_val
        );

        // 4. 显式 null、字符串、数字、对象与数组均必须被严格拒绝（与 TS 生产入口校验完全一致）
        for bad_val in [
            serde_json::Value::Null,
            serde_json::json!("true"),
            serde_json::json!(1),
            serde_json::json!({}),
            serde_json::json!([]),
        ] {
            let mut bad_json = legacy_val.clone();
            bad_json
                .as_object_mut()
                .expect("引导响应 JSON 必须是对象")
                .insert("isolatedMode".to_string(), bad_val.clone());
            assert!(
                serde_json::from_value::<AppBootstrapResponse>(bad_json).is_err(),
                "非布尔类型或显式 null 的 isolatedMode 必须反序列化失败，样本: {bad_val:?}"
            );
        }
    });
}
