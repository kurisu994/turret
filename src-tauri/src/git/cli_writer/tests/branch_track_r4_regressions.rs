//! F1 + F2a 第四轮定向收口真实 Git 与纯函数回归测试（R3-P0-01、R3-P1-03、R3-P1-04、R3-P1-05、R3-P2-01）。
//! 严守隔离红线：独立临时根、受控隔离 Git 配置、隔离应用数据目录、零平台 `#[cfg]`、运行时 Builder（无 Tokio 宏）。

use super::branch_track_r3_regressions::probe_local_config_all;
use super::branch_track_upstream::{
    local_branch_exists, probe_branch_upstream_full_ref, RemoteTrackingFixture,
};
use super::*;

#[test]
fn f1_r3_p0_01_parse_git_config_get_all_null_preserves_empty_values_and_whitespace() {
    assert_eq!(
        parse_git_config_get_all_null_output(&[0]).expect("single empty value"),
        vec![String::new()]
    );
    assert_eq!(
        parse_git_config_get_all_null_output(&[0, 0]).expect("double empty values"),
        vec![String::new(), String::new()]
    );
    assert_eq!(
        parse_git_config_get_all_null_output(b"\0origin\0").expect("empty + non-empty"),
        vec![String::new(), "origin".to_string()]
    );
    assert_eq!(
        parse_git_config_get_all_null_output(b" origin \0").expect("preserve surrounding spaces"),
        vec![" origin ".to_string()]
    );
    assert!(
        parse_git_config_get_all_null_output(b"").is_err(),
        "empty stdout with exit 0 violates --null protocol"
    );
    assert!(
        parse_git_config_get_all_null_output(b"origin").is_err(),
        "missing trailing NUL violates --null protocol"
    );
}

#[test]
fn f1_r3_p0_01_preexisting_empty_config_values_rejected_and_bytes_preserved() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r3-p0-01");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r3-p0-01-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, _) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R3-P0-01");

        let config_path = handle.common_dir().join("config");

        // 1) 单空值：branch.empty-single.remote = ""
        fx.repo
            .git_ok(&["config", "--local", "branch.empty-single.remote", ""]);
        let bytes_before_single = fs::read(&config_path).expect("read config before single empty");
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.empty-single.remote"),
            vec![String::new()]
        );

        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let err1 = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "empty-single".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p0-01-single".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
        )
        .await
        .expect_err("single empty remote value must be rejected before write");
        assert_eq!(err1.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err1.details.as_ref().expect("details")["reason"],
            serde_json::json!("preexisting_branch_tracking_config")
        );
        assert!(!local_branch_exists(&fx.repo, "empty-single"));
        assert_eq!(
            fs::read(&config_path).expect("read config after single empty"),
            bytes_before_single,
            "raw .git/config bytes must remain byte-for-byte identical"
        );

        // 2) 双空值：branch.empty-double.merge = "" 两条
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "branch.empty-double.merge",
            "",
        ]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "branch.empty-double.merge",
            "",
        ]);
        let bytes_before_double = fs::read(&config_path).expect("read config before double empty");
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.empty-double.merge"),
            vec![String::new(), String::new()]
        );

        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let err2 = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "empty-double".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p0-01-double".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
        )
        .await
        .expect_err("double empty merge values must be rejected before write");
        assert_eq!(err2.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "empty-double"));
        assert_eq!(
            fs::read(&config_path).expect("read config after double empty"),
            bytes_before_double
        );

        // 3) 空值混合非空值 + 单空 remote 搭配双空 merge 组合场景
        fx.repo
            .git_ok(&["config", "--local", "branch.empty-mixed.remote", ""]);
        fx.repo
            .git_ok(&["config", "--local", "--add", "branch.empty-mixed.merge", ""]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "branch.empty-mixed.merge",
            "refs/heads/legacy",
        ]);
        let bytes_before_mixed = fs::read(&config_path).expect("read config before mixed");
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.empty-mixed.remote"),
            vec![String::new()]
        );
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.empty-mixed.merge"),
            vec![String::new(), "refs/heads/legacy".to_string()]
        );

        let snap3 = handle.refresh_snapshot(None).await.expect("refresh snap3");
        let err3 = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "empty-mixed".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p0-01-mixed".to_string(),
                expected_state_version: snap3.state_version,
            },
            None,
        )
        .await
        .expect_err("empty + non-empty mixed config must be rejected before write");
        assert_eq!(err3.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "empty-mixed"));
        assert_eq!(
            fs::read(&config_path).expect("read config after mixed"),
            bytes_before_mixed
        );
    });
}

#[test]
fn f1_r3_p1_03_worktree_metadata_read_error_propagated_and_blocks_rollback() {
    // 1) 纯文件系统单测：rebase-merge/head-name 为非法 UTF-8 或目录时必须显式返回 Err，绝不静默返回 Ok(false)
    let probe_dir = ExclusiveTempDir::new_or_panic("turret-r3-p1-03-meta");
    let invalid_utf8_gd = probe_dir.path().join("gd-invalid-utf8");
    fs::create_dir_all(invalid_utf8_gd.join("rebase-merge")).expect("create rebase-merge dir");
    fs::write(
        invalid_utf8_gd.join("rebase-merge/head-name"),
        [0xFF, 0xFE, 0xFD],
    )
    .expect("write invalid utf8 head-name");
    assert!(
        worktree_git_dir_occupies_branch(&invalid_utf8_gd, "refs/heads/topic", "topic").is_err(),
        "invalid UTF-8 rebase-merge/head-name must return Err instead of Ok(false)"
    );

    let dir_as_file_gd = probe_dir.path().join("gd-bisect-dir");
    fs::create_dir_all(dir_as_file_gd.join("BISECT_START")).expect("create BISECT_START as dir");
    assert!(
        worktree_git_dir_occupies_branch(&dir_as_file_gd, "refs/heads/topic", "topic").is_err(),
        "unreadable BISECT_START directory must return Err instead of Ok(false)"
    );

    // 2) 真实 linked worktree 端到端测试：元数据读取失败时回滚必须保守停止删除并标记 stateUnknown
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r3-p1-03");
        let wt_guard = ExclusiveTempDir::new_or_panic("turret-r3-p1-03-wt");
        let wt_dir = wt_guard.path().join("linked-wt");
        let wt_dir_str = wt_dir.to_string_lossy().into_owned();
        fx.repo
            .git_ok(&["worktree", "add", "--detach", &wt_dir_str, "HEAD"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r3-p1-03-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R3-P1-03");

        // 找到 linked worktree 的 per-worktree gitdir，写入非法 UTF-8 rebase-merge/head-name
        let worktrees_dir = handle.common_dir().join("worktrees");
        let wt_meta_dir = fs::read_dir(&worktrees_dir)
            .expect("read worktrees dir")
            .next()
            .expect("linked worktree meta entry")
            .expect("entry ok")
            .path();
        fs::create_dir_all(wt_meta_dir.join("rebase-merge")).expect("create rebase-merge");
        fs::write(
            wt_meta_dir.join("rebase-merge/head-name"),
            [0xFF, 0xFE, 0x00, 0x80],
        )
        .expect("write corrupt rebase head-name");

        let config_lock_path = handle.common_dir().join("config.lock");
        let lock_for_hook = config_lock_path.clone();
        let err = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/r3-p1-03-preserve".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p1-03".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
            BranchCreateTestHooks {
                post_branch_create_hook: Some(Arc::new(move || {
                    fs::write(&lock_for_hook, b"r3-p1-03-lock").expect("write config.lock");
                })),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("config.lock must fail upstream config");

        assert!(
            local_branch_exists(&fx.repo, "feat/r3-p1-03-preserve"),
            "when worktree occupation probe errors, rollback must conservatively preserve branch"
        );
        let details = err.details.as_ref().expect("details");
        assert_eq!(details["partialWrite"], serde_json::json!(true));
        assert_eq!(details["rolledBack"], serde_json::json!(false));
        assert_eq!(details["stateUnknown"], serde_json::json!(true));
        assert_eq!(
            details["rollbackBlockedReason"],
            serde_json::json!("worktree_probe_failed")
        );
        assert_eq!(
            details["reason"],
            serde_json::json!("upstream_config_failed_state_unknown")
        );
        assert!(details["probeErrors"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v
                .as_str()
                .is_some_and(|s| s.contains("worktree_occupation_probe")))));

        fs::remove_file(&config_lock_path).expect("cleanup config.lock");
    });
}

#[test]
fn f1_r3_p1_04_post_checkout_cancel_enters_final_verification_and_reports_partial_write() {
    // 1) 纯函数验证创建命令取消三态分类
    let clean_cancel = classify_tracked_create_cancellation(
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedPresent(false),
        &FinalProbeState::ConfirmedPresent(false),
    );
    assert!(!clean_cancel.partial_write);
    assert!(!clean_cancel.state_unknown);
    assert_eq!(clean_cancel.reason, "branch_create_cancelled_no_changes");

    let unknown_cancel = classify_tracked_create_cancellation(
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ProbeFailed("config read failed".to_string()),
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedPresent(false),
        &FinalProbeState::ConfirmedPresent(false),
    );
    assert!(unknown_cancel.partial_write);
    assert!(unknown_cancel.state_unknown);
    assert_eq!(
        unknown_cancel.reason,
        "branch_create_cancelled_state_unknown"
    );

    // 2) 真实隔离 Git 测试：git checkout -b 已创建并切换分支，正在执行 post-checkout Hook 时收到取消
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r3-p1-04-cancel");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r3-p1-04-cancel-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R3-P1-04 cancel");

        let hooks_dir = handle.common_dir().join("hooks");
        fs::create_dir_all(&hooks_dir).expect("create hooks dir");
        let entered_flag = data_dir.path().join("post-checkout-entered.flag");
        let hook_path = hooks_dir.join("post-checkout");
        let flag_str = entered_flag.to_string_lossy().replace('\'', "'\"'\"'");
        fs::write(
            &hook_path,
            format!("#!/bin/sh\nprintf 'entered' > '{flag_str}'\nsleep 15\nexit 0\n"),
        )
        .expect("write blocking post-checkout hook");
        platform::set_executable_permissions(&hook_path).expect("chmod post-checkout");

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let flag_for_watcher = entered_flag.clone();
        let watcher = tokio::spawn(async move {
            for _ in 0..200 {
                if flag_for_watcher.exists() {
                    cancel_trigger.cancel();
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            cancel_trigger.cancel();
            false
        });

        let err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/r3-p1-04-hook-cancel".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-r3-p1-04-hook-cancel".to_string(),
                expected_state_version: snap0.state_version,
            },
            Some(&cancel),
        )
        .await
        .expect_err("cancel during post-checkout hook must return Cancelled with partialWrite");

        let observed_hook = watcher.await.expect("join watcher");
        assert!(
            observed_hook,
            "post-checkout hook must have entered before cancel"
        );
        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert!(local_branch_exists(&fx.repo, "feat/r3-p1-04-hook-cancel"));
        let details = err.details.as_ref().expect("details");
        assert_eq!(details["writeSucceeded"], serde_json::json!(true));
        assert_eq!(details["partialWrite"], serde_json::json!(true));
        assert_eq!(details["stateUnknown"], serde_json::json!(false));
        assert_eq!(details["branchExists"], serde_json::json!(true));
        assert_eq!(details["headChanged"], serde_json::json!(true));
        assert_eq!(
            details["reason"],
            serde_json::json!("branch_create_cancelled_partial_write")
        );
    });
}

#[test]
fn f1_r3_p1_04_post_write_probe_error_and_config_residue_classified_as_partial_write() {
    // 1) 纯函数验证：分支消失但配置残留 -> partial_write = true；探针失败 -> state_unknown = true + partial_write = true
    let residue_outcome = evaluate_post_write_tracking_verification(
        false, false, true, false, true, true, false, true, false,
    );
    assert!(!residue_outcome.verified_ok);
    assert!(residue_outcome.partial_write);
    assert!(!residue_outcome.state_unknown);
    assert_eq!(
        residue_outcome.reason,
        "post_write_tracking_verification_failed"
    );

    let probe_err_outcome = evaluate_post_write_tracking_verification(
        true, true, true, true, true, true, false, false, false,
    );
    assert!(!probe_err_outcome.verified_ok);
    assert!(probe_err_outcome.partial_write);
    assert!(probe_err_outcome.state_unknown);
    assert_eq!(
        probe_err_outcome.reason,
        "post_write_tracking_verification_state_unknown"
    );

    // 2) 真实隔离 Git 场景 A：分支在写配置中途被外部删除，但 remote/merge 配置仍残留 -> 必须标为 partialWrite=true
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r3-p1-04-residue");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r3-p1-04-residue-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R3-P1-04 residue");

        let env_state = fx.repo.env_state.clone();
        let repo_path = fx.repo.path().to_path_buf();
        let iso_envs = fx.repo.isolated_git_envs();
        let delete_branch_hook: BranchCreatePreWriteHook = Arc::new(move || {
            let out = build_isolated_test_git_cmd(
                &env_state,
                &repo_path,
                &["update-ref", "-d", "refs/heads/feat/vanished-with-cfg"],
                &iso_envs,
            )
            .output()
            .expect("delete newly created branch externally");
            assert!(out.status.success());
        });

        let err_res = branch_create_with_hooks(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/vanished-with-cfg".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p1-04-residue".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
            BranchCreateTestHooks {
                after_remote_config_hook: Some(delete_branch_hook),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("vanished branch with residual tracking config must fail verification");

        assert_eq!(err_res.code, AppErrorCode::StaleState);
        assert!(!local_branch_exists(&fx.repo, "feat/vanished-with-cfg"));
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.feat/vanished-with-cfg.remote"),
            vec!["origin".to_string()]
        );
        assert_eq!(
            probe_local_config_all(&fx.repo, "branch.feat/vanished-with-cfg.merge"),
            vec!["refs/heads/feature/login".to_string()]
        );
        let d_res = err_res.details.as_ref().expect("details");
        assert_eq!(d_res["branchExists"], serde_json::json!(false));
        assert_eq!(d_res["configResidue"], serde_json::json!(true));
        assert_eq!(d_res["partialWrite"], serde_json::json!(true));
        assert_eq!(d_res["writeSucceeded"], serde_json::json!(true));

        // 3) 真实隔离 Git 场景 B：写后核验前损坏远端松散引用（使写后探针失败而写后重扫仍可完成）->
        // 不得通过 await? 绕过，顶层必须直接返回 stateUnknown=true + partialWrite=true + probeErrors
        let fx2 = RemoteTrackingFixture::new("r3-p1-04-probe-err");
        let data_dir2 = ExclusiveTempDir::new_or_panic("turret-r3-p1-04-probe-err-data");
        let manager2 = fx2.repo.new_isolated_manager(data_dir2.path());
        let (handle2, snap2) = manager2
            .open_repo_handle(fx2.repo.path(), None)
            .await
            .expect("open repo for R3-P1-04 probe error");

        let loose_remote_ref_path = handle2
            .common_dir()
            .join("refs/remotes/origin/feature/login");
        let corrupt_ref_hook: BranchCreatePreWriteHook = Arc::new(move || {
            if let Some(parent) = loose_remote_ref_path.parent() {
                fs::create_dir_all(parent).expect("create remote ref parent");
            }
            fs::write(&loose_remote_ref_path, b"corrupt-non-hex-oid\n")
                .expect("corrupt loose remote ref");
        });

        let err_probe = branch_create_with_hooks(
            &handle2,
            BranchCreateRequest {
                repo_id: handle2.repo_id().to_string(),
                name: "feat/probe-boom".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p1-04-probe-err".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
            BranchCreateTestHooks {
                after_merge_config_hook: Some(corrupt_ref_hook),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err(
            "corrupt remote ref during post-write verification must fail with stateUnknown",
        );

        assert_eq!(err_probe.code, AppErrorCode::StaleState);
        let d_probe = err_probe.details.as_ref().expect("details");
        assert_eq!(d_probe["stateUnknown"], serde_json::json!(true));
        assert_eq!(d_probe["partialWrite"], serde_json::json!(true));
        assert_eq!(d_probe["writeSucceeded"], serde_json::json!(true));
        assert_eq!(
            d_probe["reason"],
            serde_json::json!("post_write_tracking_verification_state_unknown")
        );
        assert!(d_probe["probeErrors"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()));

        // 4) 真实隔离 Git 场景 C：写后核验前损坏 .git/config 导致写后探针与 RepoManager 重扫双重失败 ->
        // 顶层必须保留 writeSucceeded=true + needsRecovery=true，且 primaryDetails 保留 stateUnknown=true
        let fx3 = RemoteTrackingFixture::new("r3-p1-04-double-fail");
        let data_dir3 = ExclusiveTempDir::new_or_panic("turret-r3-p1-04-double-fail-data");
        let manager3 = fx3.repo.new_isolated_manager(data_dir3.path());
        let (handle3, snap3) = manager3
            .open_repo_handle(fx3.repo.path(), None)
            .await
            .expect("open repo for R3-P1-04 double failure");

        let cfg_path3 = handle3.common_dir().join("config");
        let corrupt_cfg_hook: BranchCreatePreWriteHook = Arc::new(move || {
            let mut raw = fs::read(&cfg_path3).expect("read config");
            raw.extend_from_slice(b"\n[broken_section\n");
            fs::write(&cfg_path3, raw).expect("corrupt config syntax");
        });

        let err_double = branch_create_with_hooks(
            &handle3,
            BranchCreateRequest {
                repo_id: handle3.repo_id().to_string(),
                name: "feat/probe-double-fail".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p1-04-double-fail".to_string(),
                expected_state_version: snap3.state_version,
            },
            None,
            BranchCreateTestHooks {
                after_merge_config_hook: Some(corrupt_cfg_hook),
                ..BranchCreateTestHooks::default()
            },
        )
        .await
        .expect_err("corrupt config during post-write verification must fail");

        assert_eq!(err_double.code, AppErrorCode::StaleState);
        let d_double = err_double.details.as_ref().expect("double failure details");
        assert_eq!(d_double["writeSucceeded"], serde_json::json!(true));
        assert_eq!(d_double["needsRecovery"], serde_json::json!(true));
        assert_eq!(
            d_double["primaryDetails"]["stateUnknown"],
            serde_json::json!(true)
        );
        assert_eq!(
            d_double["primaryDetails"]["partialWrite"],
            serde_json::json!(true)
        );
        assert_eq!(
            d_double["primaryDetails"]["reason"],
            serde_json::json!("post_write_tracking_verification_state_unknown")
        );
    });
}

#[test]
fn f1_r3_p1_05_show_ref_malformed_output_errors_and_upstream_probe_failure_marks_state_unknown() {
    // 1) show-ref --verify 退出码为 0 时的异常输出必须返回 Err（绝不返回 Ok(None) 伪装成引用不存在）
    assert!(parse_show_ref_verify_output("", "refs/heads/main").is_err());
    assert!(parse_show_ref_verify_output("   \n", "refs/heads/main").is_err());
    assert!(parse_show_ref_verify_output(
        "0123456789abcdef0123456789abcdef01234567",
        "refs/heads/main"
    )
    .is_err());
    assert!(
        parse_show_ref_verify_output("not-a-hex-oid refs/heads/main", "refs/heads/main").is_err()
    );
    assert!(parse_show_ref_verify_output(
        "0123456789abcdef0123456789abcdef01234567 refs/heads/other",
        "refs/heads/main"
    )
    .is_err());
    assert!(parse_show_ref_verify_output(
        "0123456789abcdef0123456789abcdef01234567 refs/heads/main\n0123456789abcdef0123456789abcdef01234567 refs/heads/main\n",
        "refs/heads/main"
    )
    .is_err());

    let sha1_oid = "0123456789ABCDEF0123456789abcdef01234567";
    assert_eq!(
        parse_show_ref_verify_output(&format!("{sha1_oid} refs/heads/main\n"), "refs/heads/main")
            .expect("valid sha1 output"),
        sha1_oid.to_ascii_lowercase()
    );
    let sha256_oid = "0123456789abcdef".repeat(4);
    assert_eq!(
        parse_show_ref_verify_output(
            &format!("{sha256_oid} refs/heads/main\n"),
            "refs/heads/main"
        )
        .expect("valid sha256 output"),
        sha256_oid
    );

    // 2) 非零退出仅精确缺失才判定为 ConfirmedAbsent
    assert!(is_show_ref_verify_confirmed_absent(
        Some(1),
        "",
        "refs/heads/topic"
    ));
    assert!(!is_show_ref_verify_confirmed_absent(
        Some(1),
        "fatal: unexpected error",
        "refs/heads/topic"
    ));
    assert!(is_show_ref_verify_confirmed_absent(
        Some(128),
        "fatal: 'refs/heads/topic' - not a valid ref\n",
        "refs/heads/topic"
    ));
    assert!(!is_show_ref_verify_confirmed_absent(
        Some(128),
        "fatal: not a git repository\n",
        "refs/heads/topic"
    ));

    // 3) upstream 探针失败必须纳入最终 state_unknown 判定，绝不误报 rolled_back
    let verdict_upstream_err = classify_final_tracking_failure(
        true,
        true,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ProbeFailed("for-each-ref upstream failed".to_string()),
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedAbsent,
        &FinalProbeState::ConfirmedPresent(false),
        &FinalProbeState::ConfirmedPresent(false),
        false,
    );
    assert!(verdict_upstream_err.state_unknown);
    assert!(verdict_upstream_err.partial_write);
    assert!(!verdict_upstream_err.rolled_back);
    assert_eq!(
        verdict_upstream_err.reason,
        "upstream_config_failed_state_unknown"
    );
}

#[test]
fn f1_r3_p2_01_reader_populates_trackable_branch_name_for_custom_refspec_direct_head() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("r3-p2-01");
        let bare_url = fx._bare_dir.path().to_string_lossy().into_owned();

        // 自定义 refspec 映射：远端 origin/feature 将 refs/heads/release/* 映射到 refs/remotes/origin/feature/*
        // 使 refs/remotes/origin/feature/HEAD 成为合法直接引用，对应远端源分支 refs/heads/release/HEAD
        fx.repo
            .git_ok(&["config", "--local", "remote.origin/feature.url", &bare_url]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "remote.origin/feature.fetch",
            "+refs/heads/release/*:refs/remotes/origin/feature/*",
        ]);
        // 避免默认 origin 通配符覆盖 origin/feature/* 造成重叠，聚焦验证自定义映射下的直接 HEAD
        fx.repo
            .git_ok(&["config", "--local", "--unset-all", "remote.origin.fetch"]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.origin.fetch",
            "^refs/heads/feature/*",
        ]);
        fx.repo.git_ok(&[
            "update-ref",
            "refs/remotes/origin/feature/HEAD",
            &fx.remote_feature_oid,
        ]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-r3-p2-01-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for R3-P2-01");

        let refs_snap = reader::list_refs_with_env(
            &handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &fx.repo.env_state,
        )
        .await
        .expect("list refs for R3-P2-01");

        // 真实符号引用 refs/remotes/origin/HEAD 仍被过滤隐藏
        assert!(!refs_snap
            .remote_branches
            .iter()
            .any(|e| e.full_name == "refs/remotes/origin/HEAD"));

        // 自定义映射下的合法直接引用 refs/remotes/origin/feature/HEAD 必须携带 remote_name 与 trackable_branch_name
        let custom_head = refs_snap
            .remote_branches
            .iter()
            .find(|e| e.full_name == "refs/remotes/origin/feature/HEAD")
            .expect("custom refspec direct HEAD must appear in remote_branches");
        assert_eq!(custom_head.remote_name.as_deref(), Some("origin/feature"));
        assert_eq!(
            custom_head.trackable_branch_name.as_deref(),
            Some("release/HEAD")
        );

        // 端到端跟踪创建：以推荐名 release/HEAD 跟踪 refs/remotes/origin/feature/HEAD 必须成功
        let created = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "release/HEAD".to_string(),
                start_point: Some("refs/remotes/origin/feature/HEAD".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-r3-p2-01-track".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("tracking custom refspec direct HEAD must succeed");

        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "release/HEAD").as_deref(),
            Some("refs/remotes/origin/feature/HEAD")
        );
        assert!(created.snapshot.state_version > snap0.state_version);
    });
}
