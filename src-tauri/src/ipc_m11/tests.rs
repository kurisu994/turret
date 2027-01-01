use super::*;
use crate::ipc::AppErrorCode;

#[test]
fn tagged_enums_serialize_struct_variant_fields_as_camel_case() {
    let mutation = BookmarkMutationRequest::UpdateBookmark {
        bookmark_id: "bm-1".to_string(),
        name: "Turret".to_string(),
        folder_id: Some("folder-1".to_string()),
    };
    let mutation_json = serde_json::to_value(&mutation).expect("serialize BookmarkMutationRequest");
    assert_eq!(mutation_json["kind"], serde_json::json!("updateBookmark"));
    assert_eq!(mutation_json["bookmarkId"], serde_json::json!("bm-1"));
    assert_eq!(mutation_json["folderId"], serde_json::json!("folder-1"));
    assert!(mutation_json.get("bookmark_id").is_none());

    let clone_frame = CloneStreamFrame::Completed {
        operation_id: "op-clone-1".to_string(),
        seq: 3,
        repo_id: "repo-1".to_string(),
        worktree_path: "/tmp/repo".to_string(),
        canonical_git_dir_path: "/tmp/repo/.git".to_string(),
        state_version: 1,
    };
    let clone_json = serde_json::to_value(&clone_frame).expect("serialize CloneStreamFrame");
    assert_eq!(clone_json["kind"], serde_json::json!("completed"));
    assert_eq!(clone_json["operationId"], serde_json::json!("op-clone-1"));
    assert_eq!(
        clone_json["canonicalGitDirPath"],
        serde_json::json!("/tmp/repo/.git")
    );
    assert_eq!(clone_json["stateVersion"], serde_json::json!(1));
    assert!(clone_json.get("operation_id").is_none());

    let sync_frame = SyncStreamFrame::AuthWaiting {
        operation_id: "op-sync-1".to_string(),
        seq: 2,
        prompt_hint: Some("Touch SSH security key".to_string()),
    };
    let sync_json = serde_json::to_value(&sync_frame).expect("serialize SyncStreamFrame");
    assert_eq!(sync_json["kind"], serde_json::json!("authWaiting"));
    assert_eq!(sync_json["operationId"], serde_json::json!("op-sync-1"));
    assert_eq!(
        sync_json["promptHint"],
        serde_json::json!("Touch SSH security key")
    );
    assert!(sync_json.get("prompt_hint").is_none());

    let str_patch = StringFieldPatch::Set {
        value: "Alice".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&str_patch).expect("serialize StringFieldPatch"),
        serde_json::json!({ "op": "set", "value": "Alice" })
    );

    let gpg_patch = GpgSignFieldPatch::Set {
        value: GpgSignSetting::Enabled,
    };
    assert_eq!(
        serde_json::to_value(&gpg_patch).expect("serialize GpgSignFieldPatch"),
        serde_json::json!({ "op": "set", "value": "Enabled" })
    );
}

#[test]
fn repo_identity_allowlist_and_validation_enforce_strict_three_key_boundary() {
    assert_eq!(
        ALLOWED_REPO_IDENTITY_GIT_KEYS,
        ["user.name", "user.email", "commit.gpgSign"]
    );
    assert_eq!(RepoIdentityField::UserName.git_config_key(), "user.name");
    assert_eq!(RepoIdentityField::UserEmail.git_config_key(), "user.email");
    assert_eq!(
        RepoIdentityField::GpgSign.git_config_key(),
        "commit.gpgSign"
    );

    assert!(is_allowed_repo_identity_git_key("user.name"));
    assert!(is_allowed_repo_identity_git_key("user.email"));
    assert!(is_allowed_repo_identity_git_key("commit.gpgSign"));
    assert!(!is_allowed_repo_identity_git_key("user.signingKey"));
    assert!(!is_allowed_repo_identity_git_key("core.editor"));
    assert!(!is_allowed_repo_identity_git_key("commit.gpgsign"));

    let valid = RepoIdentityUpdateRequest {
        repo_id: "repo-1".to_string(),
        operation_id: "op-id-1".to_string(),
        expected_config_version: "cfg-v1".to_string(),
        expected_common_git_dir_path: "/tmp/repo/.git".to_string(),
        user_name: StringFieldPatch::Set {
            value: "Alice Dev".to_string(),
        },
        user_email: StringFieldPatch::Clear,
        gpg_sign: GpgSignFieldPatch::Set {
            value: GpgSignSetting::Disabled,
        },
    };
    validate_repo_identity_update_request(&valid).expect("valid identity update must pass");

    let mut bad_newline = valid.clone();
    bad_newline.user_name = StringFieldPatch::Set {
        value: "Alice\nBob".to_string(),
    };
    assert_eq!(
        validate_repo_identity_update_request(&bad_newline)
            .expect_err("newline in userName must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut bad_empty = valid;
    bad_empty.user_email = StringFieldPatch::Set {
        value: "   ".to_string(),
    };
    assert_eq!(
        validate_repo_identity_update_request(&bad_empty)
            .expect_err("blank set value must fail")
            .code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn clone_history_and_sync_validators_reject_invalid_inputs_and_option_injection() {
    let valid_clone = CloneRepoRequest {
        remote_url: "https://example.com/org/repo.git".to_string(),
        target_path: "/tmp/clone-dest".to_string(),
        branch: Some("main".to_string()),
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-clone-1".to_string(),
    };
    validate_clone_request(&valid_clone).expect("valid clone request must pass");

    let mut bad_clone_url = valid_clone.clone();
    bad_clone_url.remote_url = "--upload-pack=evil".to_string();
    assert_eq!(
        validate_clone_request(&bad_clone_url)
            .expect_err("leading dash remoteUrl must be rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let valid_history = CommitHistoryRequest {
        repo_id: "repo-1".to_string(),
        ref_name: Some("refs/heads/main".to_string()),
        cursor: Some(CommitHistoryCursor {
            last_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
            last_committer_timestamp_sec: 1_700_000_000,
            offset: 50,
        }),
        limit: 50,
        request_id: "req-hist-1".to_string(),
    };
    validate_history_request(&valid_history).expect("valid history request must pass");

    let mut zero_limit = valid_history;
    zero_limit.limit = 0;
    assert_eq!(
        validate_history_request(&zero_limit)
            .expect_err("limit=0 must be rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let valid_fetch = FetchRequest {
        repo_id: "repo-1".to_string(),
        remote_name: Some("origin".to_string()),
        prune: true,
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-fetch-1".to_string(),
        expected_state_version: 2,
    };
    validate_fetch_request(&valid_fetch).expect("valid fetch request must pass");

    let valid_pull = PullRequest {
        repo_id: "repo-1".to_string(),
        remote_name: Some("origin".to_string()),
        branch_name: Some("main".to_string()),
        strategy: PullStrategy::Rebase,
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-pull-1".to_string(),
        expected_state_version: 2,
    };
    validate_pull_request(&valid_pull).expect("valid pull request must pass");

    let valid_push = PushRequest {
        repo_id: "repo-1".to_string(),
        remote_name: Some("origin".to_string()),
        branch_name: Some("main".to_string()),
        set_upstream: true,
        publish: false,
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-push-1".to_string(),
        expected_state_version: 2,
    };
    validate_push_request(&valid_push).expect("valid push request must pass");

    assert_eq!(
        validate_sync_request("repo-1", "op-1", Some("--all"), None)
            .expect_err("leading dash remoteName must be rejected")
            .code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn parse_git_clone_progress_chunk_handles_phases_cr_updates_and_never_fakes_unknown_percent() {
    let stderr_chunk = concat!(
        "Cloning into '/tmp/turret-demo'...\n",
        "remote: Enumerating objects: 42, done.\n",
        "remote: Counting objects:  50% (21/42)\r",
        "remote: Counting objects: 100% (42/42), done.\n",
        "remote: Compressing objects:  75% (15/20)\r",
        "Receiving objects: 12, 128.00 KiB | 64.00 KiB/s\r",
        "Receiving objects:  64% (64/100), 1.25 MiB | 2.50 MiB/s\r",
        "Resolving deltas: 100% (20/20), done.\n",
        "Checking out files:  30% (3/10)\r",
        "Updating files: 100% (10/10), done.\n",
    );

    let frames = parse_git_clone_progress_chunk(stderr_chunk);
    assert_eq!(frames.len(), 10);

    assert_eq!(frames[0].phase, ClonePhase::Preparing);
    assert_eq!(frames[0].percent, None);
    assert_eq!(frames[0].received, None);
    assert_eq!(frames[0].total, None);

    assert_eq!(frames[1].phase, ClonePhase::Enumerating);
    assert_eq!(frames[1].percent, None);
    assert_eq!(frames[1].received, Some(42));
    assert_eq!(frames[1].total, None);

    assert_eq!(frames[2].phase, ClonePhase::Counting);
    assert_eq!(frames[2].percent, Some(50));
    assert_eq!(frames[2].received, Some(21));
    assert_eq!(frames[2].total, Some(42));

    assert_eq!(frames[4].phase, ClonePhase::Compressing);
    assert_eq!(frames[4].percent, Some(75));
    assert_eq!(frames[4].received, Some(15));
    assert_eq!(frames[4].total, Some(20));

    // 未知总量行绝不伪造百分比
    assert_eq!(frames[5].phase, ClonePhase::Receiving);
    assert_eq!(frames[5].percent, None);
    assert_eq!(frames[5].received, Some(12));
    assert_eq!(frames[5].total, None);

    assert_eq!(frames[6].phase, ClonePhase::Receiving);
    assert_eq!(frames[6].percent, Some(64));
    assert_eq!(frames[6].received, Some(64));
    assert_eq!(frames[6].total, Some(100));

    assert_eq!(frames[7].phase, ClonePhase::Resolving);
    assert_eq!(frames[7].percent, Some(100));
    assert_eq!(frames[7].received, Some(20));
    assert_eq!(frames[7].total, Some(20));

    assert_eq!(frames[8].phase, ClonePhase::CheckingOut);
    assert_eq!(frames[8].percent, Some(30));
    assert_eq!(frames[8].received, Some(3));
    assert_eq!(frames[8].total, Some(10));

    assert_eq!(frames[9].phase, ClonePhase::CheckingOut);
    assert_eq!(frames[9].percent, Some(100));
    assert_eq!(frames[9].received, Some(10));
    assert_eq!(frames[9].total, Some(10));
}

#[test]
fn repo_identity_strict_allowlist_denies_unknown_fields_and_locks_enums() {
    // 顶层含未知字段（如 userSigningKey）必须反序列化失败
    let with_unknown_top = serde_json::json!({
        "repoId": "repo-1",
        "operationId": "op-1",
        "expectedConfigVersion": "cfg-1",
        "expectedCommonGitDirPath": "/tmp/repo/.git",
        "userName": { "op": "keep" },
        "userEmail": { "op": "keep" },
        "gpgSign": { "op": "keep" },
        "userSigningKey": "DEADBEEF"
    });
    assert!(
        serde_json::from_value::<RepoIdentityUpdateRequest>(with_unknown_top).is_err(),
        "RepoIdentityUpdateRequest must deny unknown field userSigningKey"
    );

    // Set / Keep / Clear 补丁含多余未知键必须全部拒绝
    let set_extra = serde_json::json!({ "op": "set", "value": "Alice", "extra": true });
    assert!(serde_json::from_value::<StringFieldPatch>(set_extra).is_err());

    let keep_extra = serde_json::json!({ "op": "keep", "value": "unexpected" });
    assert!(serde_json::from_value::<StringFieldPatch>(keep_extra).is_err());

    let clear_extra = serde_json::json!({ "op": "clear", "extra": 1 });
    assert!(serde_json::from_value::<GpgSignFieldPatch>(clear_extra).is_err());

    // 合法 Keep / Set / Clear 补丁正常反序列化
    assert_eq!(
        serde_json::from_value::<StringFieldPatch>(serde_json::json!({ "op": "keep" }))
            .expect("valid keep patch"),
        StringFieldPatch::Keep
    );
    assert_eq!(
        serde_json::from_value::<GpgSignFieldPatch>(serde_json::json!({ "op": "clear" }))
            .expect("valid clear patch"),
        GpgSignFieldPatch::Clear
    );

    // RepoIdentityFieldWriteResult 强类型白名单枚举校验
    let valid_result = RepoIdentityFieldWriteResult {
        field: RepoIdentityField::GpgSign,
        git_config_key: RepoIdentityGitConfigKey::CommitGpgSign,
        requested_op: RepoIdentityPatchOp::Clear,
        succeeded: true,
        error: None,
    };
    let encoded = serde_json::to_value(&valid_result).expect("serialize write result");
    assert_eq!(encoded["gitConfigKey"], serde_json::json!("commit.gpgSign"));
    assert_eq!(encoded["requestedOp"], serde_json::json!("clear"));
    let decoded: RepoIdentityFieldWriteResult =
        serde_json::from_value(encoded).expect("deserialize write result");
    assert_eq!(decoded, valid_result);

    let illegal_key = serde_json::json!({
        "field": "gpgSign",
        "gitConfigKey": "user.signingKey",
        "requestedOp": "set",
        "succeeded": true,
        "error": null
    });
    assert!(serde_json::from_value::<RepoIdentityFieldWriteResult>(illegal_key).is_err());

    let illegal_op = serde_json::json!({
        "field": "userName",
        "gitConfigKey": "user.name",
        "requestedOp": "delete",
        "succeeded": true,
        "error": null
    });
    assert!(serde_json::from_value::<RepoIdentityFieldWriteResult>(illegal_op).is_err());
}

#[test]
fn validators_enforce_publish_auth_checkout_intent_commit_diff_and_integer_bounds() {
    // P1-08: publish=true + NonInteractive 被拒；ForegroundInteractive 放行
    let publish_noninteractive = PushRequest {
        repo_id: "repo-1".to_string(),
        remote_name: Some("origin".to_string()),
        branch_name: Some("feat/m11".to_string()),
        set_upstream: true,
        publish: true,
        auth_mode: SyncAuthMode::NonInteractive,
        operation_id: "op-push-bad".to_string(),
        expected_state_version: 1,
    };
    assert_eq!(
        validate_push_request(&publish_noninteractive)
            .expect_err("publish + nonInteractive must fail")
            .code,
        AppErrorCode::InvalidInput
    );
    let mut publish_interactive = publish_noninteractive;
    publish_interactive.auth_mode = SyncAuthMode::ForegroundInteractive;
    validate_push_request(&publish_interactive).expect("publish + foreground must pass");

    // P2-10: CheckoutRefRequest 拒绝 BrowseHistory，放行 Checkout，校验 expectedStateVersion
    let checkout_browse = CheckoutRefRequest {
        repo_id: "repo-1".to_string(),
        target_ref: "refs/heads/main".to_string(),
        intent: RefSelectionIntent::BrowseHistory,
        operation_id: "op-co-bad".to_string(),
        expected_state_version: 1,
        expected_target_oid: None,
    };
    assert_eq!(
        validate_checkout_ref_request(&checkout_browse)
            .expect_err("BrowseHistory must be rejected")
            .code,
        AppErrorCode::InvalidInput
    );
    let mut checkout_ok = checkout_browse;
    checkout_ok.intent = RefSelectionIntent::Checkout;
    validate_checkout_ref_request(&checkout_ok).expect("Checkout intent must pass");
    checkout_ok.expected_state_version = MAX_JS_SAFE_INT + 1;
    assert_eq!(
        validate_checkout_ref_request(&checkout_ok)
            .expect_err("expectedStateVersion > MAX_JS_SAFE_INT must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // P1-06: validate_commit_diff_request Parent 绑定与根提交空树语义
    let commit_diff_p1 = DiffRequest {
        repo_id: "repo-1".to_string(),
        repo_path: "src/lib/ipc.ts".to_string(),
        basis: DiffBasis::Commit,
        ignore_whitespace: false,
        state_version: 11,
        index_version: 4,
        request_id: Some("diff-p1".to_string()),
        hunk_index: Some(0),
        chunk_index: Some(0),
        commit_oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
        parent_oid: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
    };
    validate_commit_diff_request(&commit_diff_p1).expect("commit diff vs parent 1 must pass");

    let mut commit_diff_root = commit_diff_p1.clone();
    commit_diff_root.parent_oid = None;
    validate_commit_diff_request(&commit_diff_root)
        .expect("root commit diff with parent_oid=None must pass");

    let mut missing_commit_oid = commit_diff_p1.clone();
    missing_commit_oid.commit_oid = None;
    assert_eq!(
        validate_commit_diff_request(&missing_commit_oid)
            .expect_err("Commit basis without commitOid must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut blank_parent_oid = commit_diff_p1.clone();
    blank_parent_oid.parent_oid = Some("   ".to_string());
    assert_eq!(
        validate_commit_diff_request(&blank_parent_oid)
            .expect_err("blank parentOid must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let mut overflow_diff = commit_diff_p1;
    overflow_diff.state_version = MAX_JS_SAFE_INT + 1;
    assert_eq!(
        validate_commit_diff_request(&overflow_diff)
            .expect_err("stateVersion > MAX_JS_SAFE_INT must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // P1-09: limit > MAX_HISTORY_PAGE_LIMIT 与流式帧边界校验
    let over_limit = CommitHistoryRequest {
        repo_id: "repo-1".to_string(),
        ref_name: None,
        cursor: None,
        limit: MAX_HISTORY_PAGE_LIMIT + 1,
        request_id: "hist-over".to_string(),
    };
    assert_eq!(
        validate_history_request(&over_limit)
            .expect_err("limit > 1000 must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let bad_clone_frames = [
        // percent > 100
        CloneStreamFrame::Progress {
            operation_id: "op-1".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(101),
            received: Some(50),
            total: Some(100),
            message: None,
        },
        // total == 0
        CloneStreamFrame::Progress {
            operation_id: "op-1".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(100),
            received: Some(0),
            total: Some(0),
            message: None,
        },
        // received > total
        CloneStreamFrame::Progress {
            operation_id: "op-1".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(100),
            received: Some(101),
            total: Some(100),
            message: None,
        },
        // total == None 但 percent == Some(_)
        CloneStreamFrame::Progress {
            operation_id: "op-1".to_string(),
            seq: 1,
            phase: ClonePhase::Receiving,
            percent: Some(10),
            received: Some(10),
            total: None,
            message: None,
        },
        // seq 超出 JS 安全上界
        CloneStreamFrame::Cancelled {
            operation_id: "op-1".to_string(),
            seq: MAX_JS_SAFE_INT + 1,
            cleanup_status: CloneCleanupStatus::Cleaned,
            retained_temp_path: None,
        },
    ];
    for frame in &bad_clone_frames {
        assert_eq!(
            validate_clone_stream_frame(frame)
                .expect_err("invalid clone frame must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    let bad_sync_percent = SyncStreamFrame::Progress {
        operation_id: "op-sync".to_string(),
        seq: 1,
        phase: "Fetching".to_string(),
        percent: Some(101),
        message: None,
    };
    assert_eq!(
        validate_sync_stream_frame(&bad_sync_percent)
            .expect_err("sync percent=101 must fail")
            .code,
        AppErrorCode::InvalidInput
    );
}

#[test]
fn clone_progress_accumulator_and_strict_parser_reject_malformed_metrics_and_reassemble_utf8() {
    // 严格拒绝带负号/非法前缀、total==0、received>total 与越界整数
    for malformed in [
        "Receiving objects: -1% (1/100)",
        "Receiving objects: +50% (50/100)",
        "Receiving objects: abc50% (50/100)",
        "Receiving objects: 12.5% (12/100)",
        "Receiving objects: 101% (100/100)",
        "Receiving objects: 100% (0/0)",
        "Receiving objects: 0% (0/0)",
        "Receiving objects: 50% (101/100)",
        "Receiving objects: 50% (9007199254740992/9007199254740992)",
        "Receiving objects: 9007199254740992, done.",
        "Receiving objects: -5, done.",
        "Receiving objects: 50%",
    ] {
        assert!(
            parse_git_clone_progress_chunk(malformed).is_empty(),
            "malformed clone progress line must be rejected: {malformed:?}"
        );
    }

    // 生产流式累积器：跨 UTF-8 多字节字符切分 + `\r` 覆盖 + 末尾 finish 刷新
    let raw_stream = concat!(
        "Cloning into '/tmp/中文仓库'...\n",
        "remote: Counting objects:  50% (5/10)\r",
        "Receiving objects:  64% (64/100), 1.25 MiB | 2.50 MiB/s\r",
        "Updating files: 100% (10/10), done."
    );
    let bytes = raw_stream.as_bytes();
    let mut acc = CloneProgressStreamAccumulator::new();
    let mut collected = Vec::new();
    // 按 3 字节步长硬切片，刻意切断中文多字节 UTF-8 字符与数字边界
    for chunk in bytes.chunks(3) {
        collected.extend(acc.push_bytes(chunk));
    }
    collected.extend(acc.finish());
    assert!(acc.finish().is_empty());

    assert_eq!(collected.len(), 4);
    assert_eq!(collected[0].phase, ClonePhase::Preparing);
    assert!(collected[0]
        .message
        .as_deref()
        .unwrap_or("")
        .contains("中文仓库"));
    assert_eq!(collected[1].phase, ClonePhase::Counting);
    assert_eq!(collected[1].percent, Some(50));
    assert_eq!(collected[2].phase, ClonePhase::Receiving);
    assert_eq!(collected[2].percent, Some(64));
    assert_eq!(collected[2].received, Some(64));
    assert_eq!(collected[2].total, Some(100));
    assert_eq!(collected[3].phase, ClonePhase::CheckingOut);
    assert_eq!(collected[3].percent, Some(100));
}

#[test]
fn pull_and_push_validators_enforce_refspec_and_plain_branch_boundaries() {
    // R1-P1-06：Pull 拒绝任何带 ':' 的写入映射、'+' 强制前缀、refs/ 完整路径及非法引用格式
    let invalid_pull_branches = [
        "main:refs/heads/other",
        "main:other",
        ":other",
        "+main",
        "+main:refs/heads/main",
        "refs/heads/main",
        "HEAD",
        "@",
        "feat..bar",
        "feat@{0}",
        "feat//bar",
        "/main",
        "main/",
        "main.",
        ".hidden",
        "feat/.hidden",
        "main.lock",
        "feat~1",
        "feat^2",
        "feat*wild",
        "feat?mark",
        "feat[0]",
        "feat\\slash",
    ];
    for bad in invalid_pull_branches {
        let req = PullRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some(bad.to_string()),
            strategy: PullStrategy::Merge,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-pull-bad-ref".to_string(),
            expected_state_version: 1,
        };
        assert_eq!(
            validate_pull_request(&req)
                .expect_err(&format!("pull branch '{bad}' must be rejected"))
                .code,
            AppErrorCode::InvalidInput
        );
    }

    for good in ["main", "feat/sync-r2", "release-1.2.3", "hotfix/v2.0"] {
        let req = PullRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some(good.to_string()),
            strategy: PullStrategy::Rebase,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-pull-good-ref".to_string(),
            expected_state_version: 1,
        };
        validate_pull_request(&req)
            .unwrap_or_else(|err| panic!("valid pull branch '{good}' should pass: {err:?}"));
    }

    // R1-P0-01：Push 拒绝 ':' refspec、refs/ 完整路径与非法引用格式，允许合法本地分支短名（含 '+main'）
    for bad in [
        "main:refs/heads/other",
        "+main:main",
        ":main",
        "refs/heads/main",
        "HEAD",
        "@",
        "feat..bar",
        "main.lock",
    ] {
        let req = PushRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some(bad.to_string()),
            set_upstream: false,
            publish: false,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-push-bad-ref".to_string(),
            expected_state_version: 1,
        };
        assert_eq!(
            validate_push_request(&req)
                .expect_err(&format!("push branch '{bad}' must be rejected"))
                .code,
            AppErrorCode::InvalidInput
        );
    }

    let plus_branch_push = PushRequest {
        repo_id: "repo-1".to_string(),
        remote_name: Some("origin".to_string()),
        branch_name: Some("+main".to_string()),
        set_upstream: false,
        publish: false,
        auth_mode: SyncAuthMode::ForegroundInteractive,
        operation_id: "op-push-plus-branch".to_string(),
        expected_state_version: 1,
    };
    validate_push_request(&plus_branch_push)
        .expect("valid local branch short name '+main' must pass lexical push validation");
}

#[test]
fn sync_operation_response_refresh_failed_fields_preserve_golden_compatibility() {
    let base_json = serde_json::json!({
        "operationId": "op-sync-1",
        "snapshot": {
            "repoId": "repo-1",
            "worktreePath": "/tmp/repo",
            "gitDirPath": "/tmp/repo/.git",
            "stateVersion": 2,
            "indexVersion": 1,
            "headKind": "Normal",
            "headBranch": "main",
            "headOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "operationKind": "None",
            "operationStep": null,
            "operationTotal": null,
            "conflictCount": 0,
            "conflictedPaths": [],
            "files": [],
            "allowedActions": {
                "hasStagedChanges": false,
                "canCommit": false,
                "canStage": false,
                "canUnstage": false,
                "canContinueOperation": false,
                "canSkipOperation": false,
                "canAbortOperation": false,
                "canCreateBranchAtHead": true
            }
        },
        "refs": {
            "repoId": "repo-1",
            "stateVersion": 2,
            "headRef": "refs/heads/main",
            "headOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "dirty": false,
            "lastFetchTimestampMs": null,
            "localBranches": [],
            "remoteBranches": [],
            "tags": []
        },
        "rejectedNonFastForward": false,
        "hasConflicts": false,
        "diagnosticOutput": ""
    });

    let decoded: SyncOperationResponse =
        serde_json::from_value(base_json.clone()).expect("deserialize legacy golden response");
    assert!(!decoded.refresh_failed);
    assert!(decoded.refresh_error.is_none());

    // 默认 refresh_failed=false / refresh_error=None 时省略序列化，保证既有金样无损往返
    let roundtrip = serde_json::to_value(&decoded).expect("re-serialize golden response");
    assert_eq!(roundtrip, base_json);
    assert!(roundtrip.get("refreshFailed").is_none());
    assert!(roundtrip.get("refreshError").is_none());

    // 刷新失败时序列化为 camelCase refreshFailed + refreshError
    let mut with_refresh_err = decoded;
    with_refresh_err.refresh_failed = true;
    with_refresh_err.refresh_error = Some("refs refresh failed".to_string());
    let encoded_err =
        serde_json::to_value(&with_refresh_err).expect("serialize refresh failed response");
    assert_eq!(encoded_err["refreshFailed"], serde_json::json!(true));
    assert_eq!(
        encoded_err["refreshError"],
        serde_json::json!("refs refresh failed")
    );
    let decoded_err: SyncOperationResponse =
        serde_json::from_value(encoded_err).expect("roundtrip refresh failed response");
    assert_eq!(decoded_err, with_refresh_err);
}

#[test]
fn branch_create_request_track_upstream_is_backward_compatible_and_camel_case() {
    // 旧版请求省略 trackUpstream 字段时，必须向后兼容默认反序列化为 false
    let legacy_json = serde_json::json!({
        "repoId": "repo-1",
        "name": "feat/legacy",
        "startPoint": "refs/heads/main",
        "checkoutAfterCreate": true,
        "operationId": "op-branch-legacy",
        "expectedStateVersion": 3
    });
    let legacy_decoded: BranchCreateRequest = serde_json::from_value(legacy_json)
        .expect("legacy BranchCreateRequest without trackUpstream must deserialize");
    assert!(!legacy_decoded.track_upstream);
    assert_eq!(legacy_decoded.name, "feat/legacy");

    // 显式 trackUpstream: true 时应按 camelCase 无损往返序列化
    let tracking = BranchCreateRequest {
        repo_id: "repo-1".to_string(),
        name: "feature/login".to_string(),
        start_point: Some("refs/remotes/origin/feature/login".to_string()),
        checkout_after_create: true,
        track_upstream: true,
        operation_id: "op-branch-track".to_string(),
        expected_state_version: 4,
    };
    let encoded = serde_json::to_value(&tracking).expect("serialize tracking BranchCreateRequest");
    assert_eq!(encoded["trackUpstream"], serde_json::json!(true));
    assert!(encoded.get("track_upstream").is_none());
    let decoded: BranchCreateRequest =
        serde_json::from_value(encoded).expect("roundtrip tracking BranchCreateRequest");
    assert_eq!(decoded, tracking);

    // 非布尔类型的 trackUpstream 必须反序列化失败
    let non_bool_json = serde_json::json!({
        "repoId": "repo-1",
        "name": "feature/login",
        "startPoint": "refs/remotes/origin/feature/login",
        "checkoutAfterCreate": true,
        "trackUpstream": "true",
        "operationId": "op-branch-bad-bool",
        "expectedStateVersion": 4
    });
    assert!(
        serde_json::from_value::<BranchCreateRequest>(non_bool_json).is_err(),
        "non-boolean trackUpstream must fail deserialization"
    );

    // P2-01 & P2-03：与前端 m11.contract.test.ts 严格对齐的共享合法/非法远端起点词法契约用例
    for valid_remote_start in [
        "refs/remotes/origin/main",
        "origin/feature/login",
        "refs/remotes/origin/feature/HEAD",
        "origin/feature/HEAD",
        "refs/remotes/team/sub/release/v2",
    ] {
        let req = BranchCreateRequest {
            repo_id: "repo-1".to_string(),
            name: "feat/track-ok".to_string(),
            start_point: Some(valid_remote_start.to_string()),
            checkout_after_create: true,
            track_upstream: true,
            operation_id: "op-contract-valid".to_string(),
            expected_state_version: 2,
        };
        crate::git::cli_writer::validate_branch_create_request(&req).unwrap_or_else(|err| {
            panic!("valid trackUpstream startPoint '{valid_remote_start}' must pass: {err:?}")
        });
    }

    // R2-P2-01：直接读取共享金样 tests/fixtures/contracts/m11-golden.json 中的 invalidTrackUpstreamStartPoints，
    // 确保 Rust 与 TS 校验消费唯一共享真值集合（包含 Unicode C1 控制字符 U+0080/U+009F 与 Unicode 空白 U+0085/U+00A0/U+3000）
    let golden_raw = include_str!("../../../tests/fixtures/contracts/m11-golden.json");
    let golden_json: serde_json::Value =
        serde_json::from_str(golden_raw).expect("parse shared m11-golden.json");
    let shared_invalid_starts: Vec<Option<String>> = serde_json::from_value(
        golden_json
            .get("invalidTrackUpstreamStartPoints")
            .cloned()
            .expect("m11-golden.json must contain invalidTrackUpstreamStartPoints"),
    )
    .expect("deserialize invalidTrackUpstreamStartPoints");
    assert!(
        shared_invalid_starts.len() >= 37,
        "shared invalidTrackUpstreamStartPoints must include all baseline and Unicode cases"
    );
    assert!(shared_invalid_starts.contains(&Some("origin/a\u{0080}b".to_string())));
    assert!(shared_invalid_starts.contains(&Some("origin/a\u{0085}b".to_string())));
    assert!(shared_invalid_starts.contains(&Some("origin/a\u{009f}b".to_string())));
    assert!(shared_invalid_starts.contains(&Some("origin/a\u{00a0}b".to_string())));
    assert!(shared_invalid_starts.contains(&Some("origin/a\u{3000}b".to_string())));

    // R3-P2-01：RefEntry.trackableBranchName 向后兼容缺省省略与显式序列化往返
    let custom_ref = RefEntry {
        full_name: "refs/remotes/origin/feature/HEAD".to_string(),
        short_name: "origin/feature/HEAD".to_string(),
        kind: RefKind::RemoteBranch,
        target_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
        is_head: false,
        upstream_full_name: None,
        ahead_behind: None,
        remote_name: Some("origin/feature".to_string()),
        trackable_branch_name: Some("release/HEAD".to_string()),
    };
    let custom_ref_val = serde_json::to_value(&custom_ref).expect("serialize custom RefEntry");
    assert_eq!(
        custom_ref_val["trackableBranchName"],
        serde_json::json!("release/HEAD")
    );
    let custom_ref_rt: RefEntry =
        serde_json::from_value(custom_ref_val).expect("roundtrip custom RefEntry");
    assert_eq!(custom_ref_rt, custom_ref);

    // R3-P1-06：含 BOM（U+FEFF）与尾部 Unicode 空白的起点必须被词法校验拒绝
    for bom_or_trailing_ws in [
        "refs/remotes/origin/feature/login\u{00a0}",
        "refs/remotes/origin/feature/login\u{3000}",
        "refs/remotes/origin/feature/login\u{feff}",
        "\u{feff}refs/remotes/origin/feature/login",
    ] {
        let req = BranchCreateRequest {
            repo_id: "repo-1".to_string(),
            name: "feat/track-bom".to_string(),
            start_point: Some(bom_or_trailing_ws.to_string()),
            checkout_after_create: true,
            track_upstream: true,
            operation_id: "op-contract-bom".to_string(),
            expected_state_version: 2,
        };
        let err = crate::git::cli_writer::validate_branch_create_request(&req).expect_err(
            &format!("BOM/trailing-ws startPoint {bom_or_trailing_ws:?} must be rejected"),
        );
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    for bad_start in shared_invalid_starts {
        let req = BranchCreateRequest {
            repo_id: "repo-1".to_string(),
            name: "feat/track-bad".to_string(),
            start_point: bad_start.clone(),
            checkout_after_create: true,
            track_upstream: true,
            operation_id: "op-contract-bad".to_string(),
            expected_state_version: 2,
        };
        let err = crate::git::cli_writer::validate_branch_create_request(&req).expect_err(
            &format!("invalid trackUpstream startPoint {bad_start:?} must be rejected"),
        );
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }
}

#[test]
fn clone_progress_parser_supports_unpacking_objects_streaming_and_strict_validation() {
    // 1. 单块多行 Unpacking objects 解析（含速度、done.、ANSI CSI 序列与大小写变体）均映射到 ClonePhase::Receiving
    let single = parse_git_clone_progress_chunk(
        "Unpacking objects:   1% (1/63)\r\
         Unpacking objects:  50% (32/63), 12.34 KiB | 5.00 KiB/s\x1b[K\r\
         UNPACKING OBJECTS: 100% (63/63), 24.56 KiB | 10.00 KiB/s, done.\n",
    );
    assert_eq!(single.len(), 3);
    assert_eq!(single[0].phase, ClonePhase::Receiving);
    assert_eq!(single[0].percent, Some(1));
    assert_eq!(single[0].received, Some(1));
    assert_eq!(single[0].total, Some(63));

    assert_eq!(single[1].phase, ClonePhase::Receiving);
    assert_eq!(single[1].percent, Some(50));
    assert_eq!(single[1].received, Some(32));
    assert_eq!(single[1].total, Some(63));

    assert_eq!(single[2].phase, ClonePhase::Receiving);
    assert_eq!(single[2].percent, Some(100));
    assert_eq!(single[2].received, Some(63));
    assert_eq!(single[2].total, Some(63));

    // 2. 跨块 \r 流式分片重组（模拟 <=100 对象限速克隆从 Compressing 100% 62/62 推进到 Unpacking objects 100% 63/63）
    let mut acc = CloneProgressStreamAccumulator::new();
    let mut streamed = Vec::new();
    let chunks: &[&[u8]] = &[
        b"remote: Compressing objects: 100% (62/62), done.\nUnpacking obj",
        b"ects:  15% (10/63)\rUnpacking objects:  60% (38",
        b"/63), 10.00 KiB | 3.50 KiB/s\rUnpacking objects: 100% (63/63), done.",
    ];
    for chunk in chunks {
        streamed.extend(acc.push_bytes(chunk));
    }
    streamed.extend(acc.finish());

    assert_eq!(streamed.len(), 4);
    assert_eq!(streamed[0].phase, ClonePhase::Compressing);
    assert_eq!(streamed[0].percent, Some(100));
    assert_eq!(streamed[0].received, Some(62));
    assert_eq!(streamed[0].total, Some(62));

    assert_eq!(streamed[1].phase, ClonePhase::Receiving);
    assert_eq!(streamed[1].percent, Some(15));
    assert_eq!(streamed[1].received, Some(10));
    assert_eq!(streamed[1].total, Some(63));

    assert_eq!(streamed[2].phase, ClonePhase::Receiving);
    assert_eq!(streamed[2].percent, Some(60));
    assert_eq!(streamed[2].received, Some(38));
    assert_eq!(streamed[2].total, Some(63));

    assert_eq!(streamed[3].phase, ClonePhase::Receiving);
    assert_eq!(streamed[3].percent, Some(100));
    assert_eq!(streamed[3].received, Some(63));
    assert_eq!(streamed[3].total, Some(63));

    // 3. 未知总量计数行绝不伪造百分比
    let unknown_total = parse_git_clone_progress_chunk("Unpacking objects: 15\r");
    assert_eq!(unknown_total.len(), 1);
    assert_eq!(unknown_total[0].phase, ClonePhase::Receiving);
    assert_eq!(unknown_total[0].percent, None);
    assert_eq!(unknown_total[0].received, Some(15));
    assert_eq!(unknown_total[0].total, None);

    // 4. 沿用严格校验：畸形百分比、total == 0、received > total 与无总量百分比必须全部拒绝
    for malformed in [
        "Unpacking objects: -1% (1/63)\r",
        "Unpacking objects: 101% (63/63)\r",
        "Unpacking objects: 100% (0/0)\r",
        "Unpacking objects: 50% (64/63)\r",
        "Unpacking objects: 50%\r",
    ] {
        assert!(
            parse_git_clone_progress_chunk(malformed).is_empty(),
            "畸形的 Unpacking objects 进度行必须被严格拒绝: {malformed:?}"
        );
    }
}
