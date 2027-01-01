//! M1.2 Wave 4A 第 2 轮（Tags）精准回归测试：
//! 覆盖 `W4A-R1-P0-02`、`W4A-R1-P0-03`、`W4A-R1-P1-07`（TagCreate 刷新失败）、`W4A-R1-P1-08`、
//! `W4A-R1-P1-09`、`W4A-R1-P1-10`、`W4A-R1-P1-11`、`W4A-R1-P1-12`、`W4A-R1-P1-13`、
//! `W4A-R1-P1-14` 与 `W4A-R1-P1-16`（Tags 本地写与 stdin pre-spawn 守卫）。

use super::*;
use std::collections::BTreeMap;

#[test]
fn r2_p0_02_remote_tag_delete_protects_local_tag_under_tag_fetch_refspec() {
    // 直接验证 refspec 映射辅助能识别 `+refs/tags/*:refs/tags/*` 对本地标签的回写目标
    assert_eq!(
        map_fetch_refspec_to_local_tracking_ref_for_tag(
            "+refs/tags/*:refs/tags/*",
            "refs/tags/v-guard"
        )
        .expect("map tag fetch refspec"),
        Some("refs/tags/v-guard".to_string())
    );
    assert_eq!(
        map_fetch_refspec_to_local_tracking_ref_for_tag(
            "+refs/heads/*:refs/remotes/origin/*",
            "refs/tags/v-guard"
        )
        .expect("map standard heads fetch refspec"),
        None
    );

    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p0-02-tag-del");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "mirror2", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["push", "mirror2", "main"]);

    // 创建附注标签 `v-guard`（指向 commit_a）与同名本地分支 `refs/heads/v-guard`（指向 commit_b），并推到两个 bare 远端
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-guard", "-m", "guard tag", &commit_a],
    );
    fx.git_ok_in(&fx.work_repo, &["branch", "v-guard", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-guard"]);
    fx.git_ok_in(&fx.work_repo, &["push", "mirror2", "refs/tags/v-guard"]);
    let tag_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-guard"]);

    // 注入危险 fetch refspec：Git 在删除远端标签后会通过 update_one_tracking_ref() 同步删除本地 refs/tags/v-guard！
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/tags/*:refs/tags/*",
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

        // 1. 远端删除必须被拒绝，且本地标签、同名分支、origin 与 mirror2 全都纹丝不动
        let del_err = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-guard".to_string(),
                expected_remote_object_oid: tag_oid.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-02-del-blocked".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("remote tag delete under +refs/tags/*:refs/tags/* must be rejected");
        assert_eq!(del_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-guard"]),
            tag_oid
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/heads/v-guard"]),
            commit_b
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-guard"]),
            tag_oid
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_b, &["rev-parse", "refs/tags/v-guard"]),
            tag_oid
        );

        // 2. 同等危险 fetch refspec 下推送标签也必须拒绝
        let snap_before_push = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before push blocked");
        let push_err = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-guard".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-guard".to_string(),
                    object_oid: tag_oid.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-02-push-blocked".to_string(),
                expected_state_version: snap_before_push.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("tag push under +refs/tags/*:refs/tags/* must be rejected");
        assert_eq!(push_err.code, AppErrorCode::InvalidInput);

        // 3. 恢复安全 fetch refspec 后执行远端删除：origin 删除成功，且本地标签 OID、同名分支 OID 与 mirror2 OID 完全一致
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot");
        let del_ok = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-guard".to_string(),
                expected_remote_object_oid: tag_oid.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-02-del-safe".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect("remote tag delete with safe fetch refspec must succeed");
        assert!(del_ok.deleted);
        assert!(!fx
            .git_readonly_in(&fx.bare_a, &["rev-parse", "refs/tags/v-guard"])
            .status
            .success());
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-guard"]),
            tag_oid
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/heads/v-guard"]),
            commit_b
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_b, &["rev-parse", "refs/tags/v-guard"]),
            tag_oid
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p0_03_remote_tag_delete_binds_endpoint_object_oid_and_rejects_multi_pushurl() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p0-03-bind");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-retag", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-retag"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-race", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-race"]);

    // 同事将远端 bare_a 的 v-retag 重新打到 commit_b
    fx.git_ok_in(&fx.bare_a, &["update-ref", "refs/tags/v-retag", &commit_b]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get repo handle");
        let session = handle.session_token();

        // 1. 远端对象已从 X 变为 Y（调用前）：带旧 OID X 删除必须返回 StaleState，远端 Y 完好
        let stale_pre = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-retag".to_string(),
                expected_remote_object_oid: commit_a.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-03-stale-pre".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("stale expectedRemoteObjectOid must fail pre-write");
        assert_eq!(stale_pre.code, AppErrorCode::StaleState);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-retag"]),
            commit_b
        );

        // 2. 写前 ls-remote 校验后、git push 启动前远端竞态改指向 Y：--force-with-lease 必须拦截返回 StaleState，远端 Y 完好
        let bare_a_for_hook = fx.bare_a.clone();
        let commit_b_for_hook = commit_b.clone();
        let env_for_hook = fx.env_state.clone();
        let envs_for_hook = fx.isolated_git_envs();
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 1");
        let stale_lease = tag_delete_remote_for_session_with_hooks(
            &handle,
            &session,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-race".to_string(),
                expected_remote_object_oid: commit_a.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-03-stale-lease".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                after_remote_verify_before_push: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env_for_hook,
                        &bare_a_for_hook,
                        &["update-ref", "refs/tags/v-race", &commit_b_for_hook],
                        &envs_for_hook,
                    )
                    .output()
                    .expect("race update bare_a v-race");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("raced remote tag update must be rejected by --force-with-lease");
        assert_eq!(stale_lease.code, AppErrorCode::StaleState);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-race"]),
            commit_b
        );

        // 3. 漂移的 expectedPushUrl 必须被拒绝
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 2");
        let drifted_url = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_b_url.clone(),
                tag_name: "v-retag".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-03-drifted-url".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("drifted expectedPushUrl must fail");
        assert_eq!(drifted_url.code, AppErrorCode::StaleState);

        // 4. 多 pushurl 远端必须直接拒绝，两个 bare 远端均不被删除
        fx.git_ok_in(&fx.work_repo, &["remote", "add", "mirror2", &bare_b_url]);
        fx.git_ok_in(&fx.work_repo, &["push", "mirror2", "main"]);
        fx.git_ok_in(
            &fx.bare_b,
            &["update-ref", "refs/tags/v-retag", &commit_b],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.pushurl",
                &bare_a_url,
            ],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.pushurl",
                &bare_b_url,
            ],
        );
        let snap3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 3");
        let multi_err = commands::repo_tag_delete_remote_with_sink_in_state(
            &state,
            TagDeleteRemoteRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                tag_name: "v-retag".to_string(),
                expected_remote_object_oid: commit_b.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-03-multi-pushurl".to_string(),
                expected_state_version: snap3.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("multi-pushurl remote tag delete must be rejected");
        assert_eq!(multi_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_a, &["rev-parse", "refs/tags/v-retag"]),
            commit_b
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_b, &["rev-parse", "refs/tags/v-retag"]),
            commit_b
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_08_tag_create_checkout_delete_push_bind_confirmed_snapshots() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-08-snap");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-planned", &commit_a]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 检出标签前外部改指 commit_b：携带旧 expectedTargetOid=commit_a 必须返回 StaleState
        fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-planned", &commit_b]);
        let chk_err = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/tags/v-planned".to_string(),
                expected_target_oid: Some(commit_a.clone()),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r2-p1-08-chk-stale".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect_err("checkout with drifted expectedTargetOid must fail");
        assert_eq!(chk_err.code, AppErrorCode::StaleState);

        // 2. 单推携带旧 OID=commit_a 必须返回 StaleState，远端零写入
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 1");
        let single_err = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-planned".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-planned".to_string(),
                    object_oid: commit_a.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-08-single-stale".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("single tag push with drifted OID must fail");
        assert_eq!(single_err.code, AppErrorCode::StaleState);
        assert!(fx
            .git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--tags", "origin"])
            .is_empty());

        // 3. Push All 确认集合仅含 v-planned，写前终端新增未计划发布的本地标签 v-unplanned -> 必须返回 StaleState 且绝不推送 v-unplanned
        fx.git_ok_in(&fx.work_repo, &["tag", "v-unplanned", &commit_a]);
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 2");
        let all_err = commands::repo_tag_push_with_sink_in_state(
            &state,
            TagPushRequest {
                repo_id: repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::All,
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-planned".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-08-all-unplanned".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("push all when local tag set expanded must fail with StaleState");
        assert_eq!(all_err.code, AppErrorCode::StaleState);
        assert!(fx
            .git_readonly_stdout_in(&fx.work_repo, &["ls-remote", "--tags", "origin"])
            .is_empty());

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_09_tag_porcelain_truncation_missing_duplicate_never_fabricates_success() {
    let oid_a = "1111111111111111111111111111111111111111";
    let oid_b = "2222222222222222222222222222222222222222";
    let mut expected = BTreeMap::new();
    expected.insert(
        "refs/tags/v1".to_string(),
        ("v1".to_string(), oid_a.to_string(), "commit".to_string()),
    );
    expected.insert(
        "refs/tags/v2".to_string(),
        ("v2".to_string(), oid_b.to_string(), "tag".to_string()),
    );

    // 1. 缺失 v2 回执（即使退出码 0）绝不合成成功
    let mut p_missing = TagPorcelainStreamParser::with_max_records(32);
    p_missing.push_bytes(
        format!("To /tmp/a\n*\t{oid_a}^{{commit}}:refs/tags/v1\t[new tag]\nDone\n").as_bytes(),
    );
    let r_missing = reconcile_tag_push_porcelain(&p_missing.finish(), &expected, true, false);
    assert!(!r_missing.all_succeeded);
    assert!(r_missing.has_unknown);
    assert_eq!(
        r_missing
            .ref_results
            .iter()
            .find(|r| r.tag_name == "v2")
            .expect("v2")
            .status,
        TagPushRefStatus::Unknown
    );

    // 2. stdout_stream_incomplete=true（即使全部行看似成功）仍不可宣称成功
    let mut p_inc = TagPorcelainStreamParser::with_max_records(32);
    p_inc.push_bytes(
        format!(
            "To /tmp/a\n*\t{oid_a}^{{commit}}:refs/tags/v1\t[new tag]\n*\t{oid_b}^{{tag}}:refs/tags/v2\t[new tag]\n"
        )
        .as_bytes(),
    );
    let r_inc = reconcile_tag_push_porcelain(&p_inc.finish(), &expected, true, true);
    assert!(!r_inc.all_succeeded);
    assert!(r_inc.has_unknown);
    assert!(r_inc
        .ref_results
        .iter()
        .all(|r| r.status == TagPushRefStatus::Unknown));

    // 3. 超长行截断 + 重复记录 + 意外目标引用均标 Unknown
    let mut p_anom = TagPorcelainStreamParser::with_max_records(32);
    let huge_line = format!("{}\n", "x".repeat(MAX_SYNC_UNBROKEN_LINE_BYTES + 128));
    p_anom.push_bytes(huge_line.as_bytes());
    p_anom.push_bytes(
        format!(
            "*\t{oid_a}^{{commit}}:refs/tags/v1\t[new tag]\n*\t{oid_a}^{{commit}}:refs/tags/v1\t[new tag]\n*\t{oid_b}^{{tag}}:refs/tags/v-unexpected\t[new tag]\n"
        )
        .as_bytes(),
    );
    let sum_anom = p_anom.finish();
    assert!(sum_anom.oversized_line_truncated);
    let r_anom = reconcile_tag_push_porcelain(&sum_anom, &expected, true, false);
    assert!(!r_anom.all_succeeded);
    assert!(r_anom.has_unknown);
    assert!(r_anom
        .ref_results
        .iter()
        .any(|r| r.remote_ref == "refs/tags/v-unexpected" && r.status == TagPushRefStatus::Unknown));

    // 4. 远端删除空 stdout + exit 0：绝不合成 Deleted！
    let mut p_del_empty = TagPorcelainStreamParser::with_max_records(16);
    p_del_empty.push_bytes(b"To /tmp/a\nDone\n");
    let v_empty = evaluate_tag_delete_remote_porcelain(
        &p_del_empty.finish(),
        "v1",
        "refs/tags/v1",
        true,
        false,
    );
    assert!(matches!(
        v_empty,
        TagDeleteRemotePorcelainVerdict::Unknown { .. }
    ));

    // 5. 远端删除 `--force-with-lease` 过期拒绝（Git 2.40 `src == "(delete)"`）准确识别为 StaleLeaseRejected
    let mut p_del_stale = TagPorcelainStreamParser::with_max_records(16);
    p_del_stale.push_bytes(
        b"To /tmp/a\n!\t(delete):refs/tags/v1\t[rejected] (stale info)\nDone\n",
    );
    let v_stale = evaluate_tag_delete_remote_porcelain(
        &p_del_stale.finish(),
        "v1",
        "refs/tags/v1",
        false,
        false,
    );
    assert!(matches!(
        v_stale,
        TagDeleteRemotePorcelainVerdict::StaleLeaseRejected { .. }
    ));
}

#[test]
fn r2_p1_10_tag_sync_in_flight_cancel_reconcile_and_session_switch() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-10-reconcile");
    let bare_a_url = fx.bare_a_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    // 预置冲突标签 v-conflict 与待推送标签 v-ok
    fx.git_ok_in(&fx.work_repo, &["tag", "v-conflict", &commit_a]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "refs/tags/v-conflict"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-conflict", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-ok", &commit_b]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-fault", &commit_a]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get repo handle");
        let session = handle.session_token();

        // 场景 A：局部成功 + 局部拒绝后在 post_publish 前会话切换 -> 必须保留完整逐 ref 结果且无 `rejectedNonFastForward`
        let mgr_for_hook = Arc::clone(&state.repo_manager);
        let repo_id_for_hook = repo_id.clone();
        let switched_err = tag_push_for_session_with_hooks(
            &handle,
            &session,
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
                        tag_name: "v-fault".to_string(),
                        object_oid: commit_a.clone(),
                    },
                    TagPushExpectedRef {
                        tag_name: "v-ok".to_string(),
                        object_oid: commit_b.clone(),
                    },
                ],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-10-session-switch".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                before_post_publish_refs: Some(Box::new(move || {
                    let _ = mgr_for_hook.close_repo_session(&repo_id_for_hook);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("superseded session after tag push must return StaleState with refResults");
        assert_eq!(switched_err.code, AppErrorCode::StaleState);
        let details = switched_err.details.as_ref().expect("switch details");
        assert_eq!(
            details["reason"],
            serde_json::json!("session_superseded_after_tag_sync")
        );
        assert_eq!(details["autoRetryAllowed"], serde_json::json!(false));
        assert!(
            details.get("rejectedNonFastForward").is_none(),
            "tag sync must never mislabel tag rejection as rejectedNonFastForward"
        );
        let ref_results = details["refResults"]
            .as_array()
            .expect("preserved refResults array");
        assert!(ref_results
            .iter()
            .any(|r| r["tagName"] == "v-ok" && r["status"] == "Created"));
        assert!(ref_results
            .iter()
            .any(|r| r["tagName"] == "v-conflict" && r["status"] == "Rejected"));

        // 场景 B：重新打开仓库，模拟在途进程终止未确认故障 -> 必须对账远端确认端点并保留已解析结果与实测远端 OID
        fx.git_ok_in(&fx.work_repo, &["tag", "v-recon", &commit_b]);
        let snap_reopen = state
            .open_repo(&fx.work_repo)
            .await
            .expect("reopen work_repo");
        let handle2 = state
            .repo_manager
            .get_handle(&snap_reopen.repo_id)
            .expect("reopen handle");
        let session2 = handle2.session_token();

        let fault_err = tag_push_for_session_with_hooks(
            &handle2,
            &session2,
            TagPushRequest {
                repo_id: snap_reopen.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: bare_a_url.clone(),
                mode: TagPushMode::Single {
                    tag_name: "v-recon".to_string(),
                },
                expected_tags: vec![TagPushExpectedRef {
                    tag_name: "v-recon".to_string(),
                    object_oid: commit_b.clone(),
                }],
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-10-inflight-reconcile".to_string(),
                expected_state_version: snap_reopen.state_version,
            },
            |_| {},
            &[],
            None,
            TagRemoteSyncTestHooks {
                termination_fault: Some(SyncExecTerminationFault::ExitUnconfirmed(
                    "simulated in-flight termination unconfirmed".to_string(),
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("in-flight termination fault must return structured error");
        let f_details = fault_err.details.as_ref().expect("fault details");
        assert_eq!(f_details["processSpawned"], serde_json::json!(true));
        assert_eq!(f_details["remoteWritePossible"], serde_json::json!(true));
        assert_eq!(f_details["autoRetryAllowed"], serde_json::json!(false));
        assert!(f_details.get("partialRefResults").is_some());
        let reconciled = f_details["reconciledRemoteTargets"]
            .as_array()
            .expect("reconciledRemoteTargets from ls-remote");
        assert!(reconciled
            .iter()
            .any(|item| item["remoteRef"] == "refs/tags/v-recon"
                && item["observedRemoteOid"] == serde_json::json!(commit_b)));

        let _ = state.close_repo(&snap_reopen.repo_id).await;
    });
}

#[test]
fn r2_p1_11_tag_create_no_sign_overrides_default_tag_gpgsign() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-11-nosign");
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let missing_gpg = fx.root.path().join("must-not-run-gpg");

    // 显式启用默认标签签名并将 gpg.program 指向不存在路径：若未显式 --no-sign 必然失败！
    fx.git_ok_in(&fx.work_repo, &["config", "--local", "tag.gpgSign", "true"]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "gpg.program",
            &missing_gpg.to_string_lossy(),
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

        let light = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-light-nosign".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: head_oid.clone(),
                kind: TagKind::Lightweight,
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-r2-p1-11-light".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("lightweight tag with sign=false must succeed under tag.gpgSign=true");
        let light_entry = light.created_tag.as_ref().expect("light tag");
        assert_eq!(light_entry.kind, TagKind::Lightweight);
        assert_eq!(light_entry.signature_status, TagSignatureStatus::Unsigned);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["cat-file", "-t", "refs/tags/v-light-nosign"]),
            "commit"
        );

        let ann = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-ann-nosign".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: head_oid.clone(),
                kind: TagKind::Annotated,
                message: Some("unsigned annotated tag".to_string()),
                sign: false,
                signing_key: None,
                operation_id: "op-r2-p1-11-ann".to_string(),
                expected_state_version: light.snapshot.state_version,
            },
        )
        .await
        .expect("annotated tag with sign=false must succeed under tag.gpgSign=true");
        let ann_entry = ann.created_tag.as_ref().expect("ann tag");
        assert_eq!(ann_entry.kind, TagKind::Annotated);
        assert_eq!(ann_entry.signature_status, TagSignatureStatus::Unsigned);
        let raw_tag_obj = fx.git_readonly_stdout_in(
            &fx.work_repo,
            &["cat-file", "-p", &ann_entry.object_oid],
        );
        assert!(!raw_tag_obj.contains("-----BEGIN"));

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_12_tag_verify_binds_frozen_object_oid() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-12-oid-verify");
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    // 独立临时 SSH 签名密钥，零触碰宿主 ~/.ssh
    let ssh_dir = fx.root.path().join("ssh-p1-12");
    fs::create_dir_all(&ssh_dir).expect("create ssh_dir");
    let key_path = ssh_dir.join("id_ed25519");
    let keygen = std::process::Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-f"])
        .arg(&key_path)
        .output()
        .expect("run ssh-keygen");
    assert!(keygen.status.success());
    let pub_key = fs::read_to_string(ssh_dir.join("id_ed25519.pub"))
        .expect("read pub key")
        .trim()
        .to_string();
    let allowed_signers = ssh_dir.join("allowed_signers");
    fs::write(&allowed_signers, format!("test@turret.local {pub_key}\n"))
        .expect("write allowed_signers");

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

        let created = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-oid-bind".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: head_oid.clone(),
                kind: TagKind::Annotated,
                message: Some("signed bound to oid".to_string()),
                sign: true,
                signing_key: None,
                operation_id: "op-r2-p1-12-create".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("create signed tag");
        let signed_oid = created
            .created_tag
            .as_ref()
            .expect("created tag")
            .object_oid
            .clone();

        // 创建同名本地分支并在只读列表中验证通过冻结 object_oid 仍准确核验为 SignedValid
        fx.git_ok_in(&fx.work_repo, &["branch", "v-oid-bind", &head_oid]);
        let verified = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: true,
            },
        )
        .await
        .expect("list verified tags");
        let entry = verified
            .tags
            .iter()
            .find(|t| t.name == "v-oid-bind")
            .expect("v-oid-bind");
        assert_eq!(entry.object_oid, signed_oid);
        assert_eq!(entry.signature_status, TagSignatureStatus::SignedValid);

        // 即使并发覆盖 ref 名为未签名对象，直接按冻结 OID 核验原对象仍绑定原签名结果
        fx.git_ok_in(&fx.work_repo, &["tag", "-f", "v-oid-bind", &head_oid]);
        fx.git_ok_in(
            &fx.work_repo,
            &["verify-tag", "--raw", "--", &signed_oid],
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_13_gpg_expired_and_revoked_signature_classification() {
    // 1. 单元测试 Git 2.40 `gpg-interface.c` 互斥状态码全矩阵
    let cases: &[(&str, bool, &str, TagSignatureStatus)] = &[
        (
            "GOODSIG+TRUST_ULTIMATE",
            true,
            "[GNUPG:] NEWSIG\n[GNUPG:] GOODSIG 1111 Alice\n[GNUPG:] VALIDSIG AAA\n[GNUPG:] TRUST_ULTIMATE 0 pgp\n",
            TagSignatureStatus::SignedValid,
        ),
        (
            "GOODSIG+TRUST_UNDEFINED",
            true,
            "[GNUPG:] NEWSIG\n[GNUPG:] GOODSIG 1111 Alice\n[GNUPG:] TRUST_UNDEFINED 0 pgp\n",
            TagSignatureStatus::SignedUntrusted,
        ),
        (
            "EXPSIG_mutually_exclusive_with_GOODSIG",
            false,
            "[GNUPG:] NEWSIG\n[GNUPG:] EXPSIG 1111 Alice\n[GNUPG:] VALIDSIG AAA\n",
            TagSignatureStatus::SignedUntrusted,
        ),
        (
            "EXPKEYSIG_mutually_exclusive_with_GOODSIG",
            false,
            "[GNUPG:] NEWSIG\n[GNUPG:] EXPKEYSIG 1111 Alice\n[GNUPG:] VALIDSIG AAA\n",
            TagSignatureStatus::SignedUntrusted,
        ),
        (
            "REVKEYSIG_mutually_exclusive_with_GOODSIG",
            false,
            "[GNUPG:] NEWSIG\n[GNUPG:] REVKEYSIG 1111 Alice\n[GNUPG:] VALIDSIG AAA\n",
            TagSignatureStatus::SignedUntrusted,
        ),
        (
            "NO_PUBKEY_with_ERRSIG",
            false,
            "[GNUPG:] NEWSIG\n[GNUPG:] ERRSIG 1111 1 8 00 1700000000 9\n[GNUPG:] NO_PUBKEY 1111\n",
            TagSignatureStatus::SignedUnknownKey,
        ),
        (
            "BADSIG",
            false,
            "[GNUPG:] NEWSIG\n[GNUPG:] BADSIG 1111 Alice\n",
            TagSignatureStatus::SignedInvalid,
        ),
    ];
    for (label, success, raw_stderr, expected_status) in cases {
        let (actual, _) = reader::classify_verify_tag_output(*success, "", raw_stderr);
        assert_eq!(
            actual, *expected_status,
            "GPG status classification mismatch for case '{label}'"
        );
    }

    // 2. 端到端受控假 `gpg.program` 夹具（零触碰宿主 ~/.gnupg、零新增 #[cfg] 分支）
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-13-gpg-e2e");
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let fake_tag_raw = format!(
        "object {head_oid}\ntype commit\ntag v-gpg-e2e\ntagger Turret Test <test@turret.local> 1700000000 +0000\n\nSigned tag fixture\n-----BEGIN PGP SIGNATURE-----\n\nFAKE_SIG_PAYLOAD\n-----END PGP SIGNATURE-----\n"
    );
    let fake_tag_file = fx.root.path().join("fake-tag.txt");
    fs::write(&fake_tag_file, fake_tag_raw.as_bytes()).expect("write fake tag raw");
    let hash_out = fx.git_ok_in(
        &fx.work_repo,
        &[
            "hash-object",
            "-t",
            "tag",
            "-w",
            &fake_tag_file.to_string_lossy(),
        ],
    );
    let fake_tag_oid = String::from_utf8_lossy(&hash_out.stdout).trim().to_string();
    fx.git_ok_in(
        &fx.work_repo,
        &["update-ref", "refs/tags/v-gpg-e2e", &fake_tag_oid],
    );

    let is_win = platform::current_platform() == PlatformTarget::Windows;
    let fake_gpg_path = fx
        .root
        .path()
        .join(if is_win { "fake-gpg.cmd" } else { "fake-gpg.sh" });
    let status_file = fx.root.path().join("fake-gpg-status.txt");
    let script_body = if is_win {
        format!("@echo off\r\ntype \"{}\"\r\nexit /b 1\r\n", status_file.display())
    } else {
        format!(
            "#!/bin/sh\nwhile IFS= read -r line; do printf '%s\\n' \"$line\"; done < '{}'\nexit 1\n",
            status_file.display()
        )
    };
    fs::write(&fake_gpg_path, script_body.as_bytes()).expect("write fake gpg");
    platform::set_executable_permissions(&fake_gpg_path).expect("chmod fake gpg");
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "gpg.program",
            &fake_gpg_path.to_string_lossy(),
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

        for (payload, expected) in [
            (
                "[GNUPG:] NEWSIG\n[GNUPG:] EXPSIG 1111222233334444 Alice\n[GNUPG:] VALIDSIG AAAA\n",
                TagSignatureStatus::SignedUntrusted,
            ),
            (
                "[GNUPG:] NEWSIG\n[GNUPG:] EXPKEYSIG 1111222233334444 Alice\n[GNUPG:] VALIDSIG AAAA\n",
                TagSignatureStatus::SignedUntrusted,
            ),
            (
                "[GNUPG:] NEWSIG\n[GNUPG:] REVKEYSIG 1111222233334444 Alice\n[GNUPG:] VALIDSIG AAAA\n",
                TagSignatureStatus::SignedUntrusted,
            ),
            (
                "[GNUPG:] NEWSIG\n[GNUPG:] ERRSIG 1111222233334444 1 8 00 1700000000 9\n[GNUPG:] NO_PUBKEY 1111222233334444\n",
                TagSignatureStatus::SignedUnknownKey,
            ),
            (
                "[GNUPG:] NEWSIG\n[GNUPG:] BADSIG 1111222233334444 Alice\n",
                TagSignatureStatus::SignedInvalid,
            ),
        ] {
            fs::write(&status_file, payload.as_bytes()).expect("update fake gpg status");
            let list = commands::repo_list_tags_in_state(
                &state,
                TagListRequest {
                    repo_id: repo_id.clone(),
                    verify_signatures: true,
                },
            )
            .await
            .expect("list tags with controlled fake gpg");
            let entry = list
                .tags
                .iter()
                .find(|t| t.name == "v-gpg-e2e")
                .expect("v-gpg-e2e");
            assert_eq!(
                entry.signature_status, expected,
                "e2e verify-tag classification failed for payload:\n{payload}"
            );
        }

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_14_nested_annotated_tags_tree_and_blob_peel_fully() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-14-peel");
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);
    let tree_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD^{tree}"]);
    let blob_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD:README.md"]);

    // 2 层与 3 层嵌套附注标签：outer2 -> outer -> inner -> commit_a
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "inner-tag", "-m", "inner", &commit_a],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "outer-tag", "-m", "outer", "refs/tags/inner-tag"],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "tag",
            "-a",
            "outer2-tag",
            "-m",
            "outer2",
            "refs/tags/outer-tag",
        ],
    );
    let outer_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/outer-tag"]);
    let outer2_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/outer2-tag"]);

    // 指向 tree 与 blob 的轻量与附注标签
    fx.git_ok_in(&fx.work_repo, &["tag", "light-tree", &tree_oid]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "ann-tree", "-m", "tree tag", &tree_oid],
    );
    fx.git_ok_in(&fx.work_repo, &["tag", "light-blob", &blob_oid]);
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "ann-blob", "-m", "blob tag", &blob_oid],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list = commands::repo_list_tags_in_state(
            &state,
            TagListRequest {
                repo_id: repo_id.clone(),
                verify_signatures: false,
            },
        )
        .await
        .expect("list nested/tree/blob tags");

        let outer = list
            .tags
            .iter()
            .find(|t| t.name == "outer-tag")
            .expect("outer-tag");
        assert_eq!(outer.kind, TagKind::Annotated);
        assert_eq!(outer.object_oid, outer_oid);
        assert_eq!(outer.target_oid, commit_a);
        assert_eq!(outer.target_type, "commit");

        let outer2 = list
            .tags
            .iter()
            .find(|t| t.name == "outer2-tag")
            .expect("outer2-tag");
        assert_eq!(outer2.object_oid, outer2_oid);
        assert_eq!(outer2.target_oid, commit_a);
        assert_eq!(outer2.target_type, "commit");

        for (name, exp_oid, exp_type) in [
            ("light-tree", &tree_oid, "tree"),
            ("ann-tree", &tree_oid, "tree"),
            ("light-blob", &blob_oid, "blob"),
            ("ann-blob", &blob_oid, "blob"),
        ] {
            let entry = list
                .tags
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("missing tag {name}"));
            assert_eq!(entry.target_oid, *exp_oid, "target_oid for {name}");
            assert_eq!(entry.target_type, exp_type, "target_type for {name}");
        }

        // 以嵌套附注标签为目标创建新标签：读写语义 100% 一致（均解引用到 commit_a）
        let from_outer = commands::repo_tag_create_in_state(
            &state,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-from-outer".to_string(),
                target_ref: "refs/tags/outer-tag".to_string(),
                expected_target_oid: commit_a.clone(),
                kind: TagKind::Lightweight,
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-r2-p1-14-from-outer".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("create tag targeting nested annotated tag");
        assert_eq!(
            from_outer
                .created_tag
                .as_ref()
                .expect("created tag")
                .target_oid,
            commit_a
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_07_and_p1_16_tags_local_refresh_failure_and_pre_spawn_stdin_guard() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-16-tags-guard");
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    fx.git_ok_in(&fx.work_repo, &["tag", "v-existing", &head_oid]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get repo handle");
        let session = handle.session_token();
        let index_lock = fx.work_repo.join(".git").join("index.lock");

        // 1. W4A-R1-P1-07：`tag_create` 写后元数据复读失败保留已确认创建结论并置 `refresh_failed = true`
        let refresh_fail = tag_create_for_session_with_hooks(
            &handle,
            &session,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-refresh-fail".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: head_oid.clone(),
                kind: TagKind::Lightweight,
                message: None,
                sign: false,
                signing_key: None,
                operation_id: "op-r2-p1-07-tag-meta-fail".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
            TagLocalWriteTestHooks {
                inject_post_write_metadata_read_error: Some(
                    "simulated tag post-write metadata read error".to_string(),
                ),
                ..Default::default()
            },
        )
        .await
        .expect("tag_create must preserve confirmed write success on metadata read failure");
        assert_eq!(refresh_fail.created_tag_name, "v-refresh-fail");
        assert!(refresh_fail.created_tag.is_none());
        assert!(refresh_fail.refresh_failed);
        assert!(refresh_fail.refresh_error.is_some());
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-refresh-fail"]),
            head_oid
        );

        // 2. W4A-R1-P1-16：附注标签 stdin 路径在启动前出现外部 index.lock -> 被 pre-spawn 守卫拦截且不生成标签
        let lock_for_ann = index_lock.clone();
        let ann_lock_err = tag_create_for_session_with_hooks(
            &handle,
            &session,
            TagCreateRequest {
                repo_id: repo_id.clone(),
                name: "v-ann-blocked".to_string(),
                target_ref: "HEAD".to_string(),
                expected_target_oid: head_oid.clone(),
                kind: TagKind::Annotated,
                message: Some("blocked before spawn".to_string()),
                sign: false,
                signing_key: None,
                operation_id: "op-r2-p1-16-ann-lock".to_string(),
                expected_state_version: refresh_fail.snapshot.state_version,
            },
            None,
            TagLocalWriteTestHooks {
                before_primary_write_spawn: Some(Box::new(move || {
                    fs::write(&lock_for_ann, b"external lock").expect("write index.lock");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("external index.lock before annotated stdin spawn must fail");
        assert_eq!(ann_lock_err.code, AppErrorCode::ExternalLock);
        let _ = fs::remove_file(&index_lock);
        assert!(!fx
            .git_readonly_in(&fx.work_repo, &["rev-parse", "refs/tags/v-ann-blocked"])
            .status
            .success());

        // 3. W4A-R1-P1-16：`tag_delete_local` 启动前出现外部 index.lock -> 被拦截且原标签完好
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 2");
        let lock_for_del = index_lock.clone();
        let del_lock_err = tag_delete_local_for_session_with_hooks(
            &handle,
            &session,
            TagDeleteLocalRequest {
                repo_id: repo_id.clone(),
                name: "v-existing".to_string(),
                expected_object_oid: head_oid.clone(),
                operation_id: "op-r2-p1-16-del-lock".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
            TagLocalWriteTestHooks {
                before_primary_write_spawn: Some(Box::new(move || {
                    fs::write(&lock_for_del, b"external lock").expect("write index.lock");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("external index.lock before tag_delete_local spawn must fail");
        assert_eq!(del_lock_err.code, AppErrorCode::ExternalLock);
        let _ = fs::remove_file(&index_lock);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-existing"]),
            head_oid
        );

        // 4. 直接验证 `run_command_with_stdin_file_with_pre_spawn` 被拒绝时绝不启动子进程
        let stdin_path = fx.root.path().join("pre-spawn-stdin.txt");
        fs::write(&stdin_path, b"hello\n").expect("write stdin file");
        let stdin_file = fs::File::open(&stdin_path).expect("open stdin file");
        let cmd = build_isolated_test_git_cmd(
            &fx.env_state,
            &fx.work_repo,
            &["--version"],
            &fx.isolated_git_envs(),
        );
        let spawned = AtomicBool::new(false);
        let pre_err = run_command_with_stdin_file_with_pre_spawn(
            &fx.env_state,
            cmd,
            stdin_file,
            None,
            Some(AUX_GIT_TIMEOUT),
            Some(&spawned),
            || -> Result<(), AppError> {
                Err(AppError::stale_state(
                    "simulated pre-spawn reject",
                    None,
                    None,
                    None,
                ))
            },
        )
        .await
        .expect_err("pre_spawn_check rejection must abort before spawn");
        assert_eq!(pre_err.code, AppErrorCode::StaleState);
        assert!(!spawned.load(Ordering::SeqCst));

        let _ = state.close_repo(&repo_id).await;
    });
}
