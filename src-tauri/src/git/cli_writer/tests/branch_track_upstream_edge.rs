//! F1 深度边界与竞态回归测试：
//! - P1-02：校验与写入之间外部修改远端引用 / 替换为符号引用时的防漂移屏障测试；
//! - P1-03：含 `/` 远端名、重叠远端（`team` + `team/sub`）、自定义与负向 fetch refspec、双检出路径 `.git/config.lock` 失败复核与安全回滚；
//! - P2-04：Unborn 空仓已有远端引用时创建跟踪分支；
//! - P2-07：过期版本、进行中冲突、被忽略文件防覆盖（`--no-overwrite-ignore`）与取消令牌回归。

use super::branch_track_upstream::{
    local_branch_exists, probe_branch_upstream_full_ref, probe_local_config_optional,
    RemoteTrackingFixture,
};
use super::*;

#[test]
fn f1_p1_02_blocks_external_remote_ref_drift_and_symref_swap_between_check_and_write() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("drift");

        // 创建另一个独立提交 `drifted_oid`，模拟校验后外部 Git 修改远端引用
        fx.repo.git_ok(&["checkout", "-b", "temp/drift-src"]);
        fx.repo
            .write_file("drifted.txt", b"drifted commit content\n");
        fx.repo.git_ok(&["add", "drifted.txt"]);
        fx.repo.git_ok(&["commit", "-m", "chore: drifted target"]);
        let drifted_oid = git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        fx.repo.git_ok(&["checkout", "main"]);
        fx.repo.git_ok(&["branch", "-D", "temp/drift-src"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-drift-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, _snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for P1-02 drift test");

        // 1) checkout_after_create = true 与 false 均在写前复核拦截外部修改远端引用指向
        for (idx, checkout_after_create) in [true, false].into_iter().enumerate() {
            fx.repo.git_ok(&[
                "update-ref",
                "refs/remotes/origin/feature/login",
                &fx.remote_feature_oid,
            ]);
            let snap = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh before drift hook");

            let env_state = fx.repo.env_state.clone();
            let repo_path = fx.repo.path().to_path_buf();
            let iso_envs = fx.repo.isolated_git_envs();
            let new_oid = drifted_oid.clone();
            let hook: BranchCreatePreWriteHook = Arc::new(move || {
                let out = build_isolated_test_git_cmd(
                    &env_state,
                    &repo_path,
                    &["update-ref", "refs/remotes/origin/feature/login", &new_oid],
                    &iso_envs,
                )
                .output()
                .expect("simulate external remote ref drift");
                assert!(out.status.success(), "external update-ref must succeed");
            });

            let branch_name = format!("feat/no-drift-{idx}");
            let err = branch_create_internal(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: branch_name.clone(),
                    start_point: Some("refs/remotes/origin/feature/login".to_string()),
                    checkout_after_create,
                    track_upstream: true,
                    operation_id: format!("op-p1-02-drift-{idx}"),
                    expected_state_version: snap.state_version,
                },
                None,
                Some(hook),
            )
            .await
            .expect_err("drifted remote ref between check and write must fail");

            assert_eq!(err.code, AppErrorCode::StaleState);
            let details = err
                .details
                .as_ref()
                .expect("drift error must carry details");
            assert_eq!(
                details["reason"],
                serde_json::json!("remote_ref_oid_drifted")
            );
            assert_eq!(
                details["expectedOid"],
                serde_json::json!(fx.remote_feature_oid)
            );
            assert_eq!(details["actualOid"], serde_json::json!(drifted_oid));
            assert!(
                !local_branch_exists(&fx.repo, &branch_name),
                "drifted case must not create local branch '{branch_name}'"
            );
            assert_eq!(
                git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/main"
            );
            assert_eq!(
                git_readonly_probe_stdout(&fx.repo, &["rev-parse", "HEAD"]).trim(),
                fx.main_oid
            );
        }

        // 2) 校验后、写入前外部把远端分支改为符号引用 -> 必须拒绝且不建分支
        fx.repo.git_ok(&[
            "update-ref",
            "refs/remotes/origin/feature/login",
            &fx.remote_feature_oid,
        ]);
        let snap_sym = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh before symref hook");
        let env_state = fx.repo.env_state.clone();
        let repo_path = fx.repo.path().to_path_buf();
        let iso_envs = fx.repo.isolated_git_envs();
        let sym_hook: BranchCreatePreWriteHook = Arc::new(move || {
            let out = build_isolated_test_git_cmd(
                &env_state,
                &repo_path,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/feature/login",
                    "refs/remotes/origin/main",
                ],
                &iso_envs,
            )
            .output()
            .expect("simulate external symref swap");
            assert!(out.status.success(), "external symbolic-ref must succeed");
        });

        let sym_err = branch_create_internal(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/no-symref-swap".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p1-02-sym-swap".to_string(),
                expected_state_version: snap_sym.state_version,
            },
            None,
            Some(sym_hook),
        )
        .await
        .expect_err("symref swap between check and write must fail");
        assert_eq!(sym_err.code, AppErrorCode::StaleState);
        assert_eq!(
            sym_err.details.as_ref().expect("details")["reason"],
            serde_json::json!("remote_ref_became_symbolic")
        );
        assert!(!local_branch_exists(&fx.repo, "feat/no-symref-swap"));
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/main"
        );
    });
}

#[test]
fn f1_p1_03_fetch_refspec_uniqueness_slash_remote_overlap_and_negative_refspecs() {
    // 1) 纯函数单测：空值重置、精确匹配、通配符、负向 refspec 与重叠歧义
    let raw_cfg = concat!(
        "remote.team.fetch\n+refs/heads/*:refs/remotes/team/*\0",
        "remote.team/sub.fetch\n+refs/heads/*:refs/remotes/team/sub/*\0",
        "remote.custom.fetch\n+refs/heads/old/*:refs/remotes/custom/old/*\0",
        "remote.custom.fetch\n\0",
        "remote.custom.fetch\n+refs/heads/release/*:refs/remotes/custom/rel/*\0",
        "remote.custom.fetch\n^refs/heads/release/secret\0",
    );
    let parsed = parse_remote_fetch_refspecs_from_config_null(raw_cfg.as_bytes());
    assert_eq!(
        parsed.get("custom").cloned().unwrap_or_default(),
        vec![
            "+refs/heads/release/*:refs/remotes/custom/rel/*".to_string(),
            "^refs/heads/release/secret".to_string(),
        ]
    );

    let remotes = vec![
        "team".to_string(),
        "team/sub".to_string(),
        "custom".to_string(),
    ];
    // 重叠远端 team 与 team/sub 同时映射 refs/remotes/team/sub/main -> 必须拒绝
    let overlap_err = resolve_unique_fetch_mapping("refs/remotes/team/sub/main", &remotes, &parsed)
        .expect_err("overlapping remotes must be rejected");
    assert_eq!(overlap_err.code, AppErrorCode::InvalidInput);

    // 负向 refspec 排除的分支 -> 0 映射拒绝
    let neg_err = resolve_unique_fetch_mapping("refs/remotes/custom/rel/secret", &remotes, &parsed)
        .expect_err("negative fetch refspec exclusion must be rejected");
    assert_eq!(neg_err.code, AppErrorCode::InvalidInput);

    // 自定义正向 refspec 唯一映射 -> 成功返回精确 (custom, refs/heads/release/v2)
    let custom_ok = resolve_unique_fetch_mapping("refs/remotes/custom/rel/v2", &remotes, &parsed)
        .expect("unique custom fetch refspec must succeed");
    assert_eq!(
        custom_ok,
        ("custom".to_string(), "refs/heads/release/v2".to_string())
    );

    // 2) 真实隔离 Git 集成验证：含 `/` 远端、重叠远端、自定义 fetch refspec 与负向排除
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("p1-03-refspec");
        let bare_url = fx._bare_dir.path().to_string_lossy().into_owned();

        // A) 单独的含 `/` 远端 `org/upstream` 无重叠 -> 正常建立上游跟踪
        fx.repo
            .git_ok(&["remote", "add", "org/upstream", &bare_url]);
        fx.repo.git_ok(&["fetch", "org/upstream"]);

        // B) 自定义 fetch refspec + 负向 refspec 远端 `custom`
        fx.repo.git_ok(&["remote", "add", "custom", &bare_url]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "remote.custom.fetch",
            "+refs/heads/feature/*:refs/remotes/custom/feat/*",
        ]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "--add",
            "remote.custom.fetch",
            "^refs/heads/feature/blocked",
        ]);
        fx.repo.git_ok(&["fetch", "custom"]);
        fx.repo.git_ok(&[
            "update-ref",
            "refs/remotes/custom/feat/blocked",
            &fx.remote_feature_oid,
        ]);

        // C) 重叠远端 `team` 与 `team/sub`（直接通过 local config 配置，真实复现既有仓库或手工配置的重叠 fetch refspec）
        fx.repo.git_ok(&["remote", "add", "team", &bare_url]);
        fx.repo
            .git_ok(&["config", "--local", "remote.team/sub.url", &bare_url]);
        fx.repo.git_ok(&[
            "config",
            "--local",
            "remote.team/sub.fetch",
            "+refs/heads/*:refs/remotes/team/sub/*",
        ]);
        fx.repo.git_ok(&["fetch", "team/sub"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-p1-03-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for P1-03 refspec test");

        // 验证 A：含 `/` 远端 `org/upstream` 成功
        let slash_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/from-slash-remote".to_string(),
                start_point: Some("refs/remotes/org/upstream/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p1-03-slash".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("unique slash remote must succeed");
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feat/from-slash-remote.remote")
                .as_deref(),
            Some("org/upstream")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feat/from-slash-remote.merge").as_deref(),
            Some("refs/heads/feature/login")
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feat/from-slash-remote").as_deref(),
            Some("refs/remotes/org/upstream/feature/login")
        );

        // 验证 B1：自定义 fetch refspec 命中 `refs/remotes/custom/feat/login` -> 精确映射到 `refs/heads/feature/login`
        let custom_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/from-custom-spec".to_string(),
                start_point: Some("refs/remotes/custom/feat/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p1-03-custom".to_string(),
                expected_state_version: slash_res.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("unique custom fetch refspec must succeed");
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feat/from-custom-spec.remote").as_deref(),
            Some("custom")
        );
        assert_eq!(
            probe_local_config_optional(&fx.repo, "branch.feat/from-custom-spec.merge").as_deref(),
            Some("refs/heads/feature/login")
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feat/from-custom-spec").as_deref(),
            Some("refs/remotes/custom/feat/login")
        );

        // 验证 B2：负向 refspec 排除的 `refs/remotes/custom/feat/blocked` -> 写前拒绝且不建分支
        let blocked_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/should-fail-neg".to_string(),
                start_point: Some("refs/remotes/custom/feat/blocked".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p1-03-neg".to_string(),
                expected_state_version: custom_res.snapshot.state_version,
            },
            None,
        )
        .await
        .expect_err("negatively excluded remote ref must be rejected");
        assert_eq!(blocked_err.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "feat/should-fail-neg"));

        // 验证 C：重叠远端 `team` + `team/sub` -> 写前直接拒绝，绝不建分支、不动工作区
        let overlap_real_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/overlap-rejected".to_string(),
                start_point: Some("refs/remotes/team/sub/main".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p1-03-overlap".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("overlapping remotes team & team/sub must fail before creating branch");
        assert_eq!(overlap_real_err.code, AppErrorCode::InvalidInput);
        assert!(!local_branch_exists(&fx.repo, "feat/overlap-rejected"));
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/main"
        );
    });
}

#[test]
fn f1_p1_03_config_lock_upstream_failure_handles_both_checkout_modes_honestly() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("config-lock");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-config-lock-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for config.lock test");

        // 放置外部 .git/config.lock（绝不可被删除）
        let config_lock_path = handle.git_dir().join("config.lock");
        std::fs::write(&config_lock_path, b"external-config-lock-sentinel")
            .expect("write external config.lock");

        // 1) checkout_after_create = false：未检出分支在上游配置失败时安全回滚，报告 ExternalLock 且不删锁
        let stay_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/config-lock-stay".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p1-03-cfglock-stay".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("config.lock must fail upstream config (checkout=false)");

        assert_eq!(stay_err.code, AppErrorCode::ExternalLock);
        assert!(
            config_lock_path.exists(),
            "external config.lock must never be deleted"
        );
        assert!(
            !local_branch_exists(&fx.repo, "feat/config-lock-stay"),
            "non-checkout branch must be safely rolled back when upstream config fails"
        );
        let stay_details = stay_err.details.as_ref().expect("stay error details");
        assert_eq!(stay_details["rolledBack"], serde_json::json!(true));
        assert_eq!(stay_details["partialWrite"], serde_json::json!(false));
        assert_eq!(stay_details["branchExists"], serde_json::json!(false));
        assert_eq!(stay_details["headChanged"], serde_json::json!(false));

        // 2) checkout_after_create = true：已创建并检出分支后配置上游遇 config.lock 失败，
        // 必须如实复核并上报部分写入事实（不掩盖、不删锁、不强毁工作区）
        let snap1 = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh before checkout config.lock test");
        let co_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/config-lock-co".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p1-03-cfglock-co".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
        )
        .await
        .expect_err("config.lock must fail upstream config (checkout=true)");

        assert_eq!(co_err.code, AppErrorCode::ExternalLock);
        assert!(
            config_lock_path.exists(),
            "external config.lock must never be deleted"
        );
        assert!(
            local_branch_exists(&fx.repo, "feat/config-lock-co"),
            "checked-out branch exists on disk and must be honestly reported"
        );
        assert_eq!(
            git_readonly_probe_stdout(&fx.repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/feat/config-lock-co"
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&fx.repo, "feat/config-lock-co"),
            None
        );
        let co_details = co_err.details.as_ref().expect("checkout error details");
        assert_eq!(co_details["writeSucceeded"], serde_json::json!(true));
        assert_eq!(co_details["partialWrite"], serde_json::json!(true));
        assert_eq!(co_details["upstreamConfigFailed"], serde_json::json!(true));
        assert_eq!(co_details["branchCreated"], serde_json::json!(true));
        assert_eq!(co_details["upstreamConfigured"], serde_json::json!(false));
        assert_eq!(co_details["headChanged"], serde_json::json!(true));
        assert!(
            co_err.message.contains("已创建并检出") && co_err.message.contains("请勿重复创建"),
            "error message must clearly report completed/failed steps: {}",
            co_err.message
        );

        std::fs::remove_file(&config_lock_path).expect("cleanup config.lock");
    });
}

#[test]
fn f1_p2_04_unborn_repo_with_fetched_remote_ref_can_create_tracking_branch() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx_seed = RemoteTrackingFixture::new("unborn-seed");
        let bare_url = fx_seed._bare_dir.path().to_string_lossy().into_owned();

        // 构造 Unborn 空仓并 fetch 远端分支
        let unborn = TempGitRepo::new("turret-f1-unborn-target", false);
        unborn.git_ok(&["remote", "add", "origin", &bare_url]);
        unborn.git_ok(&["fetch", "origin"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-unborn-data");
        let manager = unborn.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(unborn.path(), None)
            .await
            .expect("open unborn repo");
        assert_eq!(snap0.head_kind, HeadKind::Unborn);

        // 1) 不检出创建跟踪分支：保持 Unborn HEAD，同时建立本地跟踪分支
        let stay_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/unborn-stay".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-unborn-track-stay".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("unborn repo non-checkout tracking create must succeed");
        assert_eq!(stay_res.snapshot.head_kind, HeadKind::Unborn);
        assert_eq!(
            probe_branch_upstream_full_ref(&unborn, "feature/unborn-stay").as_deref(),
            Some("refs/remotes/origin/feature/login")
        );

        // 2) 创建并检出跟踪分支：退出 Unborn 进入 Normal 分支并正确设置上游
        let co_res = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feature/login".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-unborn-track-co".to_string(),
                expected_state_version: stay_res.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("unborn repo checkout tracking create must succeed");
        assert_eq!(co_res.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(
            co_res.snapshot.head_branch.as_deref(),
            Some("feature/login")
        );
        assert_eq!(
            co_res.snapshot.head_oid.as_deref(),
            Some(fx_seed.remote_feature_oid.as_str())
        );
        assert_eq!(
            probe_branch_upstream_full_ref(&unborn, "feature/login").as_deref(),
            Some("refs/remotes/origin/feature/login")
        );
    });
}

#[test]
fn f1_p2_07_tracking_mode_guards_stale_version_cancel_ignored_file_and_conflict() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = RemoteTrackingFixture::new("p2-07-guards");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-f1-p2-07-guards-data");
        let manager = fx.repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(fx.repo.path(), None)
            .await
            .expect("open repo for P2-07 guard regression");

        // 1) 过期版本号必须返回 StaleState 且不建分支
        fx.repo.write_file("bump.txt", b"bump state version\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("bump version");
        assert!(snap1.state_version > snap0.state_version);
        let stale_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/stale-rejected".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p2-07-stale".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect_err("stale expected_state_version must fail");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert!(!local_branch_exists(&fx.repo, "feat/stale-rejected"));
        std::fs::remove_file(fx.repo.path().join("bump.txt")).expect("cleanup bump.txt");

        // 2) 预先取消令牌必须返回 Cancelled 且不建分支
        let cancel = CancellationToken::new();
        cancel.cancel();
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh");
        let cancel_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/cancel-rejected".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: false,
                track_upstream: true,
                operation_id: "op-p2-07-cancel".to_string(),
                expected_state_version: snap2.state_version,
            },
            Some(&cancel),
        )
        .await
        .expect_err("cancelled token must abort tracking branch create");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert!(!local_branch_exists(&fx.repo, "feat/cancel-rejected"));

        // 3) 被 .gitignore 忽略的本地文件（与远端 feature/login 中的 login.txt 同名）必须受 --no-overwrite-ignore 保护
        fx.repo.write_file(".gitignore", b"login.txt\n");
        let ignored_bytes = b"precious ignored local login.txt\n";
        fx.repo.write_file("login.txt", ignored_bytes);
        let snap_ign = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh ignored");
        let ign_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/ignore-guard".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p2-07-ignore".to_string(),
                expected_state_version: snap_ign.state_version,
            },
            None,
        )
        .await
        .expect_err("ignored file collision must be blocked by --no-overwrite-ignore");
        assert_eq!(ign_err.code, AppErrorCode::RepoConflict);
        assert!(!local_branch_exists(&fx.repo, "feat/ignore-guard"));
        assert_eq!(fx.repo.read_file("login.txt"), ignored_bytes);
        std::fs::remove_file(fx.repo.path().join(".gitignore")).expect("cleanup .gitignore");
        std::fs::remove_file(fx.repo.path().join("login.txt")).expect("cleanup login.txt");

        // 4) 进行中合并冲突状态禁止 checkout_after_create = true 创建跟踪分支
        fx.repo.git_ok(&["checkout", "-b", "conflict/side"]);
        fx.repo.write_file("tracked.txt", b"side conflict line\n");
        fx.repo.git_ok(&["add", "tracked.txt"]);
        fx.repo.git_ok(&["commit", "-m", "chore: side change"]);
        fx.repo.git_ok(&["checkout", "main"]);
        fx.repo.write_file("tracked.txt", b"main conflict line\n");
        fx.repo.git_ok(&["add", "tracked.txt"]);
        fx.repo.git_ok(&["commit", "-m", "chore: main change"]);
        let merge_out = fx.repo.git_raw(&["merge", "conflict/side"]);
        assert!(!merge_out.status.success(), "merge must produce conflict");

        let snap_conflict = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh conflict");
        assert_eq!(snap_conflict.operation_kind, RepoOperationKind::Merging);
        assert!(snap_conflict.conflict_count > 0);
        let conflict_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/conflict-blocked".to_string(),
                start_point: Some("refs/remotes/origin/feature/login".to_string()),
                checkout_after_create: true,
                track_upstream: true,
                operation_id: "op-p2-07-conflict".to_string(),
                expected_state_version: snap_conflict.state_version,
            },
            None,
        )
        .await
        .expect_err("in-progress merge conflict must block checkout tracking create");
        assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
        assert!(!local_branch_exists(&fx.repo, "feat/conflict-blocked"));
    });
}
