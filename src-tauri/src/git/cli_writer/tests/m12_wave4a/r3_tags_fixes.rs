//! M1.2 Wave 4A 第 3 轮（Tags & Checkout）精准双 bare 远端与单元回归测试：
//! 覆盖 `W4A-R1-P1-08`、`W4A-R1-P1-10`、`W4A-R1-P1-14`、`W4A-R1-P1-16`（检出启动守卫）、
//! `W4A-R2-P1-02`、`W4A-R2-P1-03`、`W4A-R2-P1-04` 与 `W4A-R2-P1-05`。

use super::*;
use std::collections::BTreeMap;

/// W4A-R1-P1-08 & W4A-R1-P1-16（检出）：
/// 1) 检出 `refs/tags/<name>` 与解析到标签的短名均必须提供确认目标提交 OID，省略即拒绝，普通分支仍可选；
/// 2) 标签检出在 Trace2 创建后、启动前受外部 `index.lock` 与关仓会话启动许可严格阻断。
#[test]
fn r3_p1_08_and_p1_16_tag_checkout_requires_expected_oid_and_enforces_spawn_guard() {
    // 1. 请求前置校验：refs/tags/* 必须带 expectedTargetOid；普通分支保持可选兼容
    let tag_without_oid = CheckoutRefRequest {
        repo_id: "repo-1".to_string(),
        target_ref: "refs/tags/v1.0.0".to_string(),
        intent: RefSelectionIntent::Checkout,
        operation_id: "op-r3-p1-08-missing-oid".to_string(),
        expected_state_version: 1,
        expected_target_oid: None,
    };
    assert_eq!(
        crate::ipc::validate_checkout_ref_request(&tag_without_oid)
            .expect_err("refs/tags/* checkout without expectedTargetOid must be rejected")
            .code,
        AppErrorCode::InvalidInput
    );

    let branch_without_oid = CheckoutRefRequest {
        repo_id: "repo-1".to_string(),
        target_ref: "refs/heads/main".to_string(),
        intent: RefSelectionIntent::Checkout,
        operation_id: "op-r3-p1-08-branch-ok".to_string(),
        expected_state_version: 1,
        expected_target_oid: None,
    };
    crate::ipc::validate_checkout_ref_request(&branch_without_oid)
        .expect("normal branch checkout without expectedTargetOid remains compatible");

    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-08-co-guard");
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-bound", "-m", "annotated tag A", &commit_a],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");

        // 2. 短标签名未携带 expectedTargetOid 同样被后端执行层拦截
        let err_short = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "v-bound".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r3-p1-08-short-no-oid".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect_err("short tag name checkout without expectedTargetOid must fail");
        assert_eq!(err_short.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]),
            commit_b
        );

        // 3. W4A-R1-P1-16：在 Trace2 创建后、子进程启动前注入外部 index.lock -> 必须在 pre-spawn 阻断
        let snap_after_short = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after failed short tag checkout");
        let lock_path = fx.work_repo.join(".git").join("index.lock");
        let lock_for_hook = lock_path.clone();
        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_cb = Arc::clone(&hook_fired);
        let err_lock = checkout_ref_with_before_spawn_hook(
            &handle,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/v-bound".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r3-p1-16-co-lock".to_string(),
                expected_state_version: snap_after_short.state_version,
                expected_target_oid: Some(commit_a.clone()),
            },
            None,
            Box::new(move || {
                hook_fired_cb.store(true, Ordering::SeqCst);
                fs::write(&lock_for_hook, b"external-lock").expect("write lock before spawn");
            }),
        )
        .await
        .expect_err("checkout_ref must block on external index.lock right before spawn");
        assert!(hook_fired.load(Ordering::SeqCst), "before_spawn hook must have fired");
        assert_eq!(err_lock.code, AppErrorCode::ExternalLock);
        let _ = fs::remove_file(&lock_path);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]),
            commit_b
        );

        // 4. 标签在外部被改指向 commit_b 后，携带旧确认 OID (commit_a) 检出返回 StaleState
        let snap_before_retag = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snap before retag");
        fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-bound", &commit_b]);
        let err_stale = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/v-bound".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r3-p1-08-retagged".to_string(),
                expected_state_version: snap_before_retag.state_version,
                expected_target_oid: Some(commit_a.clone()),
            },
        )
        .await
        .expect_err("retagged ref with stale expectedTargetOid must return StaleState");
        assert_eq!(err_stale.code, AppErrorCode::StaleState);

        // 5. 恢复指向 commit_a 并在 Trace2 创建后关闭会话 -> 必须由 acquire_wave3a_spawn_permit 拦截
        fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-bound", &commit_a]);
        let snap_latest = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snap");
        let mgr_for_close = Arc::clone(&state.repo_manager);
        let repo_id_for_close = repo_id.clone();
        let err_closed = checkout_ref_with_before_spawn_hook(
            &handle,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/v-bound".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r3-p1-16-co-closed".to_string(),
                expected_state_version: snap_latest.state_version,
                expected_target_oid: Some(commit_a.clone()),
            },
            None,
            Box::new(move || {
                let _ = mgr_for_close.close_repo_session(&repo_id_for_close);
            }),
        )
        .await
        .expect_err("checkout_ref under closed session before spawn must be rejected");
        assert_eq!(err_closed.code, AppErrorCode::StaleState);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]),
            commit_b
        );

        // 6. 重新打开后携带正确解引用目标 OID 检出标签成功进入 Detached HEAD
        let snap_reopen = state
            .open_repo(&fx.work_repo)
            .await
            .expect("reopen work_repo");
        let ok_co = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: snap_reopen.repo_id.clone(),
                target_ref: "refs/tags/v-bound".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r3-p1-08-ok".to_string(),
                expected_state_version: snap_reopen.state_version,
                expected_target_oid: Some(commit_a.clone()),
            },
        )
        .await
        .expect("checkout tag with exact confirmed expectedTargetOid must succeed");
        assert_eq!(ok_co.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(ok_co.snapshot.head_oid.as_deref(), Some(commit_a.as_str()));

        let _ = state.close_repo(&snap_reopen.repo_id).await;
    });
}

/// W4A-R1-P1-10：
/// 1) `!` + `[remote failure]`（`REF_STATUS_EXPECTING_REPORT`）必须映射为 `Unknown` 并触发远端核实，而非误判为明确 `Rejected`；
/// 2) 正常部分成功 + 部分拒绝必须重新查询实际推送端点并附带观测远端 OID 与禁止自动重试；
/// 3) 远端已接受写入后普通断线（非零退出且无 porcelain 回执）必须统一走已确认端点只读对账；
/// 4) 进程退出未确认且远端探针失败时，错误文案严禁谎称“已完成对账”。
#[test]
fn r3_p1_10_plain_disconnect_remote_failure_partial_reject_and_failed_probe_reconcile() {
    // 1. 单元验证：! + [remote failure] -> Unknown；明确 [rejected] -> Rejected + needs_remote_verification=true
    let sample_oid = "1".repeat(40);
    let rf_line = format!(
        "To file:///tmp/bare.git\n!\t{sample_oid}^{{commit}}:refs/tags/v1\t[remote failure]\nDone\n"
    );
    let mut p_rf = TagPorcelainStreamParser::with_max_records(16);
    p_rf.push_bytes(rf_line.as_bytes());
    let sum_rf = p_rf.finish();
    let mut expected_one = BTreeMap::new();
    expected_one.insert(
        "refs/tags/v1".to_string(),
        ("v1".to_string(), sample_oid.clone(), "commit".to_string()),
    );
    let rec_rf = reconcile_tag_push_porcelain(&sum_rf, &expected_one, false, false);
    assert!(!rec_rf.all_succeeded);
    assert!(rec_rf.has_unknown);
    assert!(!rec_rf.has_rejected);
    assert!(rec_rf.needs_remote_verification);
    assert_eq!(rec_rf.ref_results[0].status, TagPushRefStatus::Unknown);

    let mut p_del_rf = TagPorcelainStreamParser::with_max_records(16);
    p_del_rf.push_bytes(
        b"To file:///tmp/bare.git\n!\t:refs/tags/v1\t[remote failure]\nDone\n",
    );
    let del_rf = evaluate_tag_delete_remote_porcelain(
        &p_del_rf.finish(),
        "v1",
        "refs/tags/v1",
        false,
        false,
    );
    assert!(
        matches!(del_rf, TagDeleteRemotePorcelainVerdict::Unknown { .. }),
        "! [remote failure] on delete must map to Unknown, not Rejected"
    );

    let rej_line = format!(
        "To file:///tmp/bare.git\n!\t{sample_oid}^{{commit}}:refs/tags/v1\t[rejected] (already exists)\nDone\n"
    );
    let mut p_rej = TagPorcelainStreamParser::with_max_records(16);
    p_rej.push_bytes(rej_line.as_bytes());
    let rec_rej = reconcile_tag_push_porcelain(&p_rej.finish(), &expected_one, false, false);
    assert!(rec_rej.has_rejected);
    assert!(!rec_rej.has_unknown);
    assert!(
        rec_rej.needs_remote_verification,
        "explicit partial/full rejection must still trigger locked-endpoint remote verification"
    );

    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-10-reconcile");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-conflict", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-conflict"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-conflict", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-fresh", &commit_b]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        // 2. 正常部分成功 + 部分拒绝：必须对实际推送端点只读复查，并在被拒条目与诊断中保留远端实测 OID 及禁止自动重试
        let partial = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![
                    TagPushExpectedRef {
                        tag_name: "v-conflict".to_string(),
                        object_oid: commit_b.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-fresh".to_string(),
                        object_oid: commit_b.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p1-10-partial-reject".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect("partial success + partial reject returns structured response");
        assert!(!partial.all_succeeded);
        assert!(partial.has_rejected);
        let rej_item = partial
            .ref_results
            .iter()
            .find(|r| r.tag_name == "v-conflict")
            .expect("v-conflict result");
        assert_eq!(rej_item.status, TagPushRefStatus::Rejected);
        let rej_reason = rej_item.reason.as_deref().unwrap_or("");
        assert!(
            rej_reason.contains(&commit_a[..12]),
            "rejected tag reason must include remote observed OID from locked push endpoint, got: {rej_reason}"
        );
        assert!(
            rej_reason.contains("禁止自动重试"),
            "rejected tag reason must include no-auto-retry notice, got: {rej_reason}"
        );

        // 3. 进程退出未确认 + 远端探针失败：文案绝不可谎称已完成对账
        fx.git_ok_in(&fx.work_repo, &["tag", "v-unconf-probe-fail", &commit_b]);
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap1");
        let err_probe_fail = tag_push_for_session_with_hooks(
            &handle,
            &session,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-unconf-probe-fail".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-unconf-probe-fail".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p1-10-unconf-probe-fail".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                termination_fault: Some(SyncExecTerminationFault::ExitUnconfirmed(
                    "simulated unconfirmed exit".to_string(),
                )),
                inject_reconcile_probe_error: Some("simulated probe timeout".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect_err("unconfirmed exit + failed probe must return error");
        let pf_details = err_probe_fail.details.as_ref().expect("pf details");
        assert_eq!(pf_details["remoteProbeSucceeded"], serde_json::json!(false));
        assert_eq!(pf_details["autoRetryAllowed"], serde_json::json!(false));
        assert!(
            !err_probe_fail.message.contains("并已完成已确认端点的只读远端对账"),
            "must NOT falsely claim reconciliation succeeded when remote probe failed: {}",
            err_probe_fail.message
        );
        assert!(
            err_probe_fail.message.contains("只读远端对账失败"),
            "message must honestly state remote probe failure: {}",
            err_probe_fail.message
        );

        // 4. 远端已接受写入后普通断线（git push 非零退出且无任何 porcelain 输出）：
        //    先写入 bare_a 模拟远端已接受写入，再通过一次性 receivepack 包装脚本放行批次前 `--dry-run` 预检、
        //    仅在正式 `git push` 启动后模拟无回执非零退出，验证统一走只读 ls-remote 对账并如实返回观测到的远端 OID 与 autoRetryAllowed=false
        fx.git_ok_in(&fx.work_repo, &["tag", "v-disconnect", &commit_b]);
        fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-disconnect"]);
        let dry_run_marker = fx.root.path().join("r3-disconnect-dryrun-passed.marker");
        let disconnect_receivepack = fx.root.path().join("r3-disconnect-after-dryrun.sh");
        fs::write(
            &disconnect_receivepack,
            format!(
                "#!/bin/sh\nif [ ! -f \"{}\" ]; then\n  echo passed > \"{}\"\n  exec git receive-pack \"$@\"\nfi\necho \"fatal: simulated remote disconnect after push start\" >&2\nexit 128\n",
                dry_run_marker.display(),
                dry_run_marker.display()
            ),
        )
        .expect("write disconnect receivepack wrapper");
        crate::platform::set_executable_permissions(&disconnect_receivepack)
            .expect("chmod disconnect receivepack wrapper");
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "remote.origin.receivepack",
                &disconnect_receivepack.to_string_lossy(),
            ],
        );
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap2");
        let err_disc = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-disconnect".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-disconnect".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p1-10-plain-disconnect".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("plain disconnect without porcelain must return reconciled error");
        assert!(!err_disc.retryable);
        let disc_details = err_disc.details.as_ref().expect("disconnect details");
        assert_eq!(disc_details["remoteWritePossible"], serde_json::json!(true));
        assert_eq!(disc_details["autoRetryAllowed"], serde_json::json!(false));
        assert_eq!(disc_details["remoteProbeSucceeded"], serde_json::json!(true));
        let disc_targets = disc_details["reconciledRemoteTargets"]
            .as_array()
            .expect("reconciledRemoteTargets");
        assert!(
            disc_targets.iter().any(|t| {
                t["remoteRef"] == "refs/tags/v-disconnect"
                    && t["observedRemoteOid"] == serde_json::json!(commit_b)
                    && t["outcomeStatus"] == "observed_present_matching_expected_oid"
            }),
            "plain disconnect must reconcile actual remote OID on locked push endpoint: {disc_targets:?}"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-14：嵌套附注标签（`A -> B -> C`）在 `repo_list_tags` 与 `repo_list_refs` 中必须一致返回最终目标提交 `C`；
/// 深度解引用失败时两个接口均明确报错，绝不将中间标签对象 `B` 当作最终目标回退。
#[test]
fn r3_p1_14_nested_annotated_tags_consistent_between_list_tags_and_list_refs() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-14-nested-tags");
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    // 构造四层嵌套附注标签：v-l4 -> v-l3 -> v-l2 -> v-l1 -> commit_a
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-l1", "-m", "inner tag", &commit_a],
    );
    let l1_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-l1"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-l2", "-m", "middle tag", &l1_oid],
    );
    let l2_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-l2"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-l3", "-m", "outer tag", &l2_oid],
    );
    let l3_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-l3"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-l4", "-m", "topmost tag", &l3_oid],
    );
    let l4_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-l4"]);
    assert_ne!(l4_oid, l3_oid);
    assert_ne!(l3_oid, l2_oid);
    assert_ne!(l2_oid, l1_oid);
    assert_ne!(l1_oid, commit_a);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 正常四层嵌套标签：repo_list_tags 与 repo_list_refs 均返回最终提交 commit_a
        let tags_resp = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect("list tags");
        let refs_resp = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list refs");

        for tag_name in ["v-l1", "v-l2", "v-l3", "v-l4"] {
            let from_tags = tags_resp
                .tags
                .iter()
                .find(|t| t.name == tag_name)
                .expect("tag in repo_list_tags");
            let from_refs = refs_resp
                .tags
                .iter()
                .find(|t| t.short_name == tag_name)
                .expect("tag in repo_list_refs");
            assert_eq!(
                from_tags.target_oid, commit_a,
                "repo_list_tags must peel nested tag '{tag_name}' all the way to commit_a"
            );
            assert_eq!(
                from_refs.target_oid, commit_a,
                "repo_list_refs must peel nested tag '{tag_name}' all the way to commit_a (not intermediate tag)"
            );
        }

        // 2. 仅保留 v-l4（v-l4 -> v-l3 -> v-l2 -> 缺失 v-l1）：
        //    端到端 repo_list_tags 与 repo_list_refs 均必须明确失败（绝不把中间标签对象 l3_oid/l2_oid 当作最终目标）；
        //    同时直接验证共用冻结解引用函数 `resolve_frozen_tag_final_target`（模拟 Git 2.40 单层 for-each-ref 输出中间 tag）
        //    必须返回 `reason == "tag_peel_target_unavailable"` 而绝不回退为 l3_oid！
        let l1_obj_path = fx
            .work_repo
            .join(".git")
            .join("objects")
            .join(&l1_oid[..2])
            .join(&l1_oid[2..]);
        fx.git_ok_in(&fx.work_repo, &["update-ref", "-d", "refs/tags/v-l1"]);
        fx.git_ok_in(&fx.work_repo, &["update-ref", "-d", "refs/tags/v-l2"]);
        fx.git_ok_in(&fx.work_repo, &["update-ref", "-d", "refs/tags/v-l3"]);
        fs::remove_file(&l1_obj_path).expect("remove loose intermediate tag object v-l1");

        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let runner = ProcessRunner::new(handle.env_state().clone())
            .with_extra_envs(handle.git_env_overrides());
        let (_paths, binding) = reader::verify_live_handle_paths_and_binding(&handle)
            .await
            .expect("binding");
        let err_direct_peel = reader::resolve_frozen_tag_final_target(
            &runner,
            &binding,
            "v-l4",
            &l4_oid,
            &l3_oid,
            "tag",
        )
        .await
        .expect_err("deep peel failure must never fall back to intermediate tag object B");
        assert_eq!(err_direct_peel.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            err_direct_peel
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("tag_peel_target_unavailable")
        );

        let err_tags = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect_err("repo_list_tags must fail when deep peel target is unavailable");
        assert_eq!(err_tags.code, AppErrorCode::GitCliFailed);

        let err_refs = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect_err("repo_list_refs must fail when deep peel target is unavailable");
        assert_eq!(err_refs.code, AppErrorCode::GitCliFailed);

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R2-P1-02：当仓库同时存在 `origin` 与 `origin/tags`（或两远端 fetch 目标重叠）时，
/// 对 `origin` 执行标签推送或远端删除可能经 `update_one_tracking_ref()` 改写/删除另一远端的本地追踪引用，必须明确拒绝。
#[test]
fn r3_r2_p1_02_tag_sync_blocks_overlapping_other_remote_tracking_namespace() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-r2-p1-02-overlap");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    // 直接通过 git config --local 写入历史/手工配置的共存远端 `origin/tags`（复现命名空间前缀重叠场景）
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "remote.origin/tags.url", &bare_b_url],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "remote.origin/tags.fetch",
            "+refs/heads/*:refs/remotes/origin/tags/*",
        ],
    );
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin/tags", "main"]);

    // 先将标签推送到 origin，再在本地写入属于远端 `origin/tags` 的追踪引用并配置重叠 fetch 映射，
    // 防止准备阶段的原生 `git push` 提前覆写 `refs/remotes/origin/tags/v-shared`（恰恰印证 W4A-R2-P1-02 风险）
    fx.git_ok_in(&fx.work_repo, &["tag", "v-shared", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-shared"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["update-ref", "refs/remotes/origin/tags/v-shared", &commit_b],
    );
    // origin 配置了映射到 `refs/remotes/origin/tags/*` 的标签 fetch，恰好撞入远端 `origin/tags` 的追踪空间！
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/tags/*:refs/remotes/origin/tags/*",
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

        // 1. 删除 origin 上的 v-shared 必须被拒绝，且 origin/tags 的本地追踪引用纹丝不动
        let err_del = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-shared".to_string(),
                expected_remote_object_oid: commit_a.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-02-del-overlap".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("tag delete overlapping another remote namespace must be rejected");
        assert_eq!(err_del.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_del
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("overlapping_remote_tracking_namespace")
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["rev-parse", "refs/remotes/origin/tags/v-shared"]
            ),
            commit_b,
            "other remote's tracking ref must remain untouched"
        );

        // 2. 推送到 origin 同样必须被拒绝
        let snap_before_push = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before push overlap check");
        let err_push = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-shared".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-shared".to_string(),
                    object_oid: commit_a.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-02-push-overlap".to_string(),
                expected_state_version: snap_before_push.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("tag push overlapping another remote namespace must be rejected");
        assert_eq!(err_push.code, AppErrorCode::InvalidInput);

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R2-P1-03：Git 2.40–2.45 不具备空 `pushurl=` 重置语义；
/// 单一显式 `pushurl` 在 Git 2.40–2.45 策略下必须走兼容单端点锁定路径并正常完成推送与远端删除，同时保留多地址拒绝与写前篡改保护。
#[test]
fn r3_r2_p1_03_git_240_245_single_explicit_pushurl_compatible_lock_and_e2e() {
    // 1. 单元测试策略选择与覆盖参数：Git 2.40 / 2.45 显式单 pushurl 不得注入空 pushurl=
    assert_eq!(
        select_push_url_lock_strategy(Some((2, 40)), true),
        PushUrlLockStrategy::ReuseVerifiedExisting
    );
    assert_eq!(
        select_push_url_lock_strategy(Some((2, 45)), true),
        PushUrlLockStrategy::ReuseVerifiedExisting
    );
    assert_eq!(
        select_push_url_lock_strategy(Some((2, 46)), true),
        PushUrlLockStrategy::ClearAndInject
    );
    assert_eq!(
        select_push_url_lock_strategy(Some((2, 40)), false),
        PushUrlLockStrategy::InjectExplicit
    );

    let ov_245 = build_force_push_config_overrides_with_strategy(
        "origin",
        "file:///tmp/push-only.git",
        PushUrlLockStrategy::ReuseVerifiedExisting,
    );
    assert!(
        !ov_245
            .cli_config_args
            .iter()
            .any(|a| a.to_string_lossy().contains("remote.origin.pushurl=")),
        "Git 2.40–2.45 compatible strategy must NOT inject empty pushurl= reset arg"
    );

    // 2. 双 bare 端到端集成：origin fetch=bare_a、唯一显式 pushurl=bare_b，模拟 Git 2.45 完成推送与删除
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-r2-p1-03-git245");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &["remote", "set-url", "--push", "origin", &bare_b_url],
    );
    fx.git_ok_in(&fx.work_repo, &["tag", "v-245", &commit_a]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        // 2a. Git 2.45 模拟下推送标签到唯一显式 pushurl (bare_b) 成功，fetch 目标 bare_a 不受影响
        let push_resp = tag_push_for_session_with_hooks(
            &handle,
            &session,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_b_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-245".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-245".to_string(),
                    object_oid: commit_a.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-03-push-245".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                simulated_git_version: Some((2, 45)),
                ..Default::default()
            },
        )
        .await
        .expect("single explicit pushurl must succeed under Git 2.45 strategy");
        assert!(push_resp.all_succeeded);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_b, &["rev-parse", "refs/tags/v-245"]),
            commit_a
        );
        assert!(
            !fx.git_readonly_in(&fx.bare_a, &["rev-parse", "--verify", "refs/tags/v-245"])
                .status
                .success(),
            "fetch-only bare_a must stay untouched"
        );

        // 2b. 写前并发篡改 pushurl 仍被 config_lock 在 pre-spawn 拦截返回 StaleState
        let work_for_tamper = fx.work_repo.clone();
        let tamper_envs = fx.isolated_git_envs();
        let tamper_env_state = fx.env_state.clone();
        let bare_a_tamper = bare_a_url.clone();
        let stale_tamper = tag_delete_remote_for_session_with_hooks(
            &handle,
            &session,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_b_url.clone(),
                tag_name: "v-245".to_string(),
                expected_remote_object_oid: commit_a.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-03-tamper-245".to_string(),
                expected_state_version: push_resp.snapshot.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                simulated_git_version: Some((2, 45)),
                after_remote_verify_before_push: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &tamper_env_state,
                        &work_for_tamper,
                        &["config", "--local", "remote.origin.pushurl", &bare_a_tamper],
                        &tamper_envs,
                    )
                    .output()
                    .expect("tamper pushurl");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("concurrent pushurl tamper under Git 2.45 strategy must return StaleState");
        assert_eq!(stale_tamper.code, AppErrorCode::StaleState);
        // 恢复原唯一 pushurl 并执行 Git 2.45 远端删除成功
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "remote.origin.pushurl", &bare_b_url],
        );
        let snap_after_restore = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh after restore");
        let del_resp = tag_delete_remote_for_session_with_hooks(
            &handle,
            &session,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_b_url.clone(),
                tag_name: "v-245".to_string(),
                expected_remote_object_oid: commit_a.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-03-del-245".to_string(),
                expected_state_version: snap_after_restore.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                simulated_git_version: Some((2, 45)),
                ..Default::default()
            },
        )
        .await
        .expect("tag delete remote under Git 2.45 strategy must succeed");
        assert!(del_resp.deleted);
        assert!(
            !fx.git_readonly_in(&fx.bare_b, &["rev-parse", "--verify", "refs/tags/v-245"])
                .status
                .success(),
            "v-245 must be deleted from bare_b"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R2-P1-04：Windows 32,767 字符命令行预算分批推送与批次间取消对账（绝不退回通配符推送）。
#[test]
fn r3_r2_p1_04_batched_all_tags_push_under_windows_cmdline_budget_and_mid_batch_cancel() {
    // 1. 单元验证：500 个 SHA-1 标签 `v0000..v0499`（仅参数即 > 32,767 字符）确定性切分且每批严格低于 32,767 上限
    let oid = "a".repeat(40);
    let specs_500: Vec<String> = (0..500)
        .map(|i| format!("{oid}^{{commit}}:refs/tags/v{i:04}"))
        .collect();
    let raw_joined_len: usize = specs_500.iter().map(|s| s.len() + 1).sum();
    assert!(
        raw_joined_len > WINDOWS_CREATE_PROCESS_MAX_CHARS,
        "500 SHA-1 frozen refspecs must exceed 32,767 chars when unbatched (got {raw_joined_len})"
    );
    let fixed_base = estimate_git_command_base_utf16_len(&[
        OsString::from("-c"),
        OsString::from("push.followTags=false"),
        OsString::from("push"),
        OsString::from("--porcelain"),
        OsString::from("--"),
        OsString::from("origin"),
    ]);
    let batches = partition_strings_by_command_line_budget(
        &specs_500,
        fixed_base,
        SAFE_GIT_COMMAND_LINE_BUDGET_UTF16,
    )
    .expect("partition 500 frozen refspecs");
    assert!(
        batches.len() >= 2,
        "500 frozen refspecs must split into at least 2 batches"
    );
    let mut flattened = Vec::with_capacity(500);
    for batch in &batches {
        let batch_utf16: usize = fixed_base
            + batch
                .iter()
                .map(|s| estimate_command_arg_utf16_len(s))
                .sum::<usize>();
        assert!(
            batch_utf16 < WINDOWS_CREATE_PROCESS_MAX_CHARS,
            "every batch must stay strictly below Windows 32,767 CreateProcessW limit (got {batch_utf16})"
        );
        flattened.extend(batch.iter().cloned());
    }
    assert_eq!(
        flattened, specs_500,
        "batched refspecs must preserve exact confirmed set and order with zero wildcards"
    );

    // 2. 双 bare 真实分批集成 + 批次间取消对账
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-r2-p1-04-batch");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "mirror2", &bare_b_url]);
    let mut expected_12 = Vec::new();
    for i in 0..12 {
        let name = format!("v-batch-{i:02}");
        fx.git_ok_in(&fx.work_repo, &["tag", &name, &commit_b]);
        expected_12.push(TagPushExpectedRef {
            tag_name: name,
            object_oid: commit_b.clone(),
        });
    }

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        // 2a. 强制小预算（每批约 3~4 个标签，至少 3 批）全量推送 12 个标签到 origin -> 全部成功且逐 ref 完整汇报
        let tight_budget = 1_700;
        let all_resp = tag_push_for_session_with_hooks(
            &handle,
            &session,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: expected_12.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-04-all-batched".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                command_line_budget_override: Some(tight_budget),
                ..Default::default()
            },
        )
        .await
        .expect("batched Push All tags must succeed");
        assert!(all_resp.all_succeeded);
        assert_eq!(all_resp.ref_results.len(), 12);
        for i in 0..12 {
            let tag_ref = format!("refs/tags/v-batch-{i:02}");
            assert_eq!(
                fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", &tag_ref]),
                commit_b
            );
        }

        // 2b. 向 mirror2 推送 12 个标签，在第 1 批完成后、第 2 批启动前取消 ->
        //     必须保留第 1 批 partialRefResults、只读对账已推送目标并标注其余目标 not_started，禁止自动重试
        let cancel_mid = CancellationToken::new();
        let cancel_mid_hook = cancel_mid.clone();
        let mid_err = tag_push_for_session_with_hooks(
            &handle,
            &session,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "mirror2".to_string(),
                expected_push_url: bare_b_url.clone(),
                mode: TagPushMode::All,
                expected_tags: expected_12,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-r2-p1-04-mid-cancel".to_string(),
                expected_state_version: all_resp.snapshot.state_version,
            },
            |_| {},
            &[],
            Some(&cancel_mid),
            TagRemoteSyncTestHooks {
                command_line_budget_override: Some(tight_budget),
                after_first_batch_before_second: Some(Box::new(move || {
                    cancel_mid_hook.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("mid-batch cancel must return Cancelled with prior-batch reconciliation");
        assert_eq!(mid_err.code, AppErrorCode::Cancelled);
        assert!(!mid_err.retryable);
        let d = mid_err.details.as_ref().expect("mid-batch cancel details");
        assert_eq!(d["remoteWritePossible"], serde_json::json!(true));
        assert_eq!(d["autoRetryAllowed"], serde_json::json!(false));
        assert_eq!(d["remoteProbeSucceeded"], serde_json::json!(true));
        let partial_refs = d["partialRefResults"]
            .as_array()
            .expect("partialRefResults from batch 1");
        assert!(
            !partial_refs.is_empty() && partial_refs.len() < 12,
            "batch 1 results must be preserved while later batches did not start (got {})",
            partial_refs.len()
        );
        let recon = d["reconciledRemoteTargets"]
            .as_array()
            .expect("reconciledRemoteTargets");
        assert_eq!(recon.len(), 12);
        assert!(recon
            .iter()
            .any(|t| t["outcomeStatus"] == "observed_present_matching_expected_oid"));
        assert!(recon.iter().any(|t| t["outcomeStatus"] == "not_started"));

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R2-P1-05：独立只读准备命令 `repo_prepare_tag_delete_remote` 端到端闭环回归：
/// 覆盖三大普通工作流（远端独有、本地/远端同名异对象、本地重打后删远端原对象）、多 pushurl 拒绝、
/// 含凭据地址拒绝与脱敏、不存在标签、预取消，以及 `repo_list_tags` 保持 100% 离线零网络阻塞。
#[test]
fn r3_r2_p1_05_prepare_tag_delete_remote_end_to_end_all_three_workflows_and_offline_list() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-r2-p1-05-prep");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    // origin: fetch = bare_a, 唯一显式 pushurl = bare_b（验证 prepare 严格走实际推送端点 bare_b 而非 fetch 端点 bare_a！）
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &["remote", "set-url", "--push", "origin", &bare_b_url],
    );

    // 工作流 1：远端存在附注标签 v-remote-only，本地已删除
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-remote-only", "-m", "annot on remote", &commit_a],
    );
    let remote_only_annot_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-remote-only"]);
    fx.git_ok_in(
        &fx.work_repo,
        &["push", "origin", "refs/tags/v-remote-only"],
    );
    fx.git_ok_in(&fx.work_repo, &["tag", "-d", "v-remote-only"]);

    // 工作流 2：本地与远端存在同名不同对象的标签 v-diverged（远端 commit_a，本地 commit_b）
    fx.git_ok_in(&fx.work_repo, &["tag", "v-diverged", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-diverged"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-diverged", &commit_b]);

    // 工作流 3：本地已重新打标签 v-retagged，需要删除远端原对象（远端原为附注标签 -> commit_a，本地重打为轻量 -> commit_b）
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-retagged", "-m", "old remote annot", &commit_a],
    );
    let old_retagged_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-retagged"]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-retagged"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-retagged", &commit_b]);

    // 再加一个指向不可达地址的远端 unreachable，用于验证 repo_list_tags 保持纯本地离线零网络阻塞
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "remote",
            "add",
            "unreachable",
            "file:///nonexistent-turret-offline-check.git",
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

        // 验证 repo_list_tags 纯本地离线（不含已删除本地的 v-remote-only，也不受 unreachable 远端影响）
        let offline_tags = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect("repo_list_tags must stay 100% offline");
        assert!(!offline_tags.tags.iter().any(|t| t.name == "v-remote-only"));

        // --- 工作流 1：prepare -> confirm -> delete（远端独有附注标签） ---
        let prep1 = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-remote-only".to_string(),
                operation_id: "op-r3-p1-05-prep-1".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect("prepare remote-only tag must succeed");
        assert!(prep1.exists_on_remote);
        assert_eq!(prep1.push_url, bare_b_url);
        assert_eq!(prep1.display_push_url, bare_b_url);
        assert_eq!(prep1.remote_ref, "refs/tags/v-remote-only");
        assert_eq!(
            prep1.remote_object_oid.as_deref(),
            Some(remote_only_annot_oid.as_str())
        );
        assert_eq!(prep1.peeled_target_oid.as_deref(), Some(commit_a.as_str()));
        assert_eq!(prep1.target_type.as_deref(), Some("commit"));
        assert_eq!(prep1.config_fingerprint.len(), 64);

        let del1 = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: prep1.remote_name.clone(),
                expected_push_url: prep1.push_url.clone(),
                tag_name: prep1.tag_name.clone(),
                expected_remote_object_oid: prep1.remote_object_oid.clone().expect("remote oid"),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p1-05-del-1".to_string(),
                expected_state_version: prep1.state_version,
            },
            |_| {},
        )
        .await
        .expect("delete remote-only tag fed by prepare response must succeed");
        assert!(del1.deleted);
        assert!(
            !fx.git_readonly_in(
                &fx.bare_b,
                &["rev-parse", "--verify", "refs/tags/v-remote-only"]
            )
            .status
            .success()
        );

        // --- 工作流 2：本地与远端同名异对象 -> prepare 返回远端 commit_a -> 仅删远端保留本地 commit_b ---
        let prep2 = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-diverged".to_string(),
                operation_id: "op-r3-p1-05-prep-2".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect("prepare diverged tag must succeed");
        assert!(prep2.exists_on_remote);
        assert_eq!(prep2.remote_object_oid.as_deref(), Some(commit_a.as_str()));
        let del2 = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: prep2.remote_name.clone(),
                expected_push_url: prep2.push_url.clone(),
                tag_name: prep2.tag_name.clone(),
                expected_remote_object_oid: prep2.remote_object_oid.clone().expect("remote oid"),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p1-05-del-2".to_string(),
                expected_state_version: prep2.state_version,
            },
            |_| {},
        )
        .await
        .expect("delete diverged remote tag must succeed");
        assert!(del2.deleted);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-diverged"]),
            commit_b,
            "local diverged tag must remain untouched"
        );

        // --- 工作流 3：本地已重打标签 -> prepare 返回远端原附注 OID -> 删远端原对象保留本地新标签 ---
        let prep3 = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-retagged".to_string(),
                operation_id: "op-r3-p1-05-prep-3".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect("prepare retagged remote tag must succeed");
        assert!(prep3.exists_on_remote);
        assert_eq!(
            prep3.remote_object_oid.as_deref(),
            Some(old_retagged_oid.as_str())
        );
        let del3 = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: prep3.remote_name.clone(),
                expected_push_url: prep3.push_url.clone(),
                tag_name: prep3.tag_name.clone(),
                expected_remote_object_oid: prep3.remote_object_oid.clone().expect("remote oid"),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p1-05-del-3".to_string(),
                expected_state_version: prep3.state_version,
            },
            |_| {},
        )
        .await
        .expect("delete old remote object of retagged tag must succeed");
        assert!(del3.deleted);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-retagged"]),
            commit_b
        );

        // --- 边界 1：远端不存在该标签 -> existsOnRemote=false, remoteObjectOid=None ---
        let prep_missing = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-does-not-exist".to_string(),
                operation_id: "op-r3-p1-05-prep-missing".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect("prepare missing remote tag must succeed with existsOnRemote=false");
        assert!(!prep_missing.exists_on_remote);
        assert!(prep_missing.remote_object_oid.is_none());
        assert!(prep_missing.peeled_target_oid.is_none());
        assert!(prep_missing.target_type.is_none());

        // --- 边界 2：多 pushurl 远端必须被明确拒绝 ---
        fx.git_ok_in(&fx.work_repo, &["remote", "add", "multi", &bare_a_url]);
        fx.git_ok_in(
            &fx.work_repo,
            &["remote", "set-url", "--add", "--push", "multi", &bare_a_url],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &["remote", "set-url", "--add", "--push", "multi", &bare_b_url],
        );
        let err_multi = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "multi".to_string(),
                tag_name: "v-any".to_string(),
                operation_id: "op-r3-p1-05-prep-multi".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect_err("multi-pushurl remote must be rejected by prepare");
        assert_eq!(err_multi.code, AppErrorCode::InvalidInput);

        // --- 边界 3：含嵌入明文凭据的推送地址必须被拒绝且报错脱敏 ---
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "remote",
                "add",
                "credremote",
                "https://alice:SUPER_SECRET_PREP_99@example.invalid/org/repo.git",
            ],
        );
        let err_cred = commands::repo_prepare_tag_delete_remote_in_state(
            &state,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "credremote".to_string(),
                tag_name: "v-any".to_string(),
                operation_id: "op-r3-p1-05-prep-cred".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
        )
        .await
        .expect_err("embedded credential URL must be rejected by prepare");
        assert_eq!(err_cred.code, AppErrorCode::InvalidInput);
        let err_json = serde_json::to_string(&err_cred).expect("serialize err_cred");
        assert!(
            !err_json.contains("SUPER_SECRET_PREP_99"),
            "prepare error must redact embedded credentials: {err_json}"
        );

        // --- 边界 4：支持取消令牌预取消 ---
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();
        let pre_cancel = CancellationToken::new();
        pre_cancel.cancel();
        let err_cancel = prepare_tag_delete_remote_for_session_with_env(
            &handle,
            &session,
            PrepareTagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                tag_name: "v-diverged".to_string(),
                operation_id: "op-r3-p1-05-prep-cancel".to_string(),
                auth_mode: SyncAuthMode::NonInteractive,
            },
            &[],
            Some(&pre_cancel),
        )
        .await
        .expect_err("pre-cancelled prepare must return Cancelled");
        assert_eq!(err_cancel.code, AppErrorCode::Cancelled);

        let _ = state.close_repo(&repo_id).await;
    });
}
