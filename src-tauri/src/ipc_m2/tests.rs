//! Milestone 2 Wave 1A（ipc_m2）DTO 序列化往返与前置参数校验单元测试

use super::*;
use crate::ipc::{AppErrorCode, MAX_JS_SAFE_INT};

#[test]
fn undo_action_kind_and_enums_serialize_in_pascal_case_including_line_discard_reservation() {
    let cases = [
        (UndoActionKind::Commit, "\"Commit\""),
        (UndoActionKind::Amend, "\"Amend\""),
        (UndoActionKind::Merge, "\"Merge\""),
        (UndoActionKind::ResetSoft, "\"ResetSoft\""),
        (UndoActionKind::ResetMixed, "\"ResetMixed\""),
        (UndoActionKind::ResetHard, "\"ResetHard\""),
        (UndoActionKind::CheckoutBranch, "\"CheckoutBranch\""),
        (UndoActionKind::DeleteBranch, "\"DeleteBranch\""),
        (UndoActionKind::DropStash, "\"DropStash\""),
        (UndoActionKind::FileDiscard, "\"FileDiscard\""),
        (UndoActionKind::HunkDiscard, "\"HunkDiscard\""),
        (UndoActionKind::LineDiscard, "\"LineDiscard\""),
    ];
    for (variant, expected_json) in cases {
        let json = serde_json::to_string(&variant).expect("serialize UndoActionKind");
        assert_eq!(json, expected_json);
        let parsed: UndoActionKind =
            serde_json::from_str(&json).expect("deserialize UndoActionKind");
        assert_eq!(parsed, variant);
        assert!(!variant.display_label().is_empty());
    }

    let ext_json = serde_json::to_string(&UndoExternalChangeKind::WorktreeFileModified)
        .expect("serialize UndoExternalChangeKind");
    assert_eq!(ext_json, "\"WorktreeFileModified\"");
    let scope_json =
        serde_json::to_string(&UndoScopeItemKind::BranchConfig).expect("serialize scope kind");
    assert_eq!(scope_json, "\"BranchConfig\"");
}

#[test]
fn undo_requests_enforce_camel_case_and_deny_unknown_fields() {
    let ok_state: UndoStateRequest =
        serde_json::from_value(serde_json::json!({ "repoId": "repo-1" }))
            .expect("valid UndoStateRequest");
    validate_undo_state_request(&ok_state).expect("validate_undo_state_request ok");

    assert!(
        serde_json::from_value::<UndoStateRequest>(serde_json::json!({
            "repoId": "repo-1",
            "extra": true
        }))
        .is_err(),
        "UndoStateRequest must reject unknown fields"
    );

    let ok_preview: UndoPreviewRequest = serde_json::from_value(serde_json::json!({
        "repoId": "repo-1",
        "expectedEntryId": "undo-entry-1"
    }))
    .expect("valid UndoPreviewRequest");
    validate_undo_preview_request(&ok_preview).expect("validate_undo_preview_request ok");

    let token = format!("{UNDO_REVALIDATION_TOKEN_PREFIX}{}", "a".repeat(64));
    let ok_exec: ExecuteUndoRequest = serde_json::from_value(serde_json::json!({
        "repoId": "repo-1",
        "entryId": "undo-entry-1",
        "revalidationToken": token,
        "operationId": "op-undo-1",
        "expectedStateVersion": 3
    }))
    .expect("valid ExecuteUndoRequest with default allowOverwriteExternalChanges=false");
    assert!(!ok_exec.allow_overwrite_external_changes);
    assert_eq!(ok_exec.expected_index_version, None);
    validate_execute_undo_request(&ok_exec).expect("validate_execute_undo_request ok");
}

#[test]
fn undo_request_validators_reject_invalid_tokens_versions_and_whitespace() {
    let blank_state = UndoStateRequest {
        repo_id: "   ".to_string(),
    };
    assert_eq!(
        validate_undo_state_request(&blank_state)
            .expect_err("blank repoId")
            .code,
        AppErrorCode::InvalidInput
    );

    let bad_preview = UndoPreviewRequest {
        repo_id: "repo-1".to_string(),
        expected_entry_id: Some(" entry-1 ".to_string()),
    };
    assert_eq!(
        validate_undo_preview_request(&bad_preview)
            .expect_err("padded expectedEntryId")
            .code,
        AppErrorCode::InvalidInput
    );

    let base_token = format!(
        "{UNDO_REVALIDATION_TOKEN_PREFIX}{}",
        "0123456789abcdef".repeat(4)
    );
    let bad_prefix = ExecuteUndoRequest {
        repo_id: "repo-1".to_string(),
        entry_id: "entry-1".to_string(),
        revalidation_token: format!("bad-prefix-{}", "a".repeat(64)),
        allow_overwrite_external_changes: false,
        operation_id: "op-1".to_string(),
        expected_state_version: 1,
        expected_index_version: None,
    };
    assert_eq!(
        validate_execute_undo_request(&bad_prefix)
            .expect_err("bad token prefix")
            .code,
        AppErrorCode::InvalidInput
    );

    let short_hex = ExecuteUndoRequest {
        revalidation_token: format!("{UNDO_REVALIDATION_TOKEN_PREFIX}abcd"),
        ..bad_prefix.clone()
    };
    assert_eq!(
        validate_execute_undo_request(&short_hex)
            .expect_err("short token hex")
            .code,
        AppErrorCode::InvalidInput
    );

    let zero_ver = ExecuteUndoRequest {
        revalidation_token: base_token.clone(),
        expected_state_version: 0,
        ..bad_prefix.clone()
    };
    assert_eq!(
        validate_execute_undo_request(&zero_ver)
            .expect_err("zero state version")
            .code,
        AppErrorCode::InvalidInput
    );

    let over_js_ver = ExecuteUndoRequest {
        revalidation_token: base_token,
        expected_state_version: 2,
        expected_index_version: Some(MAX_JS_SAFE_INT + 1),
        ..bad_prefix
    };
    assert_eq!(
        validate_execute_undo_request(&over_js_ver)
            .expect_err("index version > MAX_JS_SAFE_INT")
            .code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn undo_contract_matches_shared_m2_golden_json_round_trip() {
    // P2-03：Rust 与 TS 共用 tests/fixtures/contracts/m2-undo-golden.json 验证所有请求与成功响应结构零漂移
    let golden_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("contracts")
        .join("m2-undo-golden.json");
    let raw = std::fs::read_to_string(&golden_path).expect("read m2-undo-golden.json");
    let fixture: serde_json::Value =
        serde_json::from_str(&raw).expect("parse m2-undo-golden.json");

    let state_req: UndoStateRequest =
        serde_json::from_value(fixture["undoStateRequest"].clone())
            .expect("deserialize undoStateRequest");
    validate_undo_state_request(&state_req).expect("validate golden UndoStateRequest");
    assert_eq!(
        serde_json::to_value(&state_req).expect("re-serialize undoStateRequest"),
        fixture["undoStateRequest"]
    );

    let state_active: UndoStateResponse =
        serde_json::from_value(fixture["undoStateResponseActive"].clone())
            .expect("deserialize undoStateResponseActive");
    assert_eq!(
        serde_json::to_value(&state_active).expect("re-serialize undoStateResponseActive"),
        fixture["undoStateResponseActive"]
    );

    let state_skipped: UndoStateResponse =
        serde_json::from_value(fixture["undoStateResponseSkipped"].clone())
            .expect("deserialize undoStateResponseSkipped");
    assert_eq!(
        serde_json::to_value(&state_skipped).expect("re-serialize undoStateResponseSkipped"),
        fixture["undoStateResponseSkipped"]
    );

    let preview_req: UndoPreviewRequest =
        serde_json::from_value(fixture["undoPreviewRequest"].clone())
            .expect("deserialize undoPreviewRequest");
    validate_undo_preview_request(&preview_req).expect("validate golden UndoPreviewRequest");
    assert_eq!(
        serde_json::to_value(&preview_req).expect("re-serialize undoPreviewRequest"),
        fixture["undoPreviewRequest"]
    );

    let preview_clean: UndoPreviewResponse =
        serde_json::from_value(fixture["undoPreviewResponseClean"].clone())
            .expect("deserialize undoPreviewResponseClean");
    assert_eq!(
        serde_json::to_value(&preview_clean).expect("re-serialize undoPreviewResponseClean"),
        fixture["undoPreviewResponseClean"]
    );

    let preview_ext: UndoPreviewResponse =
        serde_json::from_value(fixture["undoPreviewResponseWithExternalChanges"].clone())
            .expect("deserialize undoPreviewResponseWithExternalChanges");
    assert!(preview_ext.can_execute);
    assert!(preview_ext.requires_overwrite_confirmation);
    assert_eq!(preview_ext.blocking_reason, None);
    assert_eq!(
        serde_json::to_value(&preview_ext)
            .expect("re-serialize undoPreviewResponseWithExternalChanges"),
        fixture["undoPreviewResponseWithExternalChanges"]
    );

    let preview_blocked: UndoPreviewResponse =
        serde_json::from_value(fixture["undoPreviewResponseBlocked"].clone())
            .expect("deserialize undoPreviewResponseBlocked");
    assert!(!preview_blocked.can_execute);
    assert!(!preview_blocked.requires_overwrite_confirmation);
    assert!(preview_blocked.blocking_reason.is_some());
    assert_eq!(
        serde_json::to_value(&preview_blocked)
            .expect("re-serialize undoPreviewResponseBlocked"),
        fixture["undoPreviewResponseBlocked"]
    );

    let exec_req: ExecuteUndoRequest =
        serde_json::from_value(fixture["executeUndoRequest"].clone())
            .expect("deserialize executeUndoRequest");
    validate_execute_undo_request(&exec_req).expect("validate golden ExecuteUndoRequest");
    assert_eq!(
        serde_json::to_value(&exec_req).expect("re-serialize executeUndoRequest"),
        fixture["executeUndoRequest"]
    );

    let exec_resp: ExecuteUndoResponse =
        serde_json::from_value(fixture["executeUndoResponse"].clone())
            .expect("deserialize executeUndoResponse");
    assert_eq!(
        serde_json::to_value(&exec_resp).expect("re-serialize executeUndoResponse"),
        fixture["executeUndoResponse"]
    );
}
