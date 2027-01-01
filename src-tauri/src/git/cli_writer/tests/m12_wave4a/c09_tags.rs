//! c06 + c09 + Q12：Tags 只读元数据、轻量/附注（多行与 `#` 特殊字符）/SSH 签名附注标签、
//! 同名本地分支与标签不混淆、检出标签进入分离头、重名与变旧目标拒绝、本地/远端删除严格隔离、
//! 单推与 Push Tags 不夹带分支、局部拒绝逐 ref 汇报且零自动强推、取消与 porcelain 解析单元测试。

use super::*;

#[test]
fn c09_unit_tag_push_porcelain_parser_and_safe_argv_invariants() {
    let raw = "\
To /tmp/bare-a.git
*\trefs/tags/v2.0.0:refs/tags/v2.0.0\t[new tag]
=\trefs/tags/v1.0.0:refs/tags/v1.0.0\t[up to date]
!\trefs/tags/v-conflict:refs/tags/v-conflict\t[rejected] (already exists)
-\t:refs/tags/v-old\t[deleted]
Done
";
    let parsed = parse_tag_push_porcelain(raw);
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].tag_name, "v2.0.0");
    assert_eq!(parsed[0].status, TagPushRefStatus::Created);
    assert_eq!(parsed[1].tag_name, "v1.0.0");
    assert_eq!(parsed[1].status, TagPushRefStatus::UpToDate);
    assert_eq!(parsed[2].tag_name, "v-conflict");
    assert_eq!(parsed[2].status, TagPushRefStatus::Rejected);
    assert!(parsed[2]
        .reason
        .as_deref()
        .is_some_and(|r| r.contains("already exists")));
    assert_eq!(parsed[3].tag_name, "v-old");
    assert_eq!(parsed[3].status, TagPushRefStatus::Deleted);

    // 校验安全参数绝不含强推/全分支推送标记
    let sample_oid = "1111111111111111111111111111111111111111";
    let args = build_safe_tag_push_git_args(
        "origin",
        &format!("{sample_oid}^{{tag}}:refs/tags/v2.0.0"),
    )
    .expect("build safe tag push args");
    let str_args: Vec<String> = args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(str_args.contains(&"--porcelain".to_string()));
    assert!(str_args.contains(&"--no-follow-tags".to_string()));
    assert!(str_args.contains(&"--no-recurse-submodules".to_string()));
    for forbidden in ["--force", "-f", "--tags", "--all", "--mirror", "--prune"] {
        assert!(
            !str_args.iter().any(|a| a == forbidden),
            "safe tag push args must never include '{forbidden}'"
        );
    }
    assert!(
        build_safe_tag_push_git_args("origin", "+refs/tags/v1:refs/tags/v1").is_err(),
        "force refspec '+' must be rejected"
    );
}

#[test]
fn c09_tags_create_ssh_sign_same_name_branch_checkout_and_local_delete() {
    let fx = DualBareRemotesFixture::new("turret-w4a-c09-local-sign");
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    // 创建与未来标签同名的本地分支 `v-same`（指向 commit B），验证后续在 commit A 上建同名标签与检出绝不混淆
    fx.git_ok_in(&fx.work_repo, &["branch", "v-same", &commit_b]);

    // 在独立临时目录生成 SSH Ed25519 签名密钥与 allowed_signers（零触碰真实 ~/.ssh）
    let ssh_dir = fx.root.path().join("ssh-sign-keys");
    fs::create_dir_all(&ssh_dir).expect("create ssh_dir");
    let key_path = ssh_dir.join("id_ed25519");
    let keygen_out = std::process::Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-f"])
        .arg(&key_path)
        .output()
        .expect("run ssh-keygen for isolated test signing key");
    assert!(
        keygen_out.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&keygen_out.stderr)
    );
    let pub_key = fs::read_to_string(ssh_dir.join("id_ed25519.pub"))
        .expect("read generated ed25519 pub key")
        .trim()
        .to_string();
    let allowed_signers = ssh_dir.join("allowed_signers");
    fs::write(&allowed_signers, format!("test@turret.local {pub_key}\n"))
        .expect("write allowed_signers");
    let empty_allowed_signers = ssh_dir.join("empty_allowed_signers");
    fs::write(&empty_allowed_signers, b"").expect("write empty_allowed_signers");

    fx.git_ok_in(&fx.work_repo, &["config", "--local", "gpg.format", "ssh"]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "user.signingkey",
            &key_path.to_string_lossy(),
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "gpg.ssh.allowedSignersFile",
            &allowed_signers.to_string_lossy(),
        ],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 在历史 commit A 上创建与本地分支同名的轻量标签 `v-same`
        let light_resp = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-same".to_string(),
                target_ref: commit_a.clone(),
                expected_target_oid: commit_a.clone(),
                kind: TagKind::Lightweight,
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-c09-create-light".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("create lightweight tag v-same");
        assert!(!light_resp.refresh_failed);
        assert_eq!(light_resp.created_tag_name, "v-same");
        let light_tag = light_resp.created_tag.as_ref().expect("light tag present");
        assert_eq!(light_tag.kind, TagKind::Lightweight);
        assert_eq!(light_tag.object_oid, commit_a);
        assert_eq!(light_tag.target_oid, commit_a);
        assert_eq!(light_tag.target_type, "commit");
        assert_eq!(light_tag.signature_status, TagSignatureStatus::Unsigned);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["cat-file", "-t", "refs/tags/v-same"]),
            "commit"
        );
        // 同名本地分支 `refs/heads/v-same` 保持指向 commit B 纹丝不动
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/heads/v-same"]),
            commit_b
        );

        // 2. 创建附注标签（含多行、`#` 注释行与特殊字符）
        let multiline_msg = "Release v1.0.0\n\n# 保留井号注释行\n特殊字符: !@#$%^&*()_+\t制表符";
        let ann_resp = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v1.0.0".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: commit_b.clone(),
                kind: TagKind::Annotated,
                message: Some(multiline_msg.to_string()),
                sign: false,
                signing_key: None,
                operation_id: "op-c09-create-ann".to_string(),
                expected_state_version: light_resp.snapshot.state_version,
            },
        )
        .await
        .expect("create annotated tag v1.0.0");
        assert!(!ann_resp.refresh_failed);
        let ann_tag = ann_resp.created_tag.as_ref().expect("annotated tag present");
        assert_eq!(ann_tag.kind, TagKind::Annotated);
        assert_ne!(ann_tag.object_oid, commit_b);
        assert_eq!(ann_tag.target_oid, commit_b);
        assert_eq!(ann_tag.target_type, "commit");
        assert_eq!(ann_tag.subject.as_deref(), Some("Release v1.0.0"));
        assert_eq!(ann_tag.message.as_deref(), Some(multiline_msg));
        assert_eq!(ann_tag.tagger_name.as_deref(), Some("Turret Test"));
        assert_eq!(ann_tag.tagger_email.as_deref(), Some("test@turret.local"));
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["cat-file", "-t", "refs/tags/v1.0.0"]),
            "tag"
        );

        // 3. 创建 SSH 签名附注标签，并核验原生 `git verify-tag` 与 `repo_list_tags`（含 SignedValid / Unverified / SignedUnknownKey）
        let signed_msg = "Signed release v2.0.0\n\n# kept under signature\nLine 2";
        let signed_resp = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v2.0.0-signed".to_string(),
                target_ref: commit_a.clone(),
                expected_target_oid: commit_a.clone(),
                kind: TagKind::Annotated,
                message: Some(signed_msg.to_string()),
                sign: true,
                signing_key: None,
                operation_id: "op-c09-create-ssh-signed".to_string(),
                expected_state_version: ann_resp.snapshot.state_version,
            },
        )
        .await
        .expect("create SSH signed annotated tag");
        assert!(!signed_resp.refresh_failed);
        let signed_tag = signed_resp
            .created_tag
            .as_ref()
            .expect("signed tag present");
        assert_eq!(signed_tag.kind, TagKind::Annotated);
        assert_eq!(signed_tag.target_oid, commit_a);
        assert_eq!(signed_tag.message.as_deref(), Some(signed_msg));
        assert_eq!(
            signed_tag.signature_status,
            TagSignatureStatus::SignedValid
        );
        assert!(signed_tag.signature_detail.is_some());

        // 原生 `git verify-tag` 独立核验必须通过
        fx.git_ok_in(&fx.work_repo, &["verify-tag", "refs/tags/v2.0.0-signed"]);

        // 列表查询：verifySignatures=false 时为 Unverified；verifySignatures=true 时为 SignedValid
        let list_fast = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect("list tags fast");
        let signed_fast = list_fast
            .tags
            .iter()
            .find(|t| t.name == "v2.0.0-signed")
            .expect("v2.0.0-signed in fast list");
        assert_eq!(signed_fast.signature_status, TagSignatureStatus::Unverified);

        let list_verified = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: true,
            },
        )
        .await
        .expect("list tags verified");
        let signed_verified = list_verified
            .tags
            .iter()
            .find(|t| t.name == "v2.0.0-signed")
            .expect("v2.0.0-signed in verified list");
        assert_eq!(
            signed_verified.signature_status,
            TagSignatureStatus::SignedValid
        );

        // 切换为空 allowedSignersFile 时准确识别为 SignedUnknownKey（绝不阻塞）
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "gpg.ssh.allowedSignersFile",
                &empty_allowed_signers.to_string_lossy(),
            ],
        );
        let list_unknown = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: true,
            },
        )
        .await
        .expect("list tags unknown signer");
        let signed_unknown = list_unknown
            .tags
            .iter()
            .find(|t| t.name == "v2.0.0-signed")
            .expect("v2.0.0-signed in unknown list");
        assert_eq!(
            signed_unknown.signature_status,
            TagSignatureStatus::SignedUnknownKey
        );

        // 4. 重名标签拒绝 + 变旧 expectedTargetOid 拒绝
        let dup_tag_err = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v1.0.0".to_string(),
                target_ref: commit_a.clone(),
                expected_target_oid: commit_a.clone(),
                kind: TagKind::Lightweight,
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-c09-dup-tag".to_string(),
                expected_state_version: signed_resp.snapshot.state_version,
            },
        )
        .await
        .expect_err("duplicate tag create must fail");
        assert_eq!(dup_tag_err.code, AppErrorCode::InvalidInput);
        // 原 v1.0.0 对象 OID 纹丝未变
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v1.0.0"]),
            ann_tag.object_oid
        );

        let snap_after_dup_tag = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after duplicate tag");
        let stale_target_err = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-stale-target".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: commit_a.clone(),
                kind: TagKind::Lightweight,
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-c09-stale-target".to_string(),
                expected_state_version: snap_after_dup_tag.state_version,
            },
        )
        .await
        .expect_err("drifted expectedTargetOid must fail with StaleState");
        assert_eq!(stale_target_err.code, AppErrorCode::StaleState);

        // 5. 检出同名标签 `refs/tags/v-same` 与附注标签 `refs/tags/v1.0.0`：均稳定进入分离头且不附着同名分支
        let snap_before_checkout = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before checkout");
        let checkout_same = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/v-same".to_string(),
                expected_target_oid: Some(commit_a.clone()),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-c09-checkout-same-tag".to_string(),
                expected_state_version: snap_before_checkout.state_version,
            },
        )
        .await
        .expect("checkout refs/tags/v-same");
        assert_eq!(checkout_same.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(checkout_same.snapshot.head_branch, None);
        assert_eq!(
            checkout_same.snapshot.head_oid.as_deref(),
            Some(commit_a.as_str())
        );

        let checkout_ann = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/v1.0.0".to_string(),
                expected_target_oid: Some(commit_b.clone()),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-c09-checkout-ann-tag".to_string(),
                expected_state_version: checkout_same.snapshot.state_version,
            },
        )
        .await
        .expect("checkout refs/tags/v1.0.0");
        assert_eq!(checkout_ann.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(
            checkout_ann.snapshot.head_oid.as_deref(),
            Some(commit_b.as_str())
        );

        // 切回 main 准备删除验证
        let back_main = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/heads/main".to_string(),
                expected_target_oid: Some(commit_b.clone()),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-c09-back-main".to_string(),
                expected_state_version: checkout_ann.snapshot.state_version,
            },
        )
        .await
        .expect("switch back to main");

        // 6. 本地删除带过期 expectedObjectOid 拒绝；正确 OID 原子删除且不动同名本地分支 `refs/heads/v-same`
        let stale_del_err = commands::repo_tag_delete_local_in_state(
            &state,
            TagDeleteLocalRequest {
                repo_id: repo_id.clone(),
                name: "v-same".to_string(),
                expected_object_oid: commit_b.clone(),
                operation_id: "op-c09-del-stale-oid".to_string(),
                expected_state_version: back_main.snapshot.state_version,
            },
        )
        .await
        .expect_err("delete local tag with wrong expectedObjectOid must fail");
        assert_eq!(stale_del_err.code, AppErrorCode::StaleState);

        let snap_after_stale_del = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after stale delete");
        let del_same = commands::repo_tag_delete_local_in_state(
            &state,
            TagDeleteLocalRequest {
                repo_id: repo_id.clone(),
                name: "v-same".to_string(),
                expected_object_oid: commit_a.clone(),
                operation_id: "op-c09-del-same-ok".to_string(),
                expected_state_version: snap_after_stale_del.state_version,
            },
        )
        .await
        .expect("delete local tag v-same");
        assert_eq!(del_same.deleted_tag_name, "v-same");
        assert_eq!(del_same.deleted_object_oid, commit_a);
        // 同名本地分支 `refs/heads/v-same` 依然完好
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/heads/v-same"]),
            commit_b
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn c09_tags_dual_remote_push_partial_reject_remote_delete_and_cancel() {
    let fx = DualBareRemotesFixture::new("turret-w4a-c09-dual-remote");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    // 挂载两个独立 bare 远端：origin -> bare_a，mirror2 -> bare_b
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "mirror2", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["push", "mirror2", "main"]);

    // 在 bare_a 预先放置一个远端标签 `v-conflict`（指向 commit_a）和同名远端分支 `refs/heads/v-single`（用于验证远端删标签不误删同名分支！）
    fx.git_ok_in(&fx.work_repo, &["tag", "v-conflict", &commit_a]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "push",
            "origin",
            "refs/tags/v-conflict:refs/tags/v-conflict",
        ],
    );
    fx.git_ok_in(&fx.work_repo, &["branch", "v-single", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "v-single"]);
    // 把本地 `v-conflict` 改指 commit_b 以制造与远端 bare_a 的冲突
    fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-conflict", &commit_b]);

    // 本地另建一条未推送的新分支 `unpushed-branch`，验证推标签绝不夹带任何分支
    fx.git_ok_in(&fx.work_repo, &["branch", "unpushed-branch", &commit_b]);

    // 本地创建待推送标签：`v-single`（附注）与 `v-extra`（轻量）
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-single", "-m", "single tag", &commit_a],
    );
    fx.git_ok_in(&fx.work_repo, &["tag", "v-extra", &commit_b]);
    let v_single_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-single"]);
    let v_extra_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-extra"]);
    let v_conflict_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-conflict"]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 单推 `v-single` 到 `origin`（绝不推其他标签、绝不夹带分支、绝不碰 mirror2）
        let single_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let single_sink = Arc::clone(&single_frames);
        let single_resp = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-single".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-single".to_string(),
                    object_oid: v_single_oid.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c09-push-single".to_string(),
                expected_state_version: snap0.state_version,
            },
            move |frame| {
                single_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect("push single tag v-single to origin");
        assert!(single_resp.all_succeeded);
        assert!(!single_resp.has_rejected);
        assert!(!single_resp.has_unknown);
        assert_eq!(single_resp.ref_results.len(), 1);
        assert_eq!(single_resp.ref_results[0].tag_name, "v-single");
        assert_eq!(single_resp.ref_results[0].status, TagPushRefStatus::Created);
        assert_sync_stream_terminal(&single_frames.lock().unwrap(), "op-c09-push-single", false);

        // 核验 bare_a 收到 v-single 且无 unpushed-branch，bare_b 零标签变化
        let bare_a_refs = fx.git_readonly_stdout_in(&fx.bare_a, &["show-ref"]);
        assert!(bare_a_refs.contains("refs/tags/v-single"));
        assert!(!bare_a_refs.contains("refs/tags/v-extra"));
        assert!(!bare_a_refs.contains("refs/heads/unpushed-branch"));
        let bare_b_tags =
            fx.git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--tags", "mirror2"]);
        assert!(bare_b_tags.is_empty(), "mirror2 must remain untouched");

        // 2. Push Tags（All）到 `origin`：v-extra 成功创建、v-single 已最新、v-conflict 被拒绝（局部拒绝逐 ref 汇报且无自动强推！）
        let all_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let all_sink = Arc::clone(&all_frames);
        let all_resp = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![
                    TagPushExpectedRef {
                        tag_name: "v-conflict".to_string(),
                        object_oid: v_conflict_oid.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-extra".to_string(),
                        object_oid: v_extra_oid.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-single".to_string(),
                        object_oid: v_single_oid.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c09-push-all-partial".to_string(),
                expected_state_version: single_resp.snapshot.state_version,
            },
            move |frame| {
                all_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect("push all tags with partial rejection must return structured ref_results");
        assert!(!all_resp.all_succeeded);
        assert!(all_resp.has_rejected);
        assert!(!all_resp.has_unknown);
        assert_sync_stream_terminal(
            &all_frames.lock().unwrap(),
            "op-c09-push-all-partial",
            false,
        );

        let res_extra = all_resp
            .ref_results
            .iter()
            .find(|r| r.tag_name == "v-extra")
            .expect("v-extra in ref_results");
        assert_eq!(res_extra.status, TagPushRefStatus::Created);
        let res_conflict = all_resp
            .ref_results
            .iter()
            .find(|r| r.tag_name == "v-conflict")
            .expect("v-conflict in ref_results");
        assert_eq!(res_conflict.status, TagPushRefStatus::Rejected);

        // 验证 bare_a：v-extra 已落地，v-conflict 保持原 commit_a（绝无自动强推），unpushed-branch 绝未被夹带，mirror2 仍为空
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-conflict"]),
            commit_a
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-extra"]),
            commit_b
        );
        assert!(!fx
            .git_readonly_stdout_in(&fx.bare_a, &["show-ref"])
            .contains("unpushed-branch"));
        assert!(fx
            .git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--tags", "mirror2"])
            .is_empty());

        // 3. 把 `v-single` 也推到 `mirror2`，然后仅从 `origin` 删除远端标签 `v-single`：
        //    验证：origin 的 refs/tags/v-single 被删；origin 同名分支 refs/heads/v-single 完好；
        //    本地 refs/tags/v-single 完好；mirror2 的 refs/tags/v-single 完好！
        let push_b = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "mirror2".to_string(),
                expected_push_url: bare_b_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-single".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-single".to_string(),
                    object_oid: v_single_oid.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c09-push-single-b".to_string(),
                expected_state_version: all_resp.snapshot.state_version,
            },
            |_| {},
        )
        .await
        .expect("push v-single to mirror2");
        assert!(push_b.all_succeeded);

        let del_rem_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let del_rem_sink = Arc::clone(&del_rem_frames);
        let del_rem = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-single".to_string(),
                expected_remote_object_oid: v_single_oid.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c09-del-remote-v-single".to_string(),
                expected_state_version: push_b.snapshot.state_version,
            },
            move |frame| {
                del_rem_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect("delete remote tag v-single on origin");
        assert!(del_rem.deleted);
        assert_eq!(del_rem.remote_ref, "refs/tags/v-single");
        assert_eq!(del_rem.ref_result.status, TagPushRefStatus::Deleted);
        assert_sync_stream_terminal(
            &del_rem_frames.lock().unwrap(),
            "op-c09-del-remote-v-single",
            false,
        );

        let bare_a_after_del = fx.git_readonly_stdout_in(&fx.bare_a, &["show-ref"]);
        assert!(!bare_a_after_del.contains("refs/tags/v-single"));
        assert!(
            bare_a_after_del.contains("refs/heads/v-single"),
            "远端同名分支 refs/heads/v-single 绝对不能被删标签误删"
        );
        // 本地标签与 mirror2 标签完好
        assert!(fx
            .git_readonly_stdout_in(&fx.work_repo, &["tag", "-l"])
            .lines()
            .any(|t| t == "v-single"));
        assert!(fx
            .git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--tags", "mirror2"])
            .contains("refs/tags/v-single"));

        // 4. 本地删除 `v-extra` 绝不删远端 `origin` 上的 `refs/tags/v-extra`
        let del_local = commands::repo_tag_delete_local_in_state(
            &state,
            TagDeleteLocalRequest {
                repo_id: repo_id.clone(),
                name: "v-extra".to_string(),
                expected_object_oid: v_extra_oid.clone(),
                operation_id: "op-c09-del-local-extra".to_string(),
                expected_state_version: del_rem.snapshot.state_version,
            },
        )
        .await
        .expect("delete local tag v-extra");
        assert_eq!(del_local.deleted_tag_name, "v-extra");
        assert!(fx
            .git_readonly_stdout_in(&fx.bare_a, &["show-ref"])
            .contains("refs/tags/v-extra"));

        // 5. 提前取消标签推送：返回 Cancelled 且唯一 Cancelled 终态帧、远端零改动
        let cancel_op = "op-c09-tag-push-cancel";
        commands::action_dispatch_in_state(
            &state,
            format!("operation.cancel:{cancel_op}"),
            Some(repo_id.clone()),
            None,
            None,
        )
        .await
        .expect("record pre-cancel for tag push");
        let cancel_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let cancel_sink = Arc::clone(&cancel_frames);
        let cancel_err = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "mirror2".to_string(),
                expected_push_url: bare_b_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-conflict".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-conflict".to_string(),
                    object_oid: v_conflict_oid.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: cancel_op.to_string(),
                expected_state_version: del_local.snapshot.state_version,
            },
            move |frame| {
                cancel_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect_err("pre-cancelled tag push must return Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_sync_stream_terminal(&cancel_frames.lock().unwrap(), cancel_op, true);
        assert!(!fx
            .git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--tags", "mirror2"])
            .contains("v-conflict"));

        let _ = state.close_repo(&repo_id).await;
    });
}
