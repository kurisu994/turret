use super::*;
use crate::ipc::AppErrorCode;

fn valid_apply_hunk_request() -> ApplyHunkRequest {
    ApplyHunkRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "src/main.rs".to_string(),
        basis: DiffBasis::Unstaged,
        action: HunkAction::Stage,
        hunk_index: 0,
        hunk_id: Some("hunk-0".to_string()),
        source_fingerprint: "sha256:abcdef0123456789".to_string(),
        ignore_whitespace: false,
        operation_id: "op-hunk-1".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    }
}

#[test]
fn apply_hunk_request_roundtrips_camel_case_and_denies_unknown_fields() {
    let req = valid_apply_hunk_request();
    let json_val = serde_json::to_value(&req).expect("serialize ApplyHunkRequest");
    assert_eq!(json_val["repoId"], "repo-1");
    assert_eq!(json_val["repoPath"], "src/main.rs");
    assert_eq!(json_val["basis"], "Unstaged");
    assert_eq!(json_val["action"], "Stage");
    assert_eq!(json_val["hunkIndex"], 0);
    assert_eq!(json_val["hunkId"], "hunk-0");
    assert_eq!(json_val["sourceFingerprint"], "sha256:abcdef0123456789");
    assert_eq!(json_val["ignoreWhitespace"], false);
    assert_eq!(json_val["operationId"], "op-hunk-1");
    assert_eq!(json_val["expectedStateVersion"], 1);
    assert_eq!(json_val["expectedIndexVersion"], 1);

    let parsed: ApplyHunkRequest =
        serde_json::from_value(json_val).expect("deserialize ApplyHunkRequest");
    assert_eq!(parsed, req);

    let bad_json = serde_json::json!({
        "repoId": "repo-1",
        "repoPath": "src/main.rs",
        "basis": "Unstaged",
        "action": "Stage",
        "hunkIndex": 0,
        "sourceFingerprint": "sha256:abc",
        "ignoreWhitespace": false,
        "operationId": "op-1",
        "expectedStateVersion": 1,
        "expectedIndexVersion": 1,
        "unexpectedField": true
    });
    assert!(
        serde_json::from_value::<ApplyHunkRequest>(bad_json).is_err(),
        "unknown field must be rejected by deny_unknown_fields"
    );
}

#[test]
fn apply_hunk_validation_enforces_basis_action_matrix_and_whitespace_guard() {
    // 合法组合：Unstaged + Stage / Discard，Staged + Unstage
    let mut req = valid_apply_hunk_request();
    assert!(validate_apply_hunk_request(&req).is_ok());

    req.action = HunkAction::Discard;
    assert!(validate_apply_hunk_request(&req).is_ok());

    req.basis = DiffBasis::Staged;
    req.action = HunkAction::Unstage;
    assert!(validate_apply_hunk_request(&req).is_ok());

    // 非法组合必须明确拒绝
    for (basis, action) in [
        (DiffBasis::Unstaged, HunkAction::Unstage),
        (DiffBasis::Staged, HunkAction::Stage),
        (DiffBasis::Staged, HunkAction::Discard),
        (DiffBasis::Commit, HunkAction::Stage),
        (DiffBasis::Commit, HunkAction::Unstage),
        (DiffBasis::Commit, HunkAction::Discard),
    ] {
        let mut invalid = valid_apply_hunk_request();
        invalid.basis = basis;
        invalid.action = action;
        let err = validate_apply_hunk_request(&invalid)
            .expect_err("illegal basis+action combination must fail");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    // 忽略空白开启时必须拒绝
    let mut ws_req = valid_apply_hunk_request();
    ws_req.ignore_whitespace = true;
    let err = validate_apply_hunk_request(&ws_req).expect_err("ignore_whitespace=true must fail");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert!(err.message.contains("忽略空白"));

    // hunkId 与 hunkIndex 错配必须拒绝
    let mut mismatched = valid_apply_hunk_request();
    mismatched.hunk_index = 2;
    mismatched.hunk_id = Some("hunk-0".to_string());
    let err = validate_apply_hunk_request(&mismatched).expect_err("mismatched hunkId must fail");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
}

#[test]
fn m12_validation_rejects_traversal_absolute_nul_and_git_admin_paths() {
    use crate::platform::PlatformTarget;

    // 1. 全平台公共非法路径
    for bad_path in [
        "",
        "/etc/passwd",
        "../outside.txt",
        "a/../../outside.txt",
        ".git/config",
        "sub/.GIT/HEAD",
        "foo\0bar.txt",
        // P2-03：gitraw 十六进制与字面编码反例（与前端 TS 校验严格对称）
        "gitraw:00",
        "gitraw:2e2e2f78",
        "gitraw:2f6574632f706173737764",
        "gitraw:2e6769742f636f6e666967",
        "gitraw:lit:../x",
        "gitraw:lit:/etc/passwd",
        "gitraw:lit:.git/config",
        "gitraw:lit:a/../../b",
    ] {
        let mut hunk = valid_apply_hunk_request();
        hunk.repo_path = bad_path.to_string();
        assert_eq!(
            validate_apply_hunk_request(&hunk)
                .expect_err("bad hunk path must fail")
                .code,
            AppErrorCode::InvalidInput,
            "path '{bad_path}' should fail in ApplyHunkRequest"
        );

        let discard = DiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec![bad_path.to_string()],
            expected_targets: vec![DiscardExpectedTarget {
                repo_path: bad_path.to_string(),
                kind: DiscardTargetKind::RegularFile,
                content_sha256: Some(format!("sha256:{}", "a".repeat(64))),
                byte_len: Some(1),
                identity_token: Some("1:0:1".to_string()),
                directory_entries: None,
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-1".to_string(),
            }],
            operation_id: "op-discard-1".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        };
        assert_eq!(
            validate_discard_files_request(&discard)
                .expect_err("bad discard path must fail")
                .code,
            AppErrorCode::InvalidInput,
            "path '{bad_path}' should fail in DiscardFilesRequest"
        );

        let ignore = AppendGitignoreRequest {
            repo_id: "repo-1".to_string(),
            repo_path: bad_path.to_string(),
            mode: IgnoreRuleMode::ExactPath,
            expected_is_directory: false,
            expected_rule: "/placeholder".to_string(),
            operation_id: "op-ignore-1".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        };
        assert_eq!(
            validate_append_gitignore_request(&ignore)
                .expect_err("bad gitignore path must fail")
                .code,
            AppErrorCode::InvalidInput,
            "path '{bad_path}' should fail in AppendGitignoreRequest"
        );
    }

    // 2. P1-R5-05：区分 POSIX 与 Windows 路径规则
    //    Windows 必须严格拒绝反斜杠绝对路径、盘符前缀、反斜杠 `..` 穿越与 `.git` 段
    for win_bad in [
        "\\windows\\system32",
        "\\draft.txt",
        "C:\\repo\\file.txt",
        "a\\..\\outside.txt",
        "cache\\..\\empty",
        "sub\\.git\\HEAD",
    ] {
        let mut hunk = valid_apply_hunk_request();
        hunk.repo_path = win_bad.to_string();
        assert_eq!(
            validation::validate_apply_hunk_request_for_target(&hunk, PlatformTarget::Windows)
                .expect_err("Windows must reject backslash traversal/root/drive")
                .code,
            AppErrorCode::InvalidInput,
            "Windows should reject '{win_bad}'"
        );
        let prep = PrepareDiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec![win_bad.to_string()],
        };
        assert_eq!(
            validation::validate_prepare_discard_files_request_for_target(
                &prep,
                PlatformTarget::Windows
            )
            .expect_err("Windows prepare must reject backslash path")
            .code,
            AppErrorCode::InvalidInput
        );
    }

    //    POSIX 必须放行合法字面反斜杠文件名与子目录名（如 `\draft.txt`、`cache\..\empty`）
    let sha = format!("sha256:{}", "a".repeat(64));
    for posix_ok in [
        "\\draft.txt",
        "cache\\..\\empty",
        "u/cache\\..\\empty",
        "u/cache\\..\\empty/item.txt",
    ] {
        let mut hunk = valid_apply_hunk_request();
        hunk.repo_path = posix_ok.to_string();
        assert!(
            validation::validate_apply_hunk_request_for_target(&hunk, PlatformTarget::MacOs)
                .is_ok(),
            "POSIX must accept '{posix_ok}'"
        );
        let prep = PrepareDiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec![posix_ok.to_string()],
        };
        assert!(
            validation::validate_prepare_discard_files_request_for_target(
                &prep,
                PlatformTarget::MacOs
            )
            .is_ok(),
            "POSIX prepare must accept '{posix_ok}'"
        );
        let discard = DiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec![posix_ok.to_string()],
            expected_targets: vec![DiscardExpectedTarget {
                repo_path: posix_ok.to_string(),
                kind: DiscardTargetKind::RegularFile,
                content_sha256: Some(sha.clone()),
                byte_len: Some(12),
                identity_token: Some("1:0:1".to_string()),
                directory_entries: None,
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-1".to_string(),
            }],
            operation_id: "op-posix-ok".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        };
        assert!(
            validation::validate_discard_files_request_for_target(
                &discard,
                PlatformTarget::MacOs
            )
            .is_ok(),
            "POSIX discard must accept '{posix_ok}'"
        );
        let ignore = AppendGitignoreRequest {
            repo_id: "repo-1".to_string(),
            repo_path: posix_ok.to_string(),
            mode: IgnoreRuleMode::ExactPath,
            expected_is_directory: false,
            expected_rule: format!("/{posix_ok}"),
            operation_id: "op-posix-ign".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        };
        assert!(
            validation::validate_append_gitignore_request_for_target(
                &ignore,
                PlatformTarget::MacOs
            )
            .is_ok(),
            "POSIX append_gitignore must accept '{posix_ok}'"
        );
    }

    //    POSIX 目录确认的 directoryEntries 中包含 `u/cache\..\empty` 同样必须通过校验
    let dir_discard = DiscardFilesRequest {
        repo_id: "repo-1".to_string(),
        paths: vec!["u".to_string()],
        expected_targets: vec![DiscardExpectedTarget {
            repo_path: "u".to_string(),
            kind: DiscardTargetKind::Directory,
            content_sha256: Some(sha),
            byte_len: None,
            identity_token: Some("1:0:9".to_string()),
            directory_entries: Some(vec![
                "u/a.txt".to_string(),
                "u/cache\\..\\empty".to_string(),
            ]),
            preparation_token: "prep-0123456789abcdef0123456789abcdef-1-2".to_string(),
        }],
        operation_id: "op-posix-dir".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    assert!(
        validation::validate_discard_files_request_for_target(
            &dir_discard,
            PlatformTarget::MacOs
        )
        .is_ok()
    );
    assert_eq!(
        validation::validate_discard_files_request_for_target(
            &dir_discard,
            PlatformTarget::Windows
        )
        .expect_err("Windows must reject cache\\..\\empty in directoryEntries")
        .code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn discard_and_gitignore_requests_enforce_versions_and_camel_case() {
    let empty_discard = DiscardFilesRequest {
        repo_id: "repo-1".to_string(),
        paths: Vec::new(),
        expected_targets: Vec::new(),
        operation_id: "op-1".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    assert_eq!(
        validate_discard_files_request(&empty_discard)
            .expect_err("empty paths must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let zero_ver_ignore = AppendGitignoreRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "logs/app.log".to_string(),
        mode: IgnoreRuleMode::Extension,
        expected_is_directory: false,
        expected_rule: "*.log".to_string(),
        operation_id: "op-2".to_string(),
        expected_state_version: 0,
        expected_index_version: 1,
    };
    assert_eq!(
        validate_append_gitignore_request(&zero_ver_ignore)
            .expect_err("expectedStateVersion=0 must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let ok_ignore = AppendGitignoreRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "logs/app.log".to_string(),
        mode: IgnoreRuleMode::Directory,
        expected_is_directory: false,
        expected_rule: "/logs/".to_string(),
        operation_id: "op-3".to_string(),
        expected_state_version: 2,
        expected_index_version: 1,
    };
    assert!(validate_append_gitignore_request(&ok_ignore).is_ok());
    let serialized = serde_json::to_value(&ok_ignore).expect("serialize AppendGitignoreRequest");
    assert_eq!(serialized["mode"], "Directory");
    assert_eq!(serialized["repoPath"], "logs/app.log");
    assert_eq!(serialized["expectedIsDirectory"], false);
    assert_eq!(serialized["expectedRule"], "/logs/");
}

#[test]
fn m12_r2_contract_rejects_overlapping_discard_paths_and_validates_required_confirmation_fields() {
    let fp = format!("sha256:{}", "a".repeat(64));

    // P1-05：重叠父子路径必须拒绝
    let overlap_req = DiscardFilesRequest {
        repo_id: "repo-1".to_string(),
        paths: vec!["dir".to_string(), "dir/a.txt".to_string()],
        expected_targets: vec![
            DiscardExpectedTarget {
                repo_path: "dir".to_string(),
                kind: DiscardTargetKind::Directory,
                content_sha256: Some(fp.clone()),
                byte_len: None,
                identity_token: Some("1:0:10".to_string()),
                directory_entries: Some(vec!["dir/a.txt".to_string()]),
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-9".to_string(),
            },
            DiscardExpectedTarget {
                repo_path: "dir/a.txt".to_string(),
                kind: DiscardTargetKind::RegularFile,
                content_sha256: Some(fp.clone()),
                byte_len: Some(4),
                identity_token: Some("1:0:11".to_string()),
                directory_entries: None,
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-9".to_string(),
            },
        ],
        operation_id: "op-overlap".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    assert_eq!(
        validate_discard_files_request(&overlap_req)
            .expect_err("overlapping parent/child paths must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // P0-04：合法 expectedTargets 往返序列化与不匹配拦截
    let valid_expected = DiscardFilesRequest {
        repo_id: "repo-1".to_string(),
        paths: vec!["a.txt".to_string(), "tmp_dir".to_string()],
        expected_targets: vec![
            DiscardExpectedTarget {
                repo_path: "a.txt".to_string(),
                kind: DiscardTargetKind::RegularFile,
                content_sha256: Some(fp.clone()),
                byte_len: Some(12),
                identity_token: Some("1:0:42".to_string()),
                directory_entries: None,
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-10".to_string(),
            },
            DiscardExpectedTarget {
                repo_path: "tmp_dir".to_string(),
                kind: DiscardTargetKind::Directory,
                content_sha256: Some(fp.clone()),
                byte_len: None,
                identity_token: Some("1:0:43".to_string()),
                directory_entries: Some(vec!["tmp_dir/child.txt".to_string()]),
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-10".to_string(),
            },
        ],
        operation_id: "op-exp-ok".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    assert!(validate_discard_files_request(&valid_expected).is_ok());
    let val = serde_json::to_value(&valid_expected).expect("serialize");
    let roundtrip: DiscardFilesRequest = serde_json::from_value(val).expect("deserialize");
    assert_eq!(roundtrip, valid_expected);

    // P0-04：JSON 省略或传入 null 的 expectedTargets 必须被 serde 直接拒绝
    for missing_or_null in [
        serde_json::json!({
            "repoId": "repo-1",
            "paths": ["a.txt"],
            "operationId": "op-missing",
            "expectedStateVersion": 1,
            "expectedIndexVersion": 1
        }),
        serde_json::json!({
            "repoId": "repo-1",
            "paths": ["a.txt"],
            "expectedTargets": null,
            "operationId": "op-null",
            "expectedStateVersion": 1,
            "expectedIndexVersion": 1
        }),
    ] {
        assert!(
            serde_json::from_value::<DiscardFilesRequest>(missing_or_null).is_err(),
            "omitted or null expectedTargets must fail deserialization"
        );
    }

    // P0-04：省略 identityToken、byteLen、directoryEntries 或目录成员为空数组均必须拒绝
    let mut no_identity = valid_expected.clone();
    no_identity.expected_targets[0].identity_token = None;
    assert_eq!(
        validate_discard_files_request(&no_identity)
            .expect_err("missing identityToken on RegularFile must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_identity_fmt = valid_expected.clone();
    bad_identity_fmt.expected_targets[0].identity_token = Some("not-a-triple".to_string());
    assert_eq!(
        validate_discard_files_request(&bad_identity_fmt)
            .expect_err("malformed identityToken must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut no_byte_len = valid_expected.clone();
    no_byte_len.expected_targets[0].byte_len = None;
    assert_eq!(
        validate_discard_files_request(&no_byte_len)
            .expect_err("missing byteLen on RegularFile must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut no_dir_entries = valid_expected.clone();
    no_dir_entries.expected_targets[1].directory_entries = None;
    assert_eq!(
        validate_discard_files_request(&no_dir_entries)
            .expect_err("missing directoryEntries on Directory must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut empty_dir_entries = valid_expected.clone();
    empty_dir_entries.expected_targets[1].directory_entries = Some(Vec::new());
    assert_eq!(
        validate_discard_files_request(&empty_dir_entries)
            .expect_err("empty directoryEntries on Directory must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // 缺少覆盖项时拒绝
    let mut incomplete = valid_expected.clone();
    incomplete.expected_targets = vec![incomplete.expected_targets[0].clone()];
    assert_eq!(
        validate_discard_files_request(&incomplete)
            .expect_err("incomplete expectedTargets must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // P1-08：JSON 省略或 null 的 expectedIsDirectory / expectedRule 必须被 serde 直接拒绝
    for bad_ignore_json in [
        serde_json::json!({
            "repoId": "repo-1",
            "repoPath": "src/cache",
            "mode": "Directory",
            "operationId": "op-ign-omit",
            "expectedStateVersion": 1,
            "expectedIndexVersion": 1
        }),
        serde_json::json!({
            "repoId": "repo-1",
            "repoPath": "src/cache",
            "mode": "Directory",
            "expectedIsDirectory": null,
            "expectedRule": null,
            "operationId": "op-ign-null",
            "expectedStateVersion": 1,
            "expectedIndexVersion": 1
        }),
        serde_json::json!({
            "repoId": "repo-1",
            "repoPath": "src/cache",
            "mode": "Directory",
            "expectedIsDirectory": true,
            "operationId": "op-ign-no-rule",
            "expectedStateVersion": 1,
            "expectedIndexVersion": 1
        }),
    ] {
        assert!(
            serde_json::from_value::<AppendGitignoreRequest>(bad_ignore_json).is_err(),
            "omitted or null expectedIsDirectory/expectedRule must fail deserialization"
        );
    }

    // P1-08：目录 + Extension 模式或含换行 expectedRule 拒绝
    let bad_dir_ext = AppendGitignoreRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "src/cache".to_string(),
        mode: IgnoreRuleMode::Extension,
        expected_is_directory: true,
        expected_rule: "*.cache".to_string(),
        operation_id: "op-bad-ext".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    assert_eq!(
        validate_append_gitignore_request(&bad_dir_ext)
            .expect_err("directory with Extension mode must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let bad_nl_rule = AppendGitignoreRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "logs/a.log".to_string(),
        mode: IgnoreRuleMode::ExactPath,
        expected_is_directory: false,
        expected_rule: "/logs/a.log\n/evil/".to_string(),
        operation_id: "op-bad-nl".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    assert_eq!(
        validate_append_gitignore_request(&bad_nl_rule)
            .expect_err("newline in expectedRule must fail")
            .code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn m12_r4_prepare_discard_contract_and_identity_token_u64_bounds() {
    let req = PrepareDiscardFilesRequest {
        repo_id: "repo-1".to_string(),
        paths: vec!["src/a.txt".to_string(), "tmp_dir".to_string()],
    };
    assert!(validate_prepare_discard_files_request(&req).is_ok());
    let json_val = serde_json::to_value(&req).expect("serialize PrepareDiscardFilesRequest");
    assert_eq!(json_val["repoId"], "repo-1");
    assert_eq!(json_val["paths"], serde_json::json!(["src/a.txt", "tmp_dir"]));
    let parsed: PrepareDiscardFilesRequest =
        serde_json::from_value(json_val).expect("deserialize PrepareDiscardFilesRequest");
    assert_eq!(parsed, req);

    // 未知字段拒绝
    let bad_unknown = serde_json::json!({
        "repoId": "repo-1",
        "paths": ["src/a.txt"],
        "extra": true
    });
    assert!(serde_json::from_value::<PrepareDiscardFilesRequest>(bad_unknown).is_err());

    // 空路径列表、越界路径、重叠路径拒绝
    assert_eq!(
        validate_prepare_discard_files_request(&PrepareDiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: Vec::new(),
        })
        .expect_err("empty paths must fail")
        .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_prepare_discard_files_request(&PrepareDiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec!["dir".to_string(), "dir/sub.txt".to_string()],
        })
        .expect_err("overlapping paths must fail")
        .code,
        AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_prepare_discard_files_request(&PrepareDiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec!["../outside.txt".to_string()],
        })
        .expect_err("traversal path must fail")
        .code,
        AppErrorCode::InvalidInput
    );

    // P2-R3-01：与前端 TS 完全对称的 identityToken u64 边界正反例
    let sha = format!("sha256:{}", "b".repeat(64));
    let check_token = |token: &str| {
        validate_discard_files_request(&DiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec!["src/a.txt".to_string()],
            expected_targets: vec![DiscardExpectedTarget {
                repo_path: "src/a.txt".to_string(),
                kind: DiscardTargetKind::RegularFile,
                content_sha256: Some(sha.clone()),
                byte_len: Some(1),
                identity_token: Some(token.to_string()),
                directory_entries: None,
                preparation_token: "prep-0123456789abcdef0123456789abcdef-1-1".to_string(),
            }],
            operation_id: "op-u64-bound".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        })
        .is_ok()
    };

    assert!(check_token("0:0:0"));
    assert!(check_token(
        "18446744073709551615:18446744073709551615:18446744073709551615"
    ));
    assert!(check_token("18446744073709551614:0:1"));
    for bad in [
        "18446744073709551616:0:1",
        "0:18446744073709551616:1",
        "0:0:18446744073709551616",
        "99999999999999999999:0:1",
        "184467440737095516150:0:1",
        "-1:0:1",
        "+1:0:1",
        "1:0",
        "1:0:1:2",
        "1:abc:1",
        "",
    ] {
        assert!(!check_token(bad), "identityToken '{bad}' must be rejected");
    }

    // P1-R5-03 / P1-R7-01：必填跨进程随机 preparationToken 格式正反例（含 Missing 目标与 JSON 省略/null 拒绝）
    let check_prep_token = |prep_tok: &str, kind: DiscardTargetKind| {
        let target = match kind {
            DiscardTargetKind::Missing => DiscardExpectedTarget {
                repo_path: "src/a.txt".to_string(),
                kind: DiscardTargetKind::Missing,
                content_sha256: None,
                byte_len: None,
                identity_token: None,
                directory_entries: None,
                preparation_token: prep_tok.to_string(),
            },
            _ => DiscardExpectedTarget {
                repo_path: "src/a.txt".to_string(),
                kind: DiscardTargetKind::RegularFile,
                content_sha256: Some(sha.clone()),
                byte_len: Some(1),
                identity_token: Some("1:0:1".to_string()),
                directory_entries: None,
                preparation_token: prep_tok.to_string(),
            },
        };
        validate_discard_files_request(&DiscardFilesRequest {
            repo_id: "repo-1".to_string(),
            paths: vec!["src/a.txt".to_string()],
            expected_targets: vec![target],
            operation_id: "op-prep-tok".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        })
        .is_ok()
    };
    assert!(check_prep_token(
        "prep-0123456789abcdef0123456789abcdef-1-1",
        DiscardTargetKind::RegularFile
    ));
    assert!(check_prep_token(
        "prep-fedcba9876543210fedcba9876543210-42-999",
        DiscardTargetKind::Missing
    ));
    for bad_prep in [
        "",
        "invalid",
        "prep-1-1",
        "prep-0123456789abcdef0123456789abcdef-0-1",
        "prep-0123456789abcdef0123456789abcdef-1-0",
        "prep-0123456789abcdef0123456789abcdef-1",
        "prep-0123456789abcdef0123456789abcdef-1-2-3",
        "prep-shortnonce-1-1",
        "prep-zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz-1-1",
        "prep-0123456789abcdef0123456789abcdef-abc-1",
        "prep-0123456789abcdef0123456789abcdef-18446744073709551616-1",
    ] {
        assert!(
            !check_prep_token(bad_prep, DiscardTargetKind::RegularFile),
            "preparationToken '{bad_prep}' must be rejected"
        );
    }
    for missing_prep_json in [
        serde_json::json!({
            "repoPath": "src/a.txt",
            "kind": "Missing"
        }),
        serde_json::json!({
            "repoPath": "src/a.txt",
            "kind": "Missing",
            "preparationToken": null
        }),
    ] {
        assert!(
            serde_json::from_value::<DiscardExpectedTarget>(missing_prep_json).is_err(),
            "omitted or null preparationToken must fail deserialization"
        );
    }

    // P1-R6-11：含制表符 TAB 的合法文件名精确 Ignore（gitraw:6109622e6c6f67 + expectedRule="/a\tb.log"）必须放行，
    // 而 NUL、CR、LF 及其他非法控制字符必须继续严格拒绝
    let tab_ignore_req = AppendGitignoreRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "gitraw:6109622e6c6f67".to_string(),
        mode: IgnoreRuleMode::ExactPath,
        expected_is_directory: false,
        expected_rule: "/a\tb.log".to_string(),
        operation_id: "op-tab-ignore".to_string(),
        expected_state_version: 1,
        expected_index_version: 1,
    };
    validate_append_gitignore_request(&tab_ignore_req)
        .expect("TAB in expectedRule must be accepted for exact ignore of legal TAB filename");
    for bad_rule in [
        "",
        "   \t  ",
        "/a\0b.log",
        "/a\nb.log",
        "/a\rb.log",
        "/a\x07b.log",
        "/a\x1bb.log",
    ] {
        let mut bad_req = tab_ignore_req.clone();
        bad_req.expected_rule = bad_rule.to_string();
        assert!(
            validate_append_gitignore_request(&bad_req).is_err(),
            "illegal expectedRule {:?} must be rejected",
            bad_rule
        );
    }

    // P2-R6-02：65,536 条互不重叠路径的前缀冲突校验必须在短时间内线性完成，且对末尾重叠对精准拦截（区分 POSIX 与 Windows 分隔符）
    use crate::ipc_m12::validation::check_no_overlapping_repo_paths_for_target;
    use crate::platform::PlatformTarget;

    let mut big_paths: Vec<Vec<u8>> = (0..65_536u32)
        .map(|i| format!("dir_{:03}/sub_{:02}/f_{i:05}.txt", i / 256, (i / 16) % 16).into_bytes())
        .collect();
    let t0 = std::time::Instant::now();
    check_no_overlapping_repo_paths_for_target(&big_paths, false, PlatformTarget::MacOs)
        .expect("65,536 disjoint paths must pass overlap check quickly");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "O(N) overlap check on 65,536 paths should finish well under 5s, took {:?}",
        t0.elapsed()
    );
    big_paths.push(b"dir_000/sub_00".to_vec());
    assert!(
        check_no_overlapping_repo_paths_for_target(&big_paths, false, PlatformTarget::MacOs)
            .is_err(),
        "overlapping parent dir_000/sub_00 must be detected in O(N)"
    );
    // Windows 下反斜杠视为分隔符，POSIX 下保留为字面文件名
    let bs_pair = vec![b"dir".to_vec(), b"dir\\child.txt".to_vec()];
    assert!(
        check_no_overlapping_repo_paths_for_target(&bs_pair, false, PlatformTarget::MacOs).is_ok(),
        "POSIX must treat backslash as literal filename char, not ancestor separator"
    );
    assert!(
        check_no_overlapping_repo_paths_for_target(&bs_pair, true, PlatformTarget::Windows)
            .is_err(),
        "Windows must detect backslash ancestor overlap"
    );
}
