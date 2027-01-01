//! M1.2（Wave 4A：12D.1 / 12D.2 / 12E.1）Remotes 与 Tags IPC 契约往返、对称参数校验与安全负例单元测试
//!
//! 重点覆盖：
//! - W4A-R1-P0-03：远端标签删除绑定 `expectedPushUrl` 与 `expectedRemoteObjectOid`；
//! - W4A-R1-P1-01 / P1-04：配置指纹 `expectedConfigFingerprint` 与稳定条目标识 `target*UrlEntryId`；
//! - W4A-R1-P1-05：统一 URL / SCP / 敏感查询参数（`sig`/`auth`/`sas`/`pwd` 等）与同步诊断脱敏；
//! - W4A-R1-P1-08 / P1-09：`TagCreate` / `TagDeleteLocal` / `TagPush` 必填确认快照及 `TagPushRefStatus::Unknown`；
//! - W4A-R1-P1-15：Rust 严格拒绝 `{"kind":"all","tagName":"v1.0.0"}` 等非法全量标签推送载荷。

use super::*;
use crate::ipc::{sanitize_diagnostic, sanitize_json_value, AppError, AppErrorCode};

fn sample_oid_a() -> String {
    "a".repeat(40)
}

fn sample_oid_b() -> String {
    "b".repeat(40)
}

fn sample_oid_sha256() -> String {
    "c".repeat(64)
}

fn sample_fp_a() -> String {
    "d".repeat(64)
}

fn sample_entry_id() -> String {
    "e".repeat(64)
}

#[test]
fn wave4a_remotes_requests_roundtrip_and_validate() {
    let list_req = RemoteListRequest {
        repo_id: "repo-1".to_string(),
    };
    validate_remote_list_request(&list_req).expect("valid remote list request");
    let json_val = serde_json::to_value(&list_req).expect("serialize RemoteListRequest");
    assert_eq!(json_val, serde_json::json!({ "repoId": "repo-1" }));

    let add_req = RemoteAddRequest {
        repo_id: "repo-1".to_string(),
        name: "upstream".to_string(),
        fetch_url: "https://github.com/org/repo.git".to_string(),
        push_url: Some("git@github.com:org/repo.git".to_string()),
        operation_id: "op-add-1".to_string(),
        expected_state_version: 2,
    };
    validate_remote_add_request(&add_req).expect("valid remote add request");
    let add_roundtrip: RemoteAddRequest =
        serde_json::from_value(serde_json::to_value(&add_req).expect("ser")).expect("de");
    assert_eq!(add_roundtrip, add_req);

    // 正常无密码 SSH / SCP 地址必须继续允许编辑
    for allowed_ssh in [
        "git@github.com:org/repo.git",
        "ssh://git@github.com/org/repo.git",
    ] {
        let mut ok_req = add_req.clone();
        ok_req.fetch_url = allowed_ssh.to_string();
        validate_remote_add_request(&ok_req).expect("clean SSH/SCP URL must remain editable");
    }

    // 拒绝非法远端名与内嵌明文凭据 URL
    for bad_name in [
        "",
        " origin",
        "-origin",
        "origin/..",
        "refs/remotes/origin",
        "https://example.com/a.git",
        "origin:bad",
        "origin.lock",
        "HEAD",
    ] {
        let mut bad = add_req.clone();
        bad.name = bad_name.to_string();
        assert_eq!(
            validate_remote_add_request(&bad)
                .expect_err("invalid remote name")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    for bad_url in [
        "",
        " https://example.com/a.git",
        "-uhttps://example.com/a.git",
        "https://user:secret@example.com/a.git",
        "https://token@example.com/a.git",
        "https://example.com/a.git?access_token=abc",
        "https://example.com/a.git?sig=secret_sig",
        "https://example.com/a.git?auth=secret_auth",
        "https://example.com/a.git?sas=secret_sas",
        "alice:secret@github.com:org/repo.git",
        "https://example.com/a.git\nmalicious",
    ] {
        let mut bad = add_req.clone();
        bad.fetch_url = bad_url.to_string();
        assert_eq!(
            validate_remote_add_request(&bad)
                .expect_err("invalid remote url")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // 编辑 URL：强制配置指纹、可选条目标识、互斥校验与至少一项变更
    let valid_reset = RemoteSetUrlRequest {
        repo_id: "repo-1".to_string(),
        name: "origin".to_string(),
        fetch_url: None,
        push_url: None,
        reset_push_url_to_inherited: true,
        expected_config_fingerprint: sample_fp_a(),
        target_fetch_url_entry_id: None,
        target_push_url_entry_id: None,
        expected_fetch_url: None,
        expected_push_url: Some("https://push.example.com/a.git".to_string()),
        operation_id: "op-set-1".to_string(),
        expected_state_version: 3,
    };
    validate_remote_set_url_request(&valid_reset).expect("valid reset push url");

    // 缺少或非法 expectedConfigFingerprint 必须拒绝
    for bad_fp in ["", "abc", &"0".repeat(64), &"g".repeat(64)] {
        let mut bad = valid_reset.clone();
        bad.expected_config_fingerprint = bad_fp.to_string();
        assert_eq!(
            validate_remote_set_url_request(&bad)
                .expect_err("bad fingerprint")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // 指定 targetFetchUrlEntryId 但未提供 fetchUrl 必须拒绝
    let mut orphan_entry_id = valid_reset.clone();
    orphan_entry_id.target_fetch_url_entry_id = Some(sample_entry_id());
    assert_eq!(
        validate_remote_set_url_request(&orphan_entry_id)
            .expect_err("targetFetchUrlEntryId without fetchUrl")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut valid_with_entry_id = valid_reset.clone();
    valid_with_entry_id.reset_push_url_to_inherited = false;
    valid_with_entry_id.fetch_url = Some("https://fetch2.example.com/a.git".to_string());
    valid_with_entry_id.target_fetch_url_entry_id = Some(sample_entry_id());
    validate_remote_set_url_request(&valid_with_entry_id).expect("valid entryId edit");

    let mut empty_set = valid_reset.clone();
    empty_set.reset_push_url_to_inherited = false;
    assert_eq!(
        validate_remote_set_url_request(&empty_set)
            .expect_err("no change specified")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut conflict_set = valid_reset.clone();
    conflict_set.push_url = Some("https://push2.example.com/a.git".to_string());
    assert_eq!(
        validate_remote_set_url_request(&conflict_set)
            .expect_err("mutually exclusive pushUrl and resetPushUrlToInherited")
            .code,
        AppErrorCode::InvalidInput
    );

    // Rename 同名拒绝 + 必填指纹校验
    let same_rename = RemoteRenameRequest {
        repo_id: "repo-1".to_string(),
        old_name: "origin".to_string(),
        new_name: "origin".to_string(),
        expected_config_fingerprint: sample_fp_a(),
        operation_id: "op-ren-1".to_string(),
        expected_state_version: 1,
    };
    assert_eq!(
        validate_remote_rename_request(&same_rename)
            .expect_err("same old/new remote name")
            .code,
        AppErrorCode::InvalidInput
    );

    // Delete / Prune 正向与非法指纹校验
    validate_remote_delete_request(&RemoteDeleteRequest {
        repo_id: "repo-1".to_string(),
        name: "upstream".to_string(),
        expected_config_fingerprint: sample_fp_a(),
        operation_id: "op-del-1".to_string(),
        expected_state_version: 1,
    })
    .expect("valid remote delete");

    validate_remote_prune_request(&RemotePruneRequest {
        repo_id: "repo-1".to_string(),
        name: "origin".to_string(),
        expected_config_fingerprint: sample_fp_a(),
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-prune-1".to_string(),
        expected_state_version: 1,
    })
    .expect("valid remote prune");
}

#[test]
fn wave4a_tags_requests_roundtrip_and_validate() {
    let list_req: TagListRequest =
        serde_json::from_value(serde_json::json!({ "repoId": "repo-1" }))
            .expect("TagListRequest default verifySignatures");
    assert!(!list_req.verify_signatures);
    validate_tag_list_request(&list_req).expect("valid tag list");

    // 轻量标签正向与反向校验（expectedTargetOid 必填）
    let light_req = TagCreateRequest {
        repo_id: "repo-1".to_string(),
        name: "v1.0.0".to_string(),
        target_ref: "HEAD".to_string(),
        expected_target_oid: sample_oid_a(),
        kind: TagKind::Lightweight,
        message: None,
        sign: false,
        signing_key: None,
        operation_id: "op-tag-1".to_string(),
        expected_state_version: 2,
    };
    validate_tag_create_request(&light_req).expect("valid lightweight tag");

    // 缺少 expectedTargetOid 在反序列化阶段即被拒绝
    let missing_target_oid = serde_json::from_value::<TagCreateRequest>(serde_json::json!({
        "repoId": "repo-1",
        "name": "v1.0.0",
        "targetRef": "HEAD",
        "kind": "Lightweight",
        "operationId": "op-tag-1",
        "expectedStateVersion": 2
    }));
    assert!(
        missing_target_oid.is_err(),
        "TagCreateRequest without expectedTargetOid must fail deserialization"
    );

    let mut light_with_msg = light_req.clone();
    light_with_msg.message = Some("not allowed".to_string());
    assert_eq!(
        validate_tag_create_request(&light_with_msg)
            .expect_err("lightweight tag cannot have message")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut light_signed = light_req.clone();
    light_signed.sign = true;
    assert_eq!(
        validate_tag_create_request(&light_signed)
            .expect_err("lightweight tag cannot be signed")
            .code,
        AppErrorCode::InvalidInput
    );

    // 附注 + 签名标签正向校验（含多行与 # 注释特殊字符）
    let ann_req = TagCreateRequest {
        repo_id: "repo-1".to_string(),
        name: "release/v2.0.0-rc.1".to_string(),
        target_ref: sample_oid_sha256(),
        expected_target_oid: sample_oid_sha256(),
        kind: TagKind::Annotated,
        message: Some(
            "Release v2.0.0\n\n# 保留井号注释与\t制表符\n特殊字符: !@#$%^&*()".to_string(),
        ),
        sign: true,
        signing_key: Some("/tmp/fake-key.pub".to_string()),
        operation_id: "op-tag-2".to_string(),
        expected_state_version: 5,
    };
    validate_tag_create_request(&ann_req).expect("valid signed annotated tag");
    let ann_roundtrip: TagCreateRequest =
        serde_json::from_value(serde_json::to_value(&ann_req).expect("ser")).expect("de");
    assert_eq!(ann_roundtrip, ann_req);

    // 附注标签缺消息、含 NUL、未签名传 signingKey、非法标签名均拒绝
    let mut ann_no_msg = ann_req.clone();
    ann_no_msg.message = None;
    assert!(validate_tag_create_request(&ann_no_msg).is_err());

    let mut ann_nul = ann_req.clone();
    ann_nul.message = Some("bad\0msg".to_string());
    assert!(validate_tag_create_request(&ann_nul).is_err());

    let mut ann_key_without_sign = ann_req.clone();
    ann_key_without_sign.sign = false;
    assert!(validate_tag_create_request(&ann_key_without_sign).is_err());

    for bad_tag in [
        "",
        "-v1",
        "+v1",
        "refs/tags/v1",
        "HEAD",
        "v1..v2",
        "v1:v2",
        "v1.lock",
        "a/..b",
    ] {
        let mut bad = light_req.clone();
        bad.name = bad_tag.to_string();
        assert!(
            validate_tag_create_request(&bad).is_err(),
            "tag name '{bad_tag}' must be rejected"
        );
    }

    // 删除本地标签：expectedObjectOid 必填
    validate_tag_delete_local_request(&TagDeleteLocalRequest {
        repo_id: "repo-1".to_string(),
        name: "v1.0.0".to_string(),
        expected_object_oid: sample_oid_a(),
        operation_id: "op-tdel-1".to_string(),
        expected_state_version: 2,
    })
    .expect("valid local tag delete");
    assert!(
        serde_json::from_value::<TagDeleteLocalRequest>(serde_json::json!({
            "repoId": "repo-1",
            "name": "v1.0.0",
            "operationId": "op-tdel-missing-oid",
            "expectedStateVersion": 2
        }))
        .is_err(),
        "TagDeleteLocalRequest without expectedObjectOid must be rejected"
    );

    // 推送标签：单推与全推强绑定 expectedPushUrl 与 expectedTags
    let push_single = TagPushRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "origin".to_string(),
        expected_push_url: "https://example.com/org/repo.git".to_string(),
        mode: TagPushMode::Single {
            tag_name: "v1.0.0".to_string(),
        },
        expected_tags: vec![TagPushExpectedRef {
            tag_name: "v1.0.0".to_string(),
            object_oid: sample_oid_a(),
        }],
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-tpush-1".to_string(),
        expected_state_version: 2,
    };
    validate_tag_push_request(&push_single).expect("valid single tag push");
    let push_single_json = serde_json::to_value(&push_single).expect("ser push_single");
    assert_eq!(
        push_single_json["mode"],
        serde_json::json!({ "kind": "single", "tagName": "v1.0.0" })
    );

    // 单推 expectedTags 不匹配 mode.tagName 或多于 1 项均拒绝
    let mut push_single_mismatch = push_single.clone();
    push_single_mismatch.expected_tags[0].tag_name = "v2.0.0".to_string();
    assert_eq!(
        validate_tag_push_request(&push_single_mismatch)
            .expect_err("single push expectedTags mismatch")
            .code,
        AppErrorCode::InvalidInput
    );

    let push_all = TagPushRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "origin".to_string(),
        expected_push_url: "https://example.com/org/repo.git".to_string(),
        mode: TagPushMode::All,
        expected_tags: vec![
            TagPushExpectedRef {
                tag_name: "v1.0.0".to_string(),
                object_oid: sample_oid_a(),
            },
            TagPushExpectedRef {
                tag_name: "v2.0.0".to_string(),
                object_oid: sample_oid_b(),
            },
        ],
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-tpush-all".to_string(),
        expected_state_version: 2,
    };
    validate_tag_push_request(&push_all).expect("valid all tag push");
    let push_all_json = serde_json::to_value(&push_all).expect("ser push_all");
    assert_eq!(push_all_json["mode"], serde_json::json!({ "kind": "all" }));

    // 空 expectedTags 与重复 tagName 均拒绝
    let mut push_all_empty = push_all.clone();
    push_all_empty.expected_tags.clear();
    assert!(validate_tag_push_request(&push_all_empty).is_err());

    let mut push_all_dup = push_all.clone();
    push_all_dup.expected_tags[1].tag_name = "v1.0.0".to_string();
    assert!(validate_tag_push_request(&push_all_dup).is_err());

    // 远端删除标签：绑定 expectedPushUrl 与 expectedRemoteObjectOid
    validate_tag_delete_remote_request(&TagDeleteRemoteRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "origin".to_string(),
        expected_push_url: "https://example.com/org/repo.git".to_string(),
        tag_name: "v1.0.0".to_string(),
        expected_remote_object_oid: sample_oid_a(),
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-tdel-rem-1".to_string(),
        expected_state_version: 2,
    })
    .expect("valid remote tag delete");

    // 远端删除标签嵌入凭据 URL 或全零 OID 拒绝
    assert!(validate_tag_delete_remote_request(&TagDeleteRemoteRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "origin".to_string(),
        expected_push_url: "https://user:secret@example.com/org/repo.git".to_string(),
        tag_name: "v1.0.0".to_string(),
        expected_remote_object_oid: sample_oid_a(),
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-tdel-rem-bad-url".to_string(),
        expected_state_version: 2,
    })
    .is_err());
    assert!(validate_tag_delete_remote_request(&TagDeleteRemoteRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "origin".to_string(),
        expected_push_url: "https://example.com/org/repo.git".to_string(),
        tag_name: "v1.0.0".to_string(),
        expected_remote_object_oid: "0".repeat(40),
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-tdel-rem-zero-oid".to_string(),
        expected_state_version: 2,
    })
    .is_err());
}

/// W4A-R1-P1-15：Rust 反序列化必须与前端对称，严格拒绝 `{"kind":"all","tagName":"v1.0.0"}` 及任何多余字段
#[test]
fn wave4a_r2_p1_15_tag_push_mode_strict_deserialization_rejects_extra_fields() {
    // 合法形状正常反序列化
    assert_eq!(
        serde_json::from_value::<TagPushMode>(serde_json::json!({ "kind": "all" }))
            .expect("valid all mode"),
        TagPushMode::All
    );
    assert_eq!(
        serde_json::from_value::<TagPushMode>(serde_json::json!({
            "kind": "single",
            "tagName": "v1.0.0"
        }))
        .expect("valid single mode"),
        TagPushMode::Single {
            tag_name: "v1.0.0".to_string()
        }
    );

    // 核心负例：与前端共用的 `{"kind":"all","tagName":"v1.0.0"}` 必须在 Rust 端严格拒绝！
    for bad_mode in [
        serde_json::json!({ "kind": "all", "tagName": "v1.0.0" }),
        serde_json::json!({ "kind": "all", "extra": true }),
        serde_json::json!({ "kind": "single" }),
        serde_json::json!({ "kind": "single", "tagName": "v1.0.0", "extra": 1 }),
        serde_json::json!({ "kind": "unknown" }),
        serde_json::json!({}),
    ] {
        assert!(
            serde_json::from_value::<TagPushMode>(bad_mode.clone()).is_err(),
            "TagPushMode must reject invalid payload: {bad_mode}"
        );
    }

    // 完整 TagPushRequest 外层反序列化同样必须拒绝含多余 tagName 的 all 模式
    let bad_req = serde_json::json!({
        "repoId": "repo-1",
        "remoteName": "origin",
        "expectedPushUrl": "https://example.com/org/repo.git",
        "mode": { "kind": "all", "tagName": "v1.0.0" },
        "expectedTags": [{ "tagName": "v1.0.0", "objectOid": sample_oid_a() }],
        "authMode": "nonInteractive",
        "operationId": "op-bad-all",
        "expectedStateVersion": 1
    });
    assert!(
        serde_json::from_value::<TagPushRequest>(bad_req).is_err(),
        "TagPushRequest must reject kind=all carrying tagName"
    );
}

/// W4A-R1-P1-05：统一 URL 凭据脱敏与同步诊断入口（覆盖 sig/auth/sas/pwd/%5F 编码键与 SCP 密码，保留正常无密码 SSH/SCP）
#[test]
fn wave4a_r2_p1_05_unified_url_and_diagnostic_sanitization() {
    let raw_diag = concat!(
        "Pruning origin\n",
        "URL: https://alice:PW_SECRET_1@git.example.invalid/org/repo.git?sig=SIG_SECRET_2&auth=AUTH_SECRET_3&sas=SAS_SECRET_4&access%5Ftoken=TOK_SECRET_5#jwt=JWT_SECRET_6\n",
        "To bob:SCP_SECRET_7@git.example.invalid:org/repo.git?pwd=PWD_SECRET_8\n",
        "Clean SSH: git@github.com:org/repo.git\n",
    );
    let clean = sanitize_diagnostic(raw_diag);
    for secret in [
        "PW_SECRET_1",
        "SIG_SECRET_2",
        "AUTH_SECRET_3",
        "SAS_SECRET_4",
        "TOK_SECRET_5",
        "JWT_SECRET_6",
        "SCP_SECRET_7",
        "PWD_SECRET_8",
    ] {
        assert!(
            !clean.contains(secret),
            "sanitize_diagnostic leaked secret '{secret}' in: {clean}"
        );
    }
    assert!(
        clean.contains("git@github.com:org/repo.git"),
        "clean passwordless SCP URL must stay intact: {clean}"
    );

    // 嵌套 JSON 与 AppError 整体序列化同样零泄露
    let err = AppError::git_error(
        format!("push failed: {raw_diag}"),
        Some(1),
        Some(raw_diag.to_string()),
        Some("op-sanitize".to_string()),
        None,
        None,
    )
    .with_sanitized_details(sanitize_json_value(serde_json::json!({
        "diagnostic": raw_diag,
        "nested": { "url": "https://example.invalid/r.git?sig=NESTED_SIG_9&sas=NESTED_SAS_10" }
    })));
    let serialized = serde_json::to_string(&err).expect("serialize AppError");
    for secret in [
        "PW_SECRET_1",
        "SIG_SECRET_2",
        "AUTH_SECRET_3",
        "SAS_SECRET_4",
        "TOK_SECRET_5",
        "JWT_SECRET_6",
        "SCP_SECRET_7",
        "PWD_SECRET_8",
        "NESTED_SIG_9",
        "NESTED_SAS_10",
    ] {
        assert!(
            !serialized.contains(secret),
            "serialized AppError leaked secret '{secret}': {serialized}"
        );
    }
}

/// W4A-R2-P1-05：独立只读准备命令 `repo_prepare_tag_delete_remote` 请求/响应序列化、默认值与参数校验对称回归
#[test]
fn wave4a_r3_p1_05_prepare_tag_delete_remote_contract_and_validation() {
    // 缺省 authMode 时自动回落为 NonInteractive
    let default_req: PrepareTagDeleteRemoteRequest = serde_json::from_value(serde_json::json!({
        "repoId": "repo-1",
        "remoteName": "origin",
        "tagName": "v1.0.0",
        "operationId": "op-prep-1"
    }))
    .expect("deserialize PrepareTagDeleteRemoteRequest with default authMode");
    assert_eq!(default_req.auth_mode, SyncAuthMode::NonInteractive);
    validate_prepare_tag_delete_remote_request(&default_req).expect("valid prepare request");

    // 显式 ForegroundInteractive 同样合法且可往返
    let explicit_req = PrepareTagDeleteRemoteRequest {
        repo_id: "repo-1".to_string(),
        remote_name: "upstream".to_string(),
        tag_name: "release/v2.0.0".to_string(),
        operation_id: "op-prep-2".to_string(),
        auth_mode: SyncAuthMode::ForegroundInteractive,
    };
    validate_prepare_tag_delete_remote_request(&explicit_req).expect("valid explicit authMode");
    let rt: PrepareTagDeleteRemoteRequest =
        serde_json::from_value(serde_json::to_value(&explicit_req).expect("ser")).expect("de");
    assert_eq!(rt, explicit_req);

    // deny_unknown_fields 必须拒绝多余字段
    assert!(serde_json::from_value::<PrepareTagDeleteRemoteRequest>(serde_json::json!({
        "repoId": "repo-1",
        "remoteName": "origin",
        "tagName": "v1.0.0",
        "operationId": "op-prep-extra",
        "unknownField": true
    }))
    .is_err());

    // 非法远端名/标签名/空 operationId 均拒绝
    for (remote, tag, op) in [
        ("-origin", "v1.0.0", "op-1"),
        ("origin", "refs/tags/v1.0.0", "op-1"),
        ("origin", "-v1", "op-1"),
        ("origin", "v1.0.0", " "),
    ] {
        let bad = PrepareTagDeleteRemoteRequest {
            repo_id: "repo-1".to_string(),
            remote_name: remote.to_string(),
            tag_name: tag.to_string(),
            operation_id: op.to_string(),
            auth_mode: SyncAuthMode::NonInteractive,
        };
        assert_eq!(
            validate_prepare_tag_delete_remote_request(&bad)
                .expect_err("invalid prepare request must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // 响应 DTO 序列化字段键严格对齐前端 PrepareTagDeleteRemoteResponse
    let resp = PrepareTagDeleteRemoteResponse {
        repo_id: "repo-1".to_string(),
        operation_id: "op-prep-1".to_string(),
        remote_name: "origin".to_string(),
        tag_name: "v1.0.0".to_string(),
        remote_ref: "refs/tags/v1.0.0".to_string(),
        push_url: "https://example.invalid/org/repo.git".to_string(),
        display_push_url: "https://example.invalid/org/repo.git".to_string(),
        exists_on_remote: true,
        remote_object_oid: Some(sample_oid_a()),
        peeled_target_oid: Some(sample_oid_sha256()),
        target_type: Some("commit".to_string()),
        config_fingerprint: sample_fp_a(),
        state_version: 7,
    };
    let val = serde_json::to_value(&resp).expect("serialize response");
    assert_eq!(val["existsOnRemote"], serde_json::json!(true));
    assert_eq!(val["remoteObjectOid"], serde_json::json!(sample_oid_a()));
    assert_eq!(val["peeledTargetOid"], serde_json::json!(sample_oid_sha256()));
    assert_eq!(val["targetType"], serde_json::json!("commit"));
    assert_eq!(val["pushUrl"], serde_json::json!("https://example.invalid/org/repo.git"));
    assert_eq!(val["displayPushUrl"], serde_json::json!("https://example.invalid/org/repo.git"));
    assert_eq!(val["configFingerprint"], serde_json::json!(sample_fp_a()));
    assert_eq!(val["stateVersion"], serde_json::json!(7));
    let resp_rt: PrepareTagDeleteRemoteResponse =
        serde_json::from_value(val).expect("roundtrip response");
    assert_eq!(resp_rt, resp);
}
