//! M1.2 Wave 4A 第 2 轮（Remotes）精准回归测试：
//! 覆盖 `W4A-R1-P0-01`、`W4A-R1-P1-01`、`W4A-R1-P1-02`、`W4A-R1-P1-03`、`W4A-R1-P1-04`、
//! `W4A-R1-P1-05`、`W4A-R1-P1-06`、`W4A-R1-P1-07` 与 `W4A-R1-P1-16`（Remotes 本地写 pre-spawn 守卫）。

use super::*;

#[test]
fn r2_p0_01_prune_rejects_tag_and_cross_remote_fetch_refspecs() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p0-01-prune");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "other", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["push", "other", "main"]);
    fx.git_ok_in(&fx.work_repo, &["fetch", "origin"]);
    fx.git_ok_in(&fx.work_repo, &["fetch", "other"]);
    // 创建尚未推送到 origin 的本地附注标签，若 Prune 放行 `+refs/tags/*:refs/tags/*` 将会被 Git 删除
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "tag",
            "-a",
            "v-unpushed-local",
            "-m",
            "must never be pruned",
            &head_oid,
        ],
    );
    let local_tag_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-unpushed-local"]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 添加显式标签 fetch refspec：`+refs/tags/*:refs/tags/*`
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
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot");
        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let origin_fp1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        let err_tag_refspec = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp1,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-01-tag-refspec".to_string(),
                expected_state_version: snap1.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("prune with tag fetch refspec must be rejected");
        assert_eq!(err_tag_refspec.code, AppErrorCode::InvalidInput);
        // 核验未发布本地标签 100% 完好
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-unpushed-local"]),
            local_tag_oid
        );

        // 2. 改为跨远端 fetch refspec：`+refs/heads/*:refs/remotes/other/*`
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
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/other/*",
            ],
        );
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 2");
        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 2");
        let origin_fp2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        let err_cross = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp2,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-01-cross-remote".to_string(),
                expected_state_version: snap2.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("prune with cross-remote fetch refspec must be rejected");
        assert_eq!(err_cross.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/remotes/other/main"]),
            head_oid
        );

        // 3. 恢复标准 refspec，再在本地配置添加嵌套远端 `origin/feature`（兼容 Git 2.40–2.54），Prune `origin` 必须拒绝保护重叠命名空间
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
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "remote.origin/feature.url", &bare_b_url],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "remote.origin/feature.fetch",
                "+refs/heads/*:refs/remotes/origin/feature/*",
            ],
        );
        fx.git_ok_in(&fx.work_repo, &["fetch", "origin/feature"]);
        let snap3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 3");
        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 3");
        let origin_fp3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        let err_nested = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: origin_fp3,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p0-01-nested".to_string(),
                expected_state_version: snap3.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("prune with overlapping nested remote must be rejected");
        assert_eq!(err_nested.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["rev-parse", "refs/remotes/origin/feature/main"]
            ),
            head_oid
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_01_remote_config_fingerprint_rejects_stale_confirmations() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-01-fp");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "-u", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["fetch", "origin"]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list0 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 0");
        let stale_fp = list0
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();
        assert_eq!(stale_fp.len(), 64);

        // 外部修改 remote.origin.fetch（仅改配置，不触发 HEAD/Index 变更）
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/main:refs/remotes/origin/main",
            ],
        );
        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let fresh_fp = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();
        assert_ne!(
            stale_fp, fresh_fp,
            "modifying fetch refspec must rotate configFingerprint"
        );

        let snap_now = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot");

        // 四个写/清理操作全部必须拒绝旧指纹并返回 StaleState
        let set_err = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_b_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: stale_fp.clone(),
                operation_id: "op-r2-p1-01-set".to_string(),
                expected_state_version: snap_now.state_version,
            },
        )
        .await
        .expect_err("stale fingerprint on set_url must fail");
        assert_eq!(set_err.code, AppErrorCode::StaleState);

        let ren_err = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "origin".to_string(),
                new_name: "primary".to_string(),
                expected_config_fingerprint: stale_fp.clone(),
                operation_id: "op-r2-p1-01-rename".to_string(),
                expected_state_version: snap_now.state_version,
            },
        )
        .await
        .expect_err("stale fingerprint on rename must fail");
        assert_eq!(ren_err.code, AppErrorCode::StaleState);

        let del_err = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: stale_fp.clone(),
                operation_id: "op-r2-p1-01-delete".to_string(),
                expected_state_version: snap_now.state_version,
            },
        )
        .await
        .expect_err("stale fingerprint on delete must fail");
        assert_eq!(del_err.code, AppErrorCode::StaleState);

        let prune_err = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: stale_fp,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-01-prune".to_string(),
                expected_state_version: snap_now.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("stale fingerprint on prune must fail");
        assert_eq!(prune_err.code, AppErrorCode::StaleState);

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_02_nested_remote_tracking_attribution_and_rename_delete_isolation() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-02-nested");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let commit_b = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);
    let commit_a = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD~1"]);

    // 构造嵌套远端 `origin` 与 `origin/feature`（直接写 git config 兼容 Git 2.40–2.54）：
    // - `origin` 映射 `+refs/heads/*:refs/remotes/origin/*`
    // - `origin/feature` 仅映射 `+refs/heads/main:refs/remotes/origin/feature/main`
    // 因此 `refs/remotes/origin/feature/only-on-origin` 按有效 fetch refspec 明确属于 `origin` 而非 `origin/feature`！
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "remote.origin/feature.url", &bare_b_url],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "remote.origin/feature.fetch",
            "+refs/heads/main:refs/remotes/origin/feature/main",
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["update-ref", "refs/remotes/origin/main", &commit_b],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "update-ref",
            "refs/remotes/origin/feature/only-on-origin",
            &commit_a,
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["update-ref", "refs/remotes/origin/feature/main", &commit_b],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let orig = list
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");
        let nested = list
            .remotes
            .iter()
            .find(|r| r.name == "origin/feature")
            .expect("origin/feature");

        // 核心归属断言：`origin/feature/only-on-origin` 归属 `origin`，绝不按最长前缀误归属 `origin/feature`
        assert!(
            orig.tracking_branches
                .contains(&"origin/feature/only-on-origin".to_string()),
            "origin must own origin/feature/only-on-origin via effective fetch refspec, got {:?}",
            orig.tracking_branches
        );
        assert!(
            !nested
                .tracking_branches
                .contains(&"origin/feature/only-on-origin".to_string()),
            "origin/feature must not claim origin/feature/only-on-origin"
        );
        assert_eq!(
            nested.tracking_branches,
            vec!["origin/feature/main".to_string()]
        );

        // 重叠命名空间时 Rename 与 Delete `origin` 必须被拦截，保护 `origin/feature` 不受牵连
        let ren_err = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "origin".to_string(),
                new_name: "primary".to_string(),
                expected_config_fingerprint: orig.config_fingerprint.clone(),
                operation_id: "op-r2-p1-02-ren-overlap".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect_err("rename overlapping parent remote must be rejected");
        assert_eq!(ren_err.code, AppErrorCode::InvalidInput);

        let snap_before_del_overlap = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before delete overlap");
        let del_err = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: orig.config_fingerprint.clone(),
                operation_id: "op-r2-p1-02-del-overlap".to_string(),
                expected_state_version: snap_before_del_overlap.state_version,
            },
        )
        .await
        .expect_err("delete overlapping parent remote must be rejected");
        assert_eq!(del_err.code, AppErrorCode::InvalidInput);
        // `origin/feature/main` 纹丝不动
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["rev-parse", "refs/remotes/origin/feature/main"]
            ),
            commit_b
        );

        // 卸载重叠子远端 `origin/feature` 后，校验实际删除差值仅来自前后真实 ref 差异
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--remove-section", "remote.origin/feature"],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &["update-ref", "-d", "refs/remotes/origin/feature/main"],
        );
        let snap_clean = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after removing nested");
        let list_clean = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes clean");
        let orig_clean = list_clean
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin clean");

        let del_ok = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: orig_clean.config_fingerprint.clone(),
                operation_id: "op-r2-p1-02-del-clean".to_string(),
                expected_state_version: snap_clean.state_version,
            },
        )
        .await
        .expect("delete isolated origin");
        assert!(del_ok
            .removed_tracking_branches
            .contains(&"origin/main".to_string()));
        assert!(fx
            .git_readonly_stdout_in(&fx.work_repo, &["for-each-ref", "refs/remotes/origin"])
            .is_empty());

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_03_push_instead_of_effective_push_url_inherited_consistency() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-03-pushinsteadof");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    // 仅设置 Fetch URL = bare_a（无显式 pushurl），并配置 url.<bare_b>.pushInsteadOf = <bare_a>
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            &format!("url.{bare_b_url}.pushInsteadOf"),
            &bare_a_url,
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

        let list = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes with pushInsteadOf");
        let origin = list
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");
        assert!(origin.push_url_inherited);
        assert_eq!(origin.fetch_urls, vec![bare_a_url.clone()]);
        assert_eq!(
            origin.push_urls,
            vec![bare_b_url.clone()],
            "inherited Push URL must reflect url.<base>.pushInsteadOf rewrite"
        );

        // 用前端展示的有效 Push URL（bare_b）作为 expectedPushUrl 设置显式 Push URL -> 绝不误报漂移
        let set_resp = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: Some(bare_b_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin.config_fingerprint.clone(),
                operation_id: "op-r2-p1-03-set-explicit".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("set explicit push url with pushInsteadOf expectedPushUrl");
        let updated = set_resp
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("updated origin");
        assert!(!updated.push_url_inherited);
        assert_eq!(updated.push_urls, vec![bare_c_url]);

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_04_multivalue_url_source_and_entry_id_disambiguation() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-04-multivalue");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    // 场景 A：include.path 提供 Push URL A（不可编辑），本地 `.git/config` 提供 Push URL B（可编辑）
    let included_cfg = fx.root.path().join("included-remote.gitconfig");
    let escaped_a = bare_a_url.replace('\\', "\\\\");
    fs::write(
        &included_cfg,
        format!("[remote \"origin\"]\n\tpushurl = {escaped_a}\n"),
    )
    .expect("write included config");
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "include.path",
            &included_cfg.to_string_lossy(),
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

    // 场景 B：两条凭据不同但脱敏展示完全相同的本地 Fetch URL
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "remote",
            "add",
            "dupcred",
            "https://alice:pw_first_111@git.example.invalid/org/repo.git",
        ],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "remote.dupcred.url",
            "https://bob:pw_second_222@git.example.invalid/org/repo.git",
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

        let list = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let origin = list
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");
        assert_eq!(origin.push_url_entries.len(), 2);
        let inc_entry = origin
            .push_url_entries
            .iter()
            .find(|e| !e.editable)
            .expect("included non-editable entry");
        assert_eq!(inc_entry.source_scope, "included");
        let local_entry = origin
            .push_url_entries
            .iter()
            .find(|e| e.editable)
            .expect("local editable entry");
        assert_eq!(local_entry.source_scope, "local");

        // 1. 尝试编辑 include 来源的 Push URL A（无论传 entryId 还是传 expectedPushUrl）必须拒绝，且本地 B 绝不能被误改！
        let err_inc_id = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: Some(inc_entry.entry_id.clone()),
                expected_config_fingerprint: origin.config_fingerprint.clone(),
                operation_id: "op-r2-p1-04-edit-inc-id".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect_err("editing included pushurl by entryId must fail");
        assert_eq!(err_inc_id.code, AppErrorCode::InvalidInput);

        let snap_after_inc_id = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot after edit-inc-id");
        let err_inc_val = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin.config_fingerprint.clone(),
                operation_id: "op-r2-p1-04-edit-inc-val".to_string(),
                expected_state_version: snap_after_inc_id.state_version,
            },
        )
        .await
        .expect_err("editing included pushurl by expectedPushUrl must fail");
        assert_eq!(err_inc_val.code, AppErrorCode::InvalidInput);
        // 核验本地 B 依然未被误替换
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &[
                    "config",
                    "--local",
                    "--no-includes",
                    "--get-all",
                    "remote.origin.pushurl"
                ]
            ),
            bare_b_url
        );

        // 2. 使用本地条目 B 的 `entryId` 精准替换为 bare_c：保留 included A，只更新本地 B
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 1");
        let ok_local = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: Some(local_entry.entry_id.clone()),
                expected_config_fingerprint: origin.config_fingerprint.clone(),
                operation_id: "op-r2-p1-04-edit-local-ok".to_string(),
                expected_state_version: snap1.state_version,
            },
        )
        .await
        .expect("edit local pushurl entry by entryId");
        let origin_after = ok_local
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin after");
        assert_eq!(origin_after.push_urls.len(), 2);
        assert!(origin_after.push_urls.contains(&bare_a_url));
        assert!(origin_after.push_urls.contains(&bare_c_url));

        // 3. 两条不同凭据但脱敏展示相同的 URL：不带 entryId 按脱敏展示值编辑必须因歧义拒绝；带第二条 entryId 精准替换第二条
        let dup = ok_local
            .remotes
            .iter()
            .find(|r| r.name == "dupcred")
            .expect("dupcred");
        assert_eq!(dup.fetch_url_entries.len(), 2);
        assert_eq!(
            dup.fetch_url_entries[0].display_url,
            dup.fetch_url_entries[1].display_url
        );
        assert_ne!(
            dup.fetch_url_entries[0].entry_id,
            dup.fetch_url_entries[1].entry_id
        );

        let ambig_err = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "dupcred".to_string(),
                fetch_url: Some("https://git.example.invalid/org/clean.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(dup.fetch_url_entries[0].display_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: dup.config_fingerprint.clone(),
                operation_id: "op-r2-p1-04-ambig".to_string(),
                expected_state_version: ok_local.snapshot.state_version,
            },
        )
        .await
        .expect_err("ambiguous redacted display URL must be rejected");
        assert_eq!(ambig_err.code, AppErrorCode::InvalidInput);

        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 2");
        let disambig_ok = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "dupcred".to_string(),
                fetch_url: Some("https://git.example.invalid/org/clean.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: Some(dup.fetch_url_entries[1].entry_id.clone()),
                target_push_url_entry_id: None,
                expected_config_fingerprint: dup.config_fingerprint.clone(),
                operation_id: "op-r2-p1-04-disambig-ok".to_string(),
                expected_state_version: snap2.state_version,
            },
        )
        .await
        .expect("replace second credentialed URL by entryId");
        let raw_after = fx.git_readonly_stdout_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--no-includes",
                "--get-all",
                "remote.dupcred.url",
            ],
        );
        let raw_lines: Vec<&str> = raw_after.lines().collect();
        assert_eq!(
            raw_lines,
            vec![
                "https://alice:pw_first_111@git.example.invalid/org/repo.git",
                "https://git.example.invalid/org/clean.git",
            ]
        );
        assert!(disambig_ok.snapshot.state_version >= snap2.state_version);

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_05_unified_url_and_sync_diagnostic_redaction() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-05-redact");
    let secret_url = "https://git.example.invalid/org/repo.git?sig=secret_sig_777&auth=secret_auth_888&sas=secret_sas_999";
    let scp_secret = "alice:scp_secret_666@git.example.invalid:org/repo.git?sig=scp_sig_555";
    let missing_with_query = format!(
        "file://{}/missing-repo.git?sig=file_sig_444&auth=file_auth_333&sas=file_sas_222",
        fx.root.path().to_string_lossy().replace('\\', "/")
    );
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "qsecret", secret_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "scpsec", scp_secret]);
    fx.git_ok_in(
        &fx.work_repo,
        &["remote", "add", "deadq", &missing_with_query],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 列表整包 JSON 序列化零泄露
        let list = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes");
        let list_json = serde_json::to_string(&list).expect("serialize remote list");
        for secret in [
            "secret_sig_777",
            "secret_auth_888",
            "secret_sas_999",
            "scp_secret_666",
            "scp_sig_555",
            "file_sig_444",
            "file_auth_333",
            "file_sas_222",
        ] {
            assert!(
                !list_json.contains(secret),
                "list response leaked secret '{secret}': {list_json}"
            );
        }

        // 2. 同步 Prune 失败输出与流帧零泄露
        let deadq = list
            .remotes
            .iter()
            .find(|r| r.name == "deadq")
            .expect("deadq");
        let frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let sink = Arc::clone(&frames);
        let err = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "deadq".to_string(),
                expected_config_fingerprint: deadq.config_fingerprint.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-05-prune-redact".to_string(),
                expected_state_version: snap0.state_version,
            },
            move |f| sink.lock().unwrap().push(f),
        )
        .await
        .expect_err("pruning missing file remote with secret query must fail");
        let err_json = serde_json::to_string(&err).expect("serialize error");
        let frames_json =
            serde_json::to_string(&*frames.lock().unwrap()).expect("serialize frames");
        for secret in ["file_sig_444", "file_auth_333", "file_sas_222"] {
            assert!(
                !err_json.contains(secret),
                "prune error leaked secret '{secret}': {err_json}"
            );
            assert!(
                !frames_json.contains(secret),
                "prune frames leaked secret '{secret}': {frames_json}"
            );
        }

        // 3. 正常无密码 SSH/SCP 地址保持原样且可正常新增与编辑
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot");
        let add_ssh = commands::repo_remote_add_in_state(
            &state,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "clean-ssh".to_string(),
                fetch_url: "git@github.com:org/repo.git".to_string(),
                push_url: Some("ssh://git@github.com/org/repo-push.git".to_string()),
                operation_id: "op-r2-p1-05-add-ssh".to_string(),
                expected_state_version: snap1.state_version,
            },
        )
        .await
        .expect("normal passwordless SSH/SCP remote must remain editable");
        let clean_entry = add_ssh
            .remotes
            .iter()
            .find(|r| r.name == "clean-ssh")
            .expect("clean-ssh");
        assert!(!clean_entry.has_redacted_credentials);
        assert_eq!(
            clean_entry.fetch_urls,
            vec!["git@github.com:org/repo.git".to_string()]
        );
        assert_eq!(
            clean_entry.push_urls,
            vec!["ssh://git@github.com/org/repo-push.git".to_string()]
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_06_multi_step_add_and_set_url_cancel_minimal_rollback() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-06-rollback");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    // 预置已存在的孤立 tracking ref 与分支上游关联，验证 `remote_add` 回滚绝不误删它们！
    fx.git_ok_in(
        &fx.work_repo,
        &["update-ref", "refs/remotes/staged/main", &head_oid],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "branch.keepme.remote", "staged"],
    );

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

        // 1. `remote_add` 第一步完成后、第二步写 pushurl 前取消：独立补偿必须成功清理 remote.staged.* 且保留既有 tracking ref 与 branch.keepme.remote
        let cancel_add = CancellationToken::new();
        let cancel_add_hook = cancel_add.clone();
        let add_err = remote_add_for_session_with_hooks(
            &handle,
            &session,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "staged".to_string(),
                fetch_url: bare_a_url.clone(),
                push_url: Some(bare_b_url.clone()),
                operation_id: "op-r2-p1-06-add-cancel".to_string(),
                expected_state_version: snap0.state_version,
            },
            Some(&cancel_add),
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    cancel_add_hook.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("cancelled multi-step remote_add must fail with Cancelled");
        assert_eq!(add_err.code, AppErrorCode::Cancelled);
        let details = add_err.details.as_ref().expect("rollback details");
        assert_eq!(details["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(details["rollbackSucceeded"], serde_json::json!(true));
        // 核验远端配置已清除，但预置 tracking ref 与 branch.keepme.remote 完好！
        assert!(
            !fx.git_readonly_in(&fx.work_repo, &["config", "--local", "--get", "remote.staged.url"])
                .status
                .success()
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/remotes/staged/main"]),
            head_oid
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["config", "--local", "--get", "branch.keepme.remote"]
            ),
            "staged"
        );

        // 2. 双步 `remote_set_url`（同时改 Fetch 和 Push）在第一步完成后取消：独立补偿必须把 Fetch 精确回滚至原值
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 1");
        let add_dual = commands::repo_remote_add_in_state(
            &state,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "dual".to_string(),
                fetch_url: bare_a_url.clone(),
                push_url: Some(bare_b_url.clone()),
                operation_id: "op-r2-p1-06-add-dual".to_string(),
                expected_state_version: snap1.state_version,
            },
        )
        .await
        .expect("add dual remote");
        let dual_fp = add_dual
            .remotes
            .iter()
            .find(|r| r.name == "dual")
            .expect("dual")
            .config_fingerprint
            .clone();

        let cancel_set = CancellationToken::new();
        let cancel_set_hook = cancel_set.clone();
        let set_err = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "dual".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_a_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: Some(bare_b_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: dual_fp,
                operation_id: "op-r2-p1-06-set-cancel".to_string(),
                expected_state_version: add_dual.snapshot.state_version,
            },
            Some(&cancel_set),
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    cancel_set_hook.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("cancelled multi-step remote_set_url must fail with Cancelled");
        assert_eq!(set_err.code, AppErrorCode::Cancelled);
        let set_details = set_err.details.as_ref().expect("set rollback details");
        assert_eq!(set_details["rollbackSucceeded"], serde_json::json!(true));
        // 核验 Fetch URL 已回滚为原值 bare_a，Push URL 保持 bare_b
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["config", "--local", "--get", "remote.dual.url"]
            ),
            bare_a_url
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["config", "--local", "--get", "remote.dual.pushurl"]
            ),
            bare_b_url
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_07_post_write_metadata_refresh_failure_preserves_outcome() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-07-refresh");
    let bare_a_url = fx.bare_a_url();

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["checkout", "-b", "stale-one"]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "stale-one"]);
    fx.git_ok_in(&fx.work_repo, &["checkout", "main"]);
    fx.git_ok_in(&fx.work_repo, &["branch", "-D", "stale-one"]);
    fx.git_ok_in(&fx.work_repo, &["fetch", "origin"]);
    fx.git_ok_in(&fx.bare_a, &["branch", "-D", "stale-one"]);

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

        let list0 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 0");
        let orig_fp = list0
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        // 1. Prune 写后元数据复读失败：绝不能把 origin/main 误报为已清理，必须标记 unknown 与 refreshFailed
        let prune_resp = remote_prune_for_session_with_hooks(
            &handle,
            &session,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: orig_fp,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-07-prune-meta-fail".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
            &[],
            None,
            RemotePruneTestHooks {
                inject_post_write_metadata_read_error: Some(
                    "simulated prune post-write metadata read failure".to_string(),
                ),
                ..Default::default()
            },
        )
        .await
        .expect("prune must preserve confirmed write success when post-write metadata read fails");
        assert!(prune_resp.pruned_tracking_branches.is_empty());
        assert!(prune_resp.pruned_tracking_branches_unknown);
        assert!(prune_resp.refresh_failed);
        assert!(prune_resp.refresh_error.is_some());
        // 核验真实磁盘上仅清理了 stale-one，origin/main 保留
        assert!(fx
            .git_readonly_in(&fx.work_repo, &["rev-parse", "refs/remotes/origin/main"])
            .status
            .success());
        assert!(!fx
            .git_readonly_in(
                &fx.work_repo,
                &["rev-parse", "refs/remotes/origin/stale-one"]
            )
            .status
            .success());

        // 2. `remote_add` 写后元数据复读失败：保留已确认写入成功与 `refresh_failed = true`
        let add_resp = remote_add_for_session_with_hooks(
            &handle,
            &session,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "fresh-ok".to_string(),
                fetch_url: fx.bare_b_url(),
                push_url: None,
                operation_id: "op-r2-p1-07-add-meta-fail".to_string(),
                expected_state_version: prune_resp.snapshot.state_version,
            },
            None,
            RemoteWriteTestHooks {
                inject_post_write_metadata_read_error: Some(
                    "simulated add post-write metadata read failure".to_string(),
                ),
                ..Default::default()
            },
        )
        .await
        .expect("remote_add must preserve confirmed write success on metadata refresh failure");
        assert_eq!(add_resp.affected_remote_name, "fresh-ok");
        assert!(add_resp.refresh_failed);
        assert!(add_resp.refresh_error.is_some());
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["remote", "get-url", "fresh-ok"]),
            fx.bare_b_url()
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

#[test]
fn r2_p1_16_remotes_local_writes_enforce_pre_spawn_session_and_lock_guard() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r2-p1-16-rem-guard");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);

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

        // 1. 探针完成后、主写子进程启动前突然出现外部 `.git/index.lock` -> 必须被 pre-spawn 守卫拦截
        let lock_for_hook = index_lock.clone();
        let add_lock_err = remote_add_for_session_with_hooks(
            &handle,
            &session,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "blocked-by-lock".to_string(),
                fetch_url: bare_b_url.clone(),
                push_url: None,
                operation_id: "op-r2-p1-16-add-lock".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
            RemoteWriteTestHooks {
                before_primary_write_spawn: Some(Box::new(move || {
                    fs::write(&lock_for_hook, b"external lock").expect("create index.lock");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("external index.lock created before spawn must block remote_add");
        assert_eq!(add_lock_err.code, AppErrorCode::ExternalLock);
        let _ = fs::remove_file(&index_lock);
        assert!(
            !fx.git_readonly_in(&fx.work_repo, &["remote", "get-url", "blocked-by-lock"])
                .status
                .success()
        );

        // 2. 探针完成后、主写子进程启动前会话被关闭 -> `remote_set_url` 必须被 pre-spawn 会话许可拦截，零配置改动
        let snap1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot 1");
        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let orig_fp = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin")
            .config_fingerprint
            .clone();

        let mgr_for_hook = Arc::clone(&state.repo_manager);
        let repo_id_for_hook = repo_id.clone();
        let set_closed_err = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_b_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: orig_fp,
                operation_id: "op-r2-p1-16-set-session-closed".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
            RemoteWriteTestHooks {
                before_primary_write_spawn: Some(Box::new(move || {
                    let _ = mgr_for_hook.close_repo_session(&repo_id_for_hook);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("closed session before spawn must block remote_set_url");
        assert_eq!(set_closed_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["remote", "get-url", "origin"]),
            bare_a_url
        );
    });
}
