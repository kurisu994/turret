//! M1.2（Wave 3A）Stash、History（Revert / Reset）与独立安全 Force-Push 契约往返及校验测试

use super::*;
use crate::ipc::{AppErrorCode, DiffTruncatedReason, SyncAuthMode};

fn sha1_hex(ch: char) -> String {
    ch.to_string().repeat(40)
}

fn sha256_hex(ch: char) -> String {
    ch.to_string().repeat(64)
}

#[test]
fn wave3a_stash_requests_roundtrip_and_validate_identity_oids() {
    let oid40 = sha1_hex('a');
    let oid64 = sha256_hex('b');
    let zero40 = "0".repeat(40);
    let zero64 = "0".repeat(64);

    let list_req = StashListRequest {
        repo_id: "repo-1".to_string(),
    };
    assert!(validate_stash_list_request(&list_req).is_ok());
    let list_json = serde_json::to_value(&list_req).expect("serialize StashListRequest");
    assert_eq!(list_json["repoId"], "repo-1");
    assert_eq!(
        serde_json::from_value::<StashListRequest>(list_json).expect("deserialize"),
        list_req
    );
    assert!(
        serde_json::from_value::<StashListRequest>(serde_json::json!({
            "repoId": "repo-1",
            "extra": 1
        }))
        .is_err(),
        "StashListRequest must deny unknown fields"
    );

    let detail_req = StashDetailRequest {
        repo_id: "repo-1".to_string(),
        expected_stash_oid: oid40.clone(),
        preview_path: Some("src/main.rs".to_string()),
        preview_source: Some(StashFileSource::IndexOnly),
    };
    assert!(validate_stash_detail_request(&detail_req).is_ok());
    let detail_json = serde_json::to_value(&detail_req).expect("serialize StashDetailRequest");
    assert_eq!(detail_json["expectedStashOid"], oid40);
    assert_eq!(detail_json["previewPath"], "src/main.rs");
    assert_eq!(detail_json["previewSource"], "IndexOnly");
    assert_eq!(
        serde_json::from_value::<StashDetailRequest>(detail_json).expect("deserialize"),
        detail_req
    );
    // W3A-R3-P1-13：只传 previewSource 不传 previewPath 必须被拒绝
    let orphan_source_req = StashDetailRequest {
        repo_id: "repo-1".to_string(),
        expected_stash_oid: oid40.clone(),
        preview_path: None,
        preview_source: Some(StashFileSource::IndexOnly),
    };
    assert_eq!(
        validate_stash_detail_request(&orphan_source_req)
            .expect_err("previewSource without previewPath must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // 缺少 expectedStashOid、非法 OID、全零 40/64 位 OID 或越界 previewPath 必须拒绝
    assert!(serde_json::from_value::<StashDetailRequest>(serde_json::json!({
        "repoId": "repo-1"
    }))
    .is_err());
    for bad_oid in [
        "",
        "stash@{0}",
        "abcd1234",
        &"g".repeat(40),
        "HEAD",
        &zero40,
        &zero64,
    ] {
        let mut bad = detail_req.clone();
        bad.expected_stash_oid = bad_oid.to_string();
        assert_eq!(
            validate_stash_detail_request(&bad)
                .expect_err("bad stash oid must fail")
                .code,
            AppErrorCode::InvalidInput,
            "oid '{bad_oid}' must be rejected"
        );
    }
    let mut bad_preview = detail_req.clone();
    bad_preview.preview_path = Some("../secret.txt".to_string());
    assert_eq!(
        validate_stash_detail_request(&bad_preview)
            .expect_err("traversal previewPath must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // Save：省略 includeUntracked / keepIndex 默认均为 false（与 TS 契约对称）
    let defaulted_save: StashSaveRequest = serde_json::from_value(serde_json::json!({
        "repoId": "repo-1",
        "operationId": "op-stash-save-default",
        "expectedStateVersion": 2,
        "expectedIndexVersion": 1
    }))
    .expect("StashSaveRequest defaults includeUntracked and keepIndex to false");
    assert!(!defaulted_save.include_untracked);
    assert!(!defaulted_save.keep_index);
    assert!(validate_stash_save_request(&defaulted_save).is_ok());

    let save_req = StashSaveRequest {
        repo_id: "repo-1".to_string(),
        message: Some("临时保存改动".to_string()),
        include_untracked: true,
        keep_index: false,
        operation_id: "op-stash-save-1".to_string(),
        expected_state_version: 2,
        expected_index_version: 1,
    };
    assert!(validate_stash_save_request(&save_req).is_ok());
    let save_json = serde_json::to_value(&save_req).expect("serialize StashSaveRequest");
    assert_eq!(save_json["includeUntracked"], true);
    assert_eq!(save_json["keepIndex"], false);
    assert_eq!(
        serde_json::from_value::<StashSaveRequest>(save_json).expect("deserialize"),
        save_req
    );

    // 首尾 Unicode 空白、U+FEFF（BOM）与 U+0085 必须在前后端被一致拒绝（W3A-R2-P1-11）
    for bad_token in [
        " op-stash-save-1 ",
        "\u{FEFF}",
        "\u{FEFF}op-stash-save-1",
        "op-stash-save-1\u{FEFF}",
        "op-\u{FEFF}stash",
        "\u{00A0}op-stash-save-1",
        "op-stash-save-1\u{3000}",
        "\u{0085}op-stash-save-1",
    ] {
        let mut ws_op = save_req.clone();
        ws_op.operation_id = bad_token.to_string();
        assert_eq!(
            validate_stash_save_request(&ws_op)
                .expect_err("Unicode whitespace/BOM operationId must fail")
                .code,
            AppErrorCode::InvalidInput,
            "operationId '{bad_token:?}' must be rejected"
        );
        let mut ws_repo = list_req.clone();
        ws_repo.repo_id = bad_token.to_string();
        assert_eq!(
            validate_stash_list_request(&ws_repo)
                .expect_err("Unicode whitespace/BOM repoId must fail")
                .code,
            AppErrorCode::InvalidInput,
            "repoId '{bad_token:?}' must be rejected"
        );
    }

    let mut bad_msg = save_req.clone();
    bad_msg.message = Some("line1\nline2".to_string());
    assert_eq!(
        validate_stash_save_request(&bad_msg)
            .expect_err("newline in stash message must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let apply_req = StashApplyRequest {
        repo_id: "repo-1".to_string(),
        expected_stash_oid: oid64.clone(),
        restore_index: true,
        operation_id: "op-stash-apply-1".to_string(),
        expected_state_version: 3,
        expected_index_version: 2,
    };
    assert!(validate_stash_apply_request(&apply_req).is_ok());
    let pop_req = StashPopRequest {
        repo_id: "repo-1".to_string(),
        expected_stash_oid: oid40.clone(),
        restore_index: false,
        operation_id: "op-stash-pop-1".to_string(),
        expected_state_version: 3,
        expected_index_version: 2,
    };
    assert!(validate_stash_pop_request(&pop_req).is_ok());
    let drop_req = StashDropRequest {
        repo_id: "repo-1".to_string(),
        expected_stash_oid: oid40.clone(),
        operation_id: "op-stash-drop-1".to_string(),
        expected_state_version: 3,
        expected_index_version: 2,
    };
    assert!(validate_stash_drop_request(&drop_req).is_ok());
    let mut bad_ver_drop = drop_req.clone();
    bad_ver_drop.expected_state_version = 0;
    assert_eq!(
        validate_stash_drop_request(&bad_ver_drop)
            .expect_err("zero state version must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // 响应新增字段（hasIndexChanges / source / isIndexOnly / truncatedReasons / dropStatus）往返校验
    let preview = StashFileDiffPreview {
        repo_path: "a.txt".to_string(),
        display_path: "a.txt".to_string(),
        source: StashFileSource::IndexOnly,
        is_untracked: false,
        is_index_only: true,
        is_binary: false,
        truncated: true,
        truncated_reasons: vec![DiffTruncatedReason::MaxLineChars],
        diff_text: "+abc".to_string(),
        total_lines: 1,
    };
    let preview_json = serde_json::to_value(&preview).expect("serialize preview");
    assert_eq!(preview_json["source"], "IndexOnly");
    assert_eq!(preview_json["isIndexOnly"], true);
    assert_eq!(
        preview_json["truncatedReasons"],
        serde_json::json!(["MaxLineChars"])
    );
    assert_eq!(
        serde_json::from_value::<StashFileDiffPreview>(preview_json).expect("deserialize preview"),
        preview
    );
    for status in [
        StashDropStatus::NotRequested,
        StashDropStatus::Dropped,
        StashDropStatus::Preserved,
        StashDropStatus::Uncertain,
    ] {
        let s_json = serde_json::to_value(status).expect("serialize drop status");
        assert_eq!(
            serde_json::from_value::<StashDropStatus>(s_json).expect("deserialize drop status"),
            status
        );
    }
}

#[test]
fn wave3a_revert_and_reset_requests_roundtrip_and_enforce_validation() {
    let target_oid = sha1_hex('c');
    let head_oid = sha1_hex('d');
    let zero40 = "0".repeat(40);
    let zero64 = "0".repeat(64);

    let revert_req = RevertCommitRequest {
        repo_id: "repo-1".to_string(),
        target_commit_oid: target_oid.clone(),
        expected_head_oid: head_oid.clone(),
        mainline: Some(1),
        no_commit: false,
        operation_id: "op-revert-1".to_string(),
        expected_state_version: 4,
    };
    assert!(validate_revert_commit_request(&revert_req).is_ok());
    let rev_json = serde_json::to_value(&revert_req).expect("serialize RevertCommitRequest");
    assert_eq!(rev_json["targetCommitOid"], target_oid);
    assert_eq!(rev_json["expectedHeadOid"], head_oid);
    assert_eq!(rev_json["mainline"], 1);
    assert_eq!(rev_json["noCommit"], false);
    assert_eq!(
        serde_json::from_value::<RevertCommitRequest>(rev_json).expect("deserialize"),
        revert_req
    );

    // mainline=0、非法或全零 targetCommitOid/expectedHeadOid 必须拒绝
    let mut bad_mainline = revert_req.clone();
    bad_mainline.mainline = Some(0);
    assert_eq!(
        validate_revert_commit_request(&bad_mainline)
            .expect_err("mainline=0 must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    for bad_head_oid in ["HEAD", &zero40, &zero64] {
        let mut bad_head = revert_req.clone();
        bad_head.expected_head_oid = bad_head_oid.to_string();
        assert_eq!(
            validate_revert_commit_request(&bad_head)
                .expect_err("bad expectedHeadOid must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    let cont_req = RevertContinueRequest {
        repo_id: "repo-1".to_string(),
        operation_id: "op-rev-cont".to_string(),
        expected_state_version: 5,
        expected_index_version: Some(3),
    };
    assert!(validate_revert_continue_request(&cont_req).is_ok());
    let abort_req = RevertAbortRequest {
        repo_id: "repo-1".to_string(),
        operation_id: "op-rev-abort".to_string(),
        expected_state_version: 5,
        expected_index_version: None,
    };
    assert!(validate_revert_abort_request(&abort_req).is_ok());

    for mode in [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard] {
        let reset_req = ResetCommitRequest {
            repo_id: "repo-1".to_string(),
            target_commit_oid: target_oid.clone(),
            mode,
            expected_head_oid: head_oid.clone(),
            operation_id: "op-reset-1".to_string(),
            expected_state_version: 5,
            expected_index_version: 2,
        };
        assert!(validate_reset_commit_request(&reset_req).is_ok());
        let val = serde_json::to_value(&reset_req).expect("serialize ResetCommitRequest");
        let parsed: ResetCommitRequest = serde_json::from_value(val).expect("deserialize");
        assert_eq!(parsed, reset_req);
    }

    // 缺失 expectedHeadOid 或未知字段被 serde 直接拒绝
    assert!(serde_json::from_value::<ResetCommitRequest>(serde_json::json!({
        "repoId": "repo-1",
        "targetCommitOid": target_oid,
        "mode": "Hard",
        "operationId": "op-1",
        "expectedStateVersion": 1,
        "expectedIndexVersion": 1
    }))
    .is_err());
}

#[test]
fn wave3a_force_push_with_lease_requires_canonical_heads_ref_non_zero_oids_and_push_url() {
    let oid40 = sha1_hex('e');
    let local40 = sha1_hex('1');
    let oid64 = sha256_hex('f');
    let local64 = sha256_hex('2');
    let zero40 = "0".repeat(40);
    let zero64 = "0".repeat(64);

    let valid = ForcePushWithLeaseRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "origin".to_string(),
        expected_push_url: "https://example.com/team/repo.git".to_string(),
        local_branch: "feature/lease".to_string(),
        expected_local_oid: local40.clone(),
        remote_ref: "refs/heads/feature/lease".to_string(),
        expected_remote_oid: oid40.clone(),
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-fpush-1".to_string(),
        expected_state_version: 6,
    };
    assert!(validate_force_push_with_lease_request(&valid).is_ok());

    let mut valid64 = valid.clone();
    valid64.expected_local_oid = local64;
    valid64.expected_remote_oid = oid64;
    assert!(validate_force_push_with_lease_request(&valid64).is_ok());

    let json_val = serde_json::to_value(&valid).expect("serialize ForcePushWithLeaseRequest");
    assert_eq!(json_val["remoteName"], "origin");
    assert_eq!(json_val["expectedPushUrl"], "https://example.com/team/repo.git");
    assert_eq!(json_val["localBranch"], "feature/lease");
    assert_eq!(json_val["expectedLocalOid"], local40);
    assert_eq!(json_val["remoteRef"], "refs/heads/feature/lease");
    assert_eq!(json_val["expectedRemoteOid"], oid40);
    assert_eq!(json_val["authMode"], "foregroundInteractive");
    assert_eq!(
        serde_json::from_value::<ForcePushWithLeaseRequest>(json_val).expect("deserialize"),
        valid
    );

    // 省略或 null 的 expectedRemoteOid / expectedLocalOid / expectedPushUrl 必须被 serde 拒绝
    for missing_or_null in [
        serde_json::json!({
            "repoId": "repo-1",
            "remoteName": "origin",
            "expectedPushUrl": "https://example.com/repo.git",
            "localBranch": "main",
            "expectedLocalOid": local40,
            "remoteRef": "refs/heads/main",
            "authMode": "nonInteractive",
            "operationId": "op-1",
            "expectedStateVersion": 1
        }),
        serde_json::json!({
            "repoId": "repo-1",
            "remoteName": "origin",
            "expectedPushUrl": "https://example.com/repo.git",
            "localBranch": "main",
            "expectedLocalOid": local40,
            "remoteRef": "refs/heads/main",
            "expectedRemoteOid": null,
            "authMode": "nonInteractive",
            "operationId": "op-1",
            "expectedStateVersion": 1
        }),
        serde_json::json!({
            "repoId": "repo-1",
            "remoteName": "origin",
            "localBranch": "main",
            "remoteRef": "refs/heads/main",
            "expectedRemoteOid": oid40,
            "authMode": "nonInteractive",
            "operationId": "op-1",
            "expectedStateVersion": 1
        }),
    ] {
        assert!(serde_json::from_value::<ForcePushWithLeaseRequest>(missing_or_null).is_err());
    }

    // 空/短/非 hex/40位全零/64位全零 expectedRemoteOid 与 expectedLocalOid 必须全部拒绝（W3A-P1-11）
    for bad_oid in [
        "",
        "1234567",
        &"z".repeat(40),
        "HEAD",
        "refs/remotes/origin/main",
        &zero40,
        &zero64,
    ] {
        let mut bad_remote_oid = valid.clone();
        bad_remote_oid.expected_remote_oid = bad_oid.to_string();
        assert_eq!(
            validate_force_push_with_lease_request(&bad_remote_oid)
                .expect_err("bad expectedRemoteOid must fail")
                .code,
            AppErrorCode::InvalidInput,
            "expectedRemoteOid '{bad_oid}' must be rejected"
        );

        let mut bad_local_oid = valid.clone();
        bad_local_oid.expected_local_oid = bad_oid.to_string();
        assert_eq!(
            validate_force_push_with_lease_request(&bad_local_oid)
                .expect_err("bad expectedLocalOid must fail")
                .code,
            AppErrorCode::InvalidInput,
            "expectedLocalOid '{bad_oid}' must be rejected"
        );
    }

    // 非 refs/heads/ 目标、通配符、冒号、加号或选项注入必须拒绝
    for bad_ref in [
        "",
        "main",
        "refs/tags/v1.0.0",
        "refs/remotes/origin/main",
        "refs/heads/",
        "refs/heads/+main",
        "refs/heads/main:refs/heads/other",
        "refs/heads/*",
        "refs/heads/a..b",
        "--force",
    ] {
        let mut bad = valid.clone();
        bad.remote_ref = bad_ref.to_string();
        assert_eq!(
            validate_force_push_with_lease_request(&bad)
                .expect_err("bad remoteRef must fail")
                .code,
            AppErrorCode::InvalidInput,
            "remoteRef '{bad_ref}' must be rejected"
        );
    }

    // 选项注入、本地路径 `.` 与 URL 不可作为 remoteName（W3A-P0-07 场景 A）
    for bad_remote_name in [
        "--upload-pack=evil",
        ".",
        "..",
        "./bare.git",
        "/tmp/bare.git",
        "file:///tmp/bare.git",
        "https://evil.example/repo.git",
    ] {
        let mut bad = valid.clone();
        bad.remote_name = bad_remote_name.to_string();
        assert_eq!(
            validate_force_push_with_lease_request(&bad)
                .expect_err("invalid remoteName must fail")
                .code,
            AppErrorCode::InvalidInput,
            "remoteName '{bad_remote_name}' must be rejected"
        );
    }

    // 空、控制字符、首尾 Unicode 空白、U+FEFF 或含嵌入式明文凭据/HTTP 用户信息的 expectedPushUrl 必须拒绝（W3A-R2-P1-11 / W3A-R6-P1-03）
    for bad_url in [
        "",
        "   ",
        " https://example.com/a.git",
        "https://a\nb",
        "\u{FEFF}",
        "\u{FEFF}https://example.com/a.git",
        "https://example.com/a.git\u{FEFF}",
        "https://example.com/\u{FEFF}a.git",
        "\u{00A0}https://example.com/a.git",
        "https://example.com/a.git\u{3000}",
        "https://alice:secret@example.com/a.git",
        "http://alice:secret@example.com/a.git",
        "https://ghp_token123@github.com/org/repo.git",
        "https://alice@example.com/a.git",
        "ssh://alice:secret@example.com/a.git",
        "helper::https://alice:secret@example.com/a.git",
        "https://example.com/a.git?access_token=secret123",
        "https://example.com/a.git?token=secret123",
        "https://example.com/a.git?api_key=secret123",
        "https://example.com/a.git?password=secret123",
        "https://example.com/a.git?auth=secret123",
        "https://example.com/a.git?sig=secret123",
        "https://example.com/a.git?access%5Ftoken=secret123",
        "https://example.com/a.git#access_token=secret123",
        r"https://CORP\alice:secret@example.com/a.git",
        r"https://CORP\alice@example.com/a.git",
        r"ssh://CORP\alice:secret@example.com/a.git",
        "alice:secret@github.com:org/repo.git",
        r"CORP\alice:secret@github.com:org/repo.git",
    ] {
        let mut bad = valid.clone();
        bad.expected_push_url = bad_url.to_string();
        assert_eq!(
            validate_force_push_with_lease_request(&bad)
                .expect_err("bad expectedPushUrl must fail")
                .code,
            AppErrorCode::InvalidInput,
            "expectedPushUrl '{bad_url:?}' must be rejected"
        );
    }
    // 正常系统凭据管理器 HTTPS（含无害查询串）、路径含 @ 的仓库、无密码 SSH 与 SCP 地址必须放行（W3A-R6-P1-03）
    for ok_url in [
        "https://example.com/team/repo.git",
        "https://example.com/team/repo.git?ref=main&depth=1",
        "https://example.com/@scope/repo.git",
        "ssh://git@github.com/org/repo.git",
        "git@github.com:org/repo.git",
        "file:///tmp/user@host/bare.git",
    ] {
        let mut ok_req = valid.clone();
        ok_req.expected_push_url = ok_url.to_string();
        assert!(
            validate_force_push_with_lease_request(&ok_req).is_ok(),
            "expectedPushUrl '{ok_url}' must be accepted"
        );
    }
    for bad_op_id in [
        " op-fpush-1",
        "\u{FEFF}op-fpush-1",
        "op-fpush-1\u{FEFF}",
        "op-\u{FEFF}fpush-1",
        "\u{0085}op-fpush-1",
    ] {
        let mut bad_op = valid.clone();
        bad_op.operation_id = bad_op_id.to_string();
        assert_eq!(
            validate_force_push_with_lease_request(&bad_op)
                .expect_err("Unicode whitespace/BOM operationId must fail")
                .code,
            AppErrorCode::InvalidInput,
            "operationId '{bad_op_id:?}' must be rejected"
        );
    }

    let mut bad_local = valid.clone();
    bad_local.local_branch = "refs/heads/main".to_string();
    assert_eq!(
        validate_force_push_with_lease_request(&bad_local)
            .expect_err("full ref localBranch must fail")
            .code,
        AppErrorCode::InvalidInput
    );
}
