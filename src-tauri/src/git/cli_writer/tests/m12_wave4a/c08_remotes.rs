//! c08 + Q12：Remotes 只读查询、Add、Edit Fetch/Push URL、恢复 Push 继承、多值 URL、凭据脱敏、
//! Rename、Prune（严禁删标签或影响其他远端）、Delete 及异常/取消回归测试。

use super::*;

#[test]
fn c08_remotes_full_lifecycle_dual_bare_and_q12_prune_isolation() {
    let fx = DualBareRemotesFixture::new("turret-w4a-c08-lifecycle");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let rt = build_wave4a_rt();

    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 0. 初始无远端
        let empty_list = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list empty remotes");
        assert!(empty_list.remotes.is_empty());

        // 1. Add origin（仅 Fetch URL，Push URL 继承）与 upstream（显式独立 Fetch + Push URL）
        let add_origin = commands::repo_remote_add_in_state(
            &state,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: bare_a_url.clone(),
                push_url: None,
                operation_id: "op-c08-add-origin".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("add origin");
        assert_eq!(add_origin.affected_remote_name, "origin");
        let origin_entry = add_origin
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin present");
        assert_eq!(origin_entry.fetch_urls, vec![bare_a_url.clone()]);
        assert_eq!(origin_entry.push_urls, vec![bare_a_url.clone()]);
        assert!(origin_entry.push_url_inherited);

        let add_upstream = commands::repo_remote_add_in_state(
            &state,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "upstream".to_string(),
                fetch_url: bare_b_url.clone(),
                push_url: Some(bare_a_url.clone()),
                operation_id: "op-c08-add-upstream".to_string(),
                expected_state_version: add_origin.snapshot.state_version,
            },
        )
        .await
        .expect("add upstream with explicit pushUrl");
        let upstream_entry = add_upstream
            .remotes
            .iter()
            .find(|r| r.name == "upstream")
            .expect("upstream present");
        assert_eq!(upstream_entry.fetch_urls, vec![bare_b_url.clone()]);
        assert_eq!(upstream_entry.push_urls, vec![bare_a_url.clone()]);
        assert!(!upstream_entry.push_url_inherited);

        // 重名远端拒绝（绝不静默覆盖）
        let dup_err = commands::repo_remote_add_in_state(
            &state,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: bare_b_url.clone(),
                push_url: None,
                operation_id: "op-c08-add-dup".to_string(),
                expected_state_version: add_upstream.snapshot.state_version,
            },
        )
        .await
        .expect_err("duplicate remote add must fail");
        assert_eq!(dup_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["remote", "get-url", "origin"]),
            bare_a_url
        );

        // 2. 分别 Edit Fetch URL、Edit Push URL、以及恢复 Push 继承
        let snap_after_dup = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after duplicate error");
        let origin_fp_before_push = add_upstream
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin before set push")
            .config_fingerprint
            .clone();
        // 2a. 先为 origin 单独设置 Push URL -> bare_b（Fetch 仍为 bare_a）
        let set_push = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin_fp_before_push,
                operation_id: "op-c08-set-push".to_string(),
                expected_state_version: snap_after_dup.state_version,
            },
        )
        .await
        .expect("set explicit push url");
        let origin_after_push = set_push
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");
        assert_eq!(origin_after_push.fetch_urls, vec![bare_a_url.clone()]);
        assert_eq!(origin_after_push.push_urls, vec![bare_b_url.clone()]);
        assert!(!origin_after_push.push_url_inherited);

        // 旧 expectedPushUrl 乐观并发拒绝（StaleState）
        let stale_url_err = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_a_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin_after_push.config_fingerprint.clone(),
                operation_id: "op-c08-stale-push".to_string(),
                expected_state_version: set_push.snapshot.state_version,
            },
        )
        .await
        .expect_err("stale expectedPushUrl must fail");
        assert_eq!(stale_url_err.code, AppErrorCode::StaleState);

        // 2b. 恢复 origin Push URL 继承（清除 remote.origin.pushurl -> pushUrlInherited = true）
        let snap_after_stale_url = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after stale url error");
        let reset_inherited = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: None,
                reset_push_url_to_inherited: true,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: Some(bare_b_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin_after_push.config_fingerprint.clone(),
                operation_id: "op-c08-reset-inherited".to_string(),
                expected_state_version: snap_after_stale_url.state_version,
            },
        )
        .await
        .expect("reset push url to inherited");
        let origin_inherited = reset_inherited
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");
        assert!(origin_inherited.push_url_inherited);
        assert_eq!(origin_inherited.fetch_urls, vec![bare_a_url.clone()]);
        assert_eq!(origin_inherited.push_urls, vec![bare_a_url.clone()]);

        // 同时把 upstream 的 Push URL 恢复为继承 bare_b，准备双远端真实同步
        let upstream_fp_before_reset = reset_inherited
            .remotes
            .iter()
            .find(|r| r.name == "upstream")
            .expect("upstream before reset")
            .config_fingerprint
            .clone();
        let reset_up = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "upstream".to_string(),
                fetch_url: None,
                push_url: None,
                reset_push_url_to_inherited: true,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: upstream_fp_before_reset,
                operation_id: "op-c08-reset-up".to_string(),
                expected_state_version: reset_inherited.snapshot.state_version,
            },
        )
        .await
        .expect("reset upstream push url");

        // 3. 建立真实分支、远端追踪分支与本地标签，测试 Rename 与 Prune（Q12）
        fx.git_ok_in(&fx.work_repo, &["push", "-u", "origin", "main"]);
        fx.git_ok_in(&fx.work_repo, &["checkout", "-b", "stale-a"]);
        fx.git_ok_in(&fx.work_repo, &["push", "origin", "stale-a"]);
        fx.git_ok_in(&fx.work_repo, &["checkout", "main"]);
        fx.git_ok_in(&fx.work_repo, &["branch", "-D", "stale-a"]);

        fx.git_ok_in(&fx.work_repo, &["push", "upstream", "main"]);
        fx.git_ok_in(&fx.work_repo, &["checkout", "-b", "stale-b"]);
        fx.git_ok_in(&fx.work_repo, &["push", "upstream", "stale-b"]);
        fx.git_ok_in(&fx.work_repo, &["checkout", "main"]);
        fx.git_ok_in(&fx.work_repo, &["branch", "-D", "stale-b"]);

        fx.git_ok_in(&fx.work_repo, &["fetch", "origin"]);
        fx.git_ok_in(&fx.work_repo, &["fetch", "upstream"]);
        // 创建本地标签（含与远端分支同名标签），验证 Q12 Prune 绝不删除任何标签
        fx.git_ok_in(&fx.work_repo, &["tag", "v-keep-q12"]);
        fx.git_ok_in(&fx.work_repo, &["tag", "stale-a"]);

        // 刷新快照以获取最新 state_version
        let snap_before_ren = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before rename");
        let list_before_ren = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes before rename");
        let orig_before = list_before_ren
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin before rename");
        assert!(orig_before
            .tracking_branches
            .contains(&"origin/main".to_string()));
        assert!(orig_before
            .tracking_branches
            .contains(&"origin/stale-a".to_string()));
        assert_eq!(
            orig_before.upstream_local_branches,
            vec!["main".to_string()]
        );

        // 4. Rename origin -> primary（核验配置、refs/remotes/primary/* 与 branch.main.remote 同步，且不残留 origin、不动 upstream）
        let ren_resp = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "origin".to_string(),
                new_name: "primary".to_string(),
                expected_config_fingerprint: orig_before.config_fingerprint.clone(),
                operation_id: "op-c08-rename".to_string(),
                expected_state_version: snap_before_ren.state_version,
            },
        )
        .await
        .expect("rename origin to primary");
        assert_eq!(ren_resp.affected_remote_name, "primary");
        assert_eq!(ren_resp.previous_remote_name.as_deref(), Some("origin"));
        assert_eq!(
            ren_resp.affected_upstream_branches,
            vec!["main".to_string()]
        );
        assert!(ren_resp.remotes.iter().all(|r| r.name != "origin"));
        let primary_entry = ren_resp
            .remotes
            .iter()
            .find(|r| r.name == "primary")
            .expect("primary entry");
        assert!(primary_entry
            .tracking_branches
            .contains(&"primary/main".to_string()));
        assert!(primary_entry
            .tracking_branches
            .contains(&"primary/stale-a".to_string()));
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["config", "--get", "branch.main.remote"]),
            "primary"
        );
        // upstream 保持原样未变
        let upstream_after_ren = ren_resp
            .remotes
            .iter()
            .find(|r| r.name == "upstream")
            .expect("upstream intact");
        assert!(upstream_after_ren
            .tracking_branches
            .contains(&"upstream/stale-b".to_string()));

        // 5. 在两个 bare 仓分别删除 stale-a 和 stale-b，然后仅对 primary 执行 Prune（Q12 红线）
        fx.git_ok_in(&fx.bare_a, &["branch", "-D", "stale-a"]);
        fx.git_ok_in(&fx.bare_b, &["branch", "-D", "stale-b"]);

        let prune_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let prune_frames_sink = Arc::clone(&prune_frames);
        let prune_resp = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "primary".to_string(),
                expected_config_fingerprint: primary_entry.config_fingerprint.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c08-prune-primary".to_string(),
                expected_state_version: ren_resp.snapshot.state_version,
            },
            move |frame| {
                prune_frames_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect("prune primary");
        assert_eq!(prune_resp.remote_name, "primary");
        assert!(!prune_resp.pruned_tracking_branches_unknown);
        assert!(!prune_resp.refresh_failed);
        assert_eq!(
            prune_resp.pruned_tracking_branches,
            vec!["primary/stale-a".to_string()]
        );
        assert_sync_stream_terminal(&prune_frames.lock().unwrap(), "op-c08-prune-primary", false);

        // Q12 核心校验：
        // - primary/stale-a 已清理，primary/main 保留；
        // - 两个本地标签（v-keep-q12 与与被清理分支同名的 stale-a）100% 完好；
        // - 另一远端 upstream 的 upstream/stale-b 未被触碰！
        let local_tags_after_prune = fx.git_readonly_stdout_in(&fx.work_repo, &["tag", "-l"]);
        assert!(local_tags_after_prune.lines().any(|t| t == "v-keep-q12"));
        assert!(local_tags_after_prune.lines().any(|t| t == "stale-a"));
        let upstream_after_prune = prune_resp
            .remotes
            .iter()
            .find(|r| r.name == "upstream")
            .expect("upstream present after primary prune");
        assert!(upstream_after_prune
            .tracking_branches
            .contains(&"upstream/stale-b".to_string()));

        // 6. Delete 本地远端 upstream（绝不触碰 bare_b 实体、绝不改动 primary）
        let bare_b_refs_before = fx.git_readonly_stdout_in(&fx.bare_b, &["show-ref"]);
        let del_resp = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "upstream".to_string(),
                expected_config_fingerprint: upstream_after_prune.config_fingerprint.clone(),
                operation_id: "op-c08-delete-upstream".to_string(),
                expected_state_version: prune_resp.snapshot.state_version,
            },
        )
        .await
        .expect("delete upstream");
        assert_eq!(del_resp.affected_remote_name, "upstream");
        assert!(del_resp
            .removed_tracking_branches
            .contains(&"upstream/main".to_string()));
        assert!(del_resp.remotes.iter().all(|r| r.name != "upstream"));
        assert!(del_resp.remotes.iter().any(|r| r.name == "primary"));
        // 核验远端实体 bare_b 纹丝不动
        let bare_b_refs_after = fx.git_readonly_stdout_in(&fx.bare_b, &["show-ref"]);
        assert_eq!(bare_b_refs_after, bare_b_refs_before);

        // 仅确认 reset_up 不被 unused warning 干扰
        assert!(reset_up.snapshot.state_version >= 1);

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn c08_remotes_multivalue_urls_credential_redaction_errors_and_cancel() {
    let fx = DualBareRemotesFixture::new("turret-w4a-c08-edges");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    // 预置多值 URL 远端 `multi` 与带历史明文凭据远端 `legacy-secret` 与不可达远端 `dead`
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "multi", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.multi.url",
            &bare_b_url,
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.multi.pushurl",
            &bare_a_url,
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.multi.pushurl",
            &bare_b_url,
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "remote",
            "add",
            "legacy-secret",
            "https://alice:super_secret_pw_999@git.example.invalid/org/repo.git?access_token=tok_xyz",
        ],
    );
    let missing_path = fx.root.path().join("does-not-exist-remote.git");
    fx.git_ok_in(
        &fx.work_repo,
        &["remote", "add", "dead", &missing_path.to_string_lossy()],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap.repo_id.clone();

        // 1. 多值 URL 顺序读取 + 嵌入凭据脱敏零泄露
        let list = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");

        let multi = list
            .remotes
            .iter()
            .find(|r| r.name == "multi")
            .expect("multi remote");
        assert_eq!(
            multi.fetch_urls,
            vec![bare_a_url.clone(), bare_b_url.clone()]
        );
        assert_eq!(
            multi.push_urls,
            vec![bare_a_url.clone(), bare_b_url.clone()]
        );
        assert!(!multi.push_url_inherited);
        assert!(!multi.has_redacted_credentials);

        let legacy = list
            .remotes
            .iter()
            .find(|r| r.name == "legacy-secret")
            .expect("legacy-secret remote");
        assert!(legacy.has_redacted_credentials);
        for url in legacy.fetch_urls.iter().chain(legacy.push_urls.iter()) {
            assert!(
                !url.contains("super_secret_pw_999") && !url.contains("tok_xyz"),
                "remote URL must redact embedded secrets, got: {url}"
            );
        }

        // 2. 多值 URL 按 expectedFetchUrl 精准替换第二条（保留第一条）
        let dead_fp = list
            .remotes
            .iter()
            .find(|r| r.name == "dead")
            .expect("dead remote")
            .config_fingerprint
            .clone();
        let updated_multi = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "multi".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_b_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: multi.config_fingerprint.clone(),
                operation_id: "op-c08-multi-replace-second".to_string(),
                expected_state_version: snap.state_version,
            },
        )
        .await
        .expect("replace second url in multi");
        let multi_after = updated_multi
            .remotes
            .iter()
            .find(|r| r.name == "multi")
            .expect("multi after");
        assert_eq!(
            multi_after.fetch_urls,
            vec![bare_a_url.clone(), bare_c_url.clone()]
        );

        // 3. 旧 expectedStateVersion 乐观并发拒绝
        let stale_ver_err = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "dead".to_string(),
                expected_config_fingerprint: dead_fp.clone(),
                operation_id: "op-c08-stale-ver".to_string(),
                expected_state_version: 1,
            },
        )
        .await
        .expect_err("stale expectedStateVersion must fail");
        assert_eq!(stale_ver_err.code, AppErrorCode::StaleState);

        // 4. 不可达远端 Prune 返回准确 GitCliFailed 且发射唯一 Failed 终态帧
        let snap_before_dead = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before unreachable prune");
        let fail_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let fail_frames_sink = Arc::clone(&fail_frames);
        let dead_err = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "dead".to_string(),
                expected_config_fingerprint: dead_fp,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c08-prune-dead".to_string(),
                expected_state_version: snap_before_dead.state_version,
            },
            move |frame| {
                fail_frames_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect_err("pruning unreachable remote must fail");
        assert_eq!(dead_err.code, AppErrorCode::GitCliFailed);
        assert!(matches!(
            fail_frames.lock().unwrap().last(),
            Some(SyncStreamFrame::Failed { .. })
        ));

        // 5. 提前取消 Prune（通过 operation.cancel:<opId> 路径）返回 Cancelled 且发射唯一 Cancelled 终态帧
        let snap_before_cancel = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before cancel prune");
        let cancel_op_id = "op-c08-prune-pre-cancel";
        commands::action_dispatch_in_state(
            &state,
            format!("operation.cancel:{cancel_op_id}"),
            Some(repo_id.clone()),
            None,
            None,
        )
        .await
        .expect("record pre-cancel via action_dispatch");

        let cancel_frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let cancel_frames_sink = Arc::clone(&cancel_frames);
        let cancel_err = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "multi".to_string(),
                expected_config_fingerprint: multi_after.config_fingerprint.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: cancel_op_id.to_string(),
                expected_state_version: snap_before_cancel.state_version,
            },
            move |frame| {
                cancel_frames_sink.lock().unwrap().push(frame);
            },
        )
        .await
        .expect_err("pre-cancelled prune must return Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_sync_stream_terminal(&cancel_frames.lock().unwrap(), cancel_op_id, true);

        let _ = state.close_repo(&repo_id).await;
    });
}
