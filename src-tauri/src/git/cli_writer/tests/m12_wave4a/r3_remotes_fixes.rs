//! M1.2 Wave 4A 第 3 轮（Remotes）精准双 bare 远端与单元回归测试：
//! 覆盖 `W4A-R1-P0-01`、`W4A-R1-P1-01`、`W4A-R1-P1-04`、`W4A-R1-P1-06`、`W4A-R1-P1-16`（补偿守卫）与 `W4A-R2-P1-01`。

use super::*;

/// W4A-R1-P0-01：空 `remote.<name>.fetch =` 绝不清空前序 fetch refspec；
/// 前置标签映射 / 跨远端映射后跟空 fetch 再跟标准映射时，Prune 必须拒绝并保护未发布本地标签与其他远端追踪引用。
#[test]
fn r3_p0_01_empty_fetch_refspec_preserves_prior_mappings_and_blocks_prune() {
    // 1. 单元验证：解析空 fetch 项时严禁清空前序映射
    let raw_null = b"remote.origin.fetch\n+refs/tags/*:refs/tags/*\0remote.origin.fetch\n\0remote.origin.fetch\n+refs/heads/*:refs/remotes/origin/*\0";
    let parsed = parse_remote_fetch_refspecs_from_config_null(raw_null);
    assert_eq!(
        parsed.get("origin").cloned().unwrap_or_default(),
        vec![
            "+refs/tags/*:refs/tags/*".to_string(),
            String::new(),
            "+refs/heads/*:refs/remotes/origin/*".to_string(),
        ],
        "empty remote.<name>.fetch must NEVER clear prior fetch refspecs"
    );

    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p0-01-empty-fetch");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let head_oid = fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "HEAD"]);

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "other", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["push", "origin", "main"]);
    fx.git_ok_in(&fx.work_repo, &["push", "other", "main"]);
    fx.git_ok_in(&fx.work_repo, &["fetch", "origin"]);
    fx.git_ok_in(&fx.work_repo, &["fetch", "other"]);

    // 创建未推送本地标签，若 Prune 放行前置标签映射将导致本地标签误删
    fx.git_ok_in(
        &fx.work_repo,
        &["tag", "-a", "v-unpushed-r3", "-m", "must survive", &head_oid],
    );
    let local_tag_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-unpushed-r3"]);
    let other_tracking_oid =
        fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/remotes/other/main"]);

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        // 场景 A：前置标签映射 + 空 fetch + 标准映射
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/tags/*:refs/tags/*",
            ],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--add", "remote.origin.fetch", ""],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );

        let snap_a = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snap_a");
        let list_a = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes A");
        let fp_a = list_a
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin A")
            .config_fingerprint
            .clone();

        let err_a = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: fp_a,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p0-01-tag-before-empty".to_string(),
                expected_state_version: snap_a.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("prune must reject tag mapping followed by empty fetch");
        assert_eq!(err_a.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/tags/v-unpushed-r3"]),
            local_tag_oid
        );

        // 场景 B：前置跨远端映射 + 空 fetch + 标准映射
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/other/*",
            ],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--add", "remote.origin.fetch", ""],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );

        let snap_b = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snap_b");
        let list_b = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes B");
        let fp_b = list_b
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin B")
            .config_fingerprint
            .clone();

        let err_b = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: fp_b,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p0-01-cross-before-empty".to_string(),
                expected_state_version: snap_b.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("prune must reject cross-remote mapping followed by empty fetch");
        assert_eq!(err_b.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["rev-parse", "refs/remotes/other/main"]),
            other_tracking_oid
        );

        // 场景 C：标准映射 + 空 fetch（无法确定空 fetch 语义时保守拒绝 Prune）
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
            &["config", "--local", "--add", "remote.origin.fetch", ""],
        );
        let snap_c = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snap_c");
        let list_c = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes C");
        let fp_c = list_c
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin C")
            .config_fingerprint
            .clone();

        let err_c = commands::repo_remote_prune_with_sink_in_state(
            &state,
            RemotePruneRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: fp_c,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r3-p0-01-ambiguous-empty".to_string(),
                expected_state_version: snap_c.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("prune must conservatively reject empty fetch refspec entry");
        assert_eq!(err_c.code, AppErrorCode::InvalidInput);

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-01：三角工作流中，分支从仅推送关联切换为上游+推送关联、或多值 merge 变更均必须轮换远端配置指纹并拦截陈旧确认。
#[test]
fn r3_p1_01_config_fingerprint_distinguishes_upstream_and_push_only_in_triangle_workflow() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-01-triangle-fp");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "upstream", &bare_b_url]);
    fx.git_ok_in(&fx.work_repo, &["branch", "dev"]);
    // 确认时三角配置：branch.dev.remote = upstream, branch.dev.pushRemote = origin, branch.dev.merge = refs/heads/main
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "branch.dev.remote", "upstream"],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "branch.dev.pushRemote", "origin"],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "branch.dev.merge", "refs/heads/main"],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 1");
        assert!(
            !origin1.upstream_local_branches.contains(&"dev".to_string()),
            "dev initially tracks upstream, not origin"
        );
        let fp1 = origin1.config_fingerprint.clone();

        // 写入前将 branch.dev.remote 从 upstream 改为 origin（pushRemote 与 merge 保持完全不变）
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "branch.dev.remote", "origin"],
        );
        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 2");
        assert!(
            origin2.upstream_local_branches.contains(&"dev".to_string()),
            "dev now tracks origin"
        );
        let fp2 = origin2.config_fingerprint.clone();
        assert_ne!(
            fp1, fp2,
            "triangle workflow transition (push_only -> upstream_and_push) must rotate origin configFingerprint"
        );

        // 携带旧指纹 fp1 执行删除远端必须被 StaleState 拦截
        let stale_del = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                expected_config_fingerprint: fp1,
                operation_id: "op-r3-p1-01-stale-del".to_string(),
                expected_state_version: list2.state_version,
            },
        )
        .await
        .expect_err("stale fingerprint before triangle transition must be rejected");
        assert_eq!(stale_del.code, AppErrorCode::StaleState);

        // 追加第二条 branch.dev.merge 同样必须轮换指纹
        fx.git_ok_in(
            &fx.work_repo,
            &[
                "config",
                "--local",
                "--add",
                "branch.dev.merge",
                "refs/heads/release",
            ],
        );
        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 3");
        let fp3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 3")
            .config_fingerprint
            .clone();
        assert_ne!(
            fp2, fp3,
            "adding second branch.<name>.merge entry must rotate configFingerprint"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-04：本地多值 `pushurl` 含空重置项 `[A, "", B]` 时，按有效条目 `entryId`（或唯一生效条目）编辑 B -> C
/// 必须精确定位物理槽位 #2（保持 `[A, "", C]`），绝不误改物理槽位 #0，且写后生效地址严格为 `[C]`。
#[test]
fn r3_p1_04_multi_value_pushurl_with_empty_reset_updates_physical_slot_correctly() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-04-phys-slot");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    let git_ver_text = fx.git_readonly_stdout_in(&fx.work_repo, &["--version"]);
    let supports_empty_url_reset =
        parse_git_version_major_minor(&git_ver_text).is_some_and(|ver| ver >= (2, 46));

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    // 写入物理序列：[bare_a_url, "", bare_b_url]
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", &bare_a_url],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", ""],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", &bare_b_url],
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state
            .open_repo(&fx.work_repo)
            .await
            .expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");

        if supports_empty_url_reset {
            assert_eq!(
                origin1.push_urls.len(),
                1,
                "Git >= 2.46 effective pushurl after empty reset must only show [B]"
            );
            assert_eq!(origin1.push_urls[0], bare_b_url);
        }

        let b_entry = origin1
            .push_url_entries
            .iter()
            .find(|e| e.display_url == bare_b_url)
            .expect("entry for B");
        let b_entry_id = b_entry.entry_id.clone();

        let resp = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: Some(bare_b_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: Some(b_entry_id),
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r3-p1-04-edit-b-to-c".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect("editing physical slot #2 (B -> C) via entryId must succeed");

        // 校验本地物理配置严格保留 [bare_a_url, "", bare_c_url]（槽位 #0 与空重置项 #1 纹丝不动）
        let raw_local_out = fx.git_readonly_in(
            &fx.work_repo,
            &["config", "--local", "--null", "--get-all", "remote.origin.pushurl"],
        );
        assert!(raw_local_out.status.success());
        let trimmed_raw = raw_local_out
            .stdout
            .strip_suffix(&[0])
            .unwrap_or(&raw_local_out.stdout);
        let phys_slots: Vec<String> = trimmed_raw
            .split(|&b| b == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        assert_eq!(
            phys_slots,
            vec![bare_a_url.clone(), String::new(), bare_c_url.clone()],
            "physical pushurl slots must update slot #2 to C while preserving [A, \"\"]"
        );

        if supports_empty_url_reset {
            let eff_push = fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["remote", "get-url", "--push", "--all", "origin"],
            );
            assert_eq!(
                eff_push, bare_c_url,
                "Git effective push URL must now be C"
            );
            let updated_origin = resp
                .remotes
                .iter()
                .find(|r| r.name == "origin")
                .expect("updated origin");
            assert_eq!(updated_origin.push_urls.len(), 1);
            assert_eq!(updated_origin.push_urls[0], bare_c_url);
        }

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-06：
/// 1) 双步 `remote_set_url` 在第二步 Push URL 已经落盘后失败，补偿必须同时回滚 Push（含空重置项）与 Fetch 并双复核后才报回滚成功；
/// 2) `remote_add` 补偿绝不得对已有其他键（如 `remote.staged.tagOpt`）的配置节执行 `--remove-section`。
#[test]
fn r3_p1_06_multi_step_rollback_restores_step2_preserves_empty_slots_and_non_owned_keys() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-06-rollback");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    let bare_d = fx.root.path().join("bare-d.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fs::create_dir_all(&bare_d).expect("create bare_d");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    fx.git_ok_in(&bare_d, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();
    let bare_d_url = bare_d.to_string_lossy().into_owned();

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    // 构造含空重置项的 Push URL 序列：[bare_a_url, "", bare_b_url]
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", &bare_a_url],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", ""],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.pushurl", &bare_b_url],
    );
    // 场景 1：双步 remote_set_url 在第二步已写入后注入故障 -> 必须同时恢复 Fetch 与含空值的 Push URL 才可报 rollbackSucceeded=true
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
            .expect("handle");
        let session = handle.session_token();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 1");
        let b_entry_id = origin1
            .push_url_entries
            .iter()
            .find(|e| e.display_url == bare_b_url)
            .expect("push entry B")
            .entry_id
            .clone();

        let err_step2 = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_d_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: Some(bare_b_url.clone()),
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: Some(b_entry_id),
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r3-p1-06-set-url-step2-fail".to_string(),
                expected_state_version: list1.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_second_step_inject_error: Some(AppError::io_error(
                    "simulated step 2 post-write abnormal exit",
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("step 2 injected failure must return error");
        let d1 = err_step2.details.as_ref().expect("step2 error details");
        assert_eq!(d1["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d1["partialWrite"], serde_json::json!(false));

        // 核验 Fetch 与 Push（含中间空值）全部字节级恢复
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["config", "--local", "--get", "remote.origin.url"]),
            bare_a_url
        );
        let raw_push_after = fx.git_readonly_in(
            &fx.work_repo,
            &["config", "--local", "--null", "--get-all", "remote.origin.pushurl"],
        );
        let trimmed_push = raw_push_after
            .stdout
            .strip_suffix(&[0])
            .unwrap_or(&raw_push_after.stdout);
        let restored_slots: Vec<String> = trimmed_push
            .split(|&b| b == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        assert_eq!(
            restored_slots,
            vec![bare_a_url.clone(), String::new(), bare_b_url.clone()],
            "rollback must preserve empty pushurl reset slot verbatim"
        );

        // 场景 2：remote_add 在第 2 步 Push URL 已经落盘后故障（无外部其他键）-> 整节精准回滚并报 rollbackSucceeded=true
        let snap2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap2");
        let err_add = remote_add_for_session_with_hooks(
            &handle,
            &session,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "staged".to_string(),
                fetch_url: bare_a_url.clone(),
                push_url: Some(bare_b_url.clone()),
                operation_id: "op-r3-p1-06-add-step2-fail".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_second_step_inject_error: Some(AppError::io_error(
                    "simulated remote_add step 2 failure",
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("remote_add step 2 injected failure must return error");
        let d2 = err_add.details.as_ref().expect("add step2 details");
        assert_eq!(d2["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d2["partialWrite"], serde_json::json!(false));
        assert!(
            !fx.git_readonly_in(
                &fx.work_repo,
                &["config", "--local", "--get-all", "remote.staged.url"]
            )
            .status
            .success(),
            "remote.staged.url must be rolled back"
        );
        assert!(
            !fx.git_readonly_in(
                &fx.work_repo,
                &["config", "--local", "--get-all", "remote.staged.pushurl"]
            )
            .status
            .success(),
            "remote.staged.pushurl must be rolled back"
        );

        // 场景 3：remote_add 两步间隙外部往节内写入非本次配置键 `remote.staged2.tagOpt = --no-tags`，
        // 随后第 2 步失败 -> 补偿必须核实节内其他键并拒绝 `--remove-section`，保护外部键且诚实报 rollbackSucceeded=false / partialWrite=true
        let snap3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap3");
        let work_for_ext_key = fx.work_repo.clone();
        let ext_envs = fx.isolated_git_envs();
        let ext_env_state = fx.env_state.clone();
        let err_add_other_key = remote_add_for_session_with_hooks(
            &handle,
            &session,
            RemoteAddRequest {
                repo_id: repo_id.clone(),
                name: "staged2".to_string(),
                fetch_url: bare_a_url.clone(),
                push_url: Some(bare_b_url.clone()),
                operation_id: "op-r3-p1-06-add-other-key".to_string(),
                expected_state_version: snap3.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &ext_env_state,
                        &work_for_ext_key,
                        &["config", "--local", "remote.staged2.tagOpt", "--no-tags"],
                        &ext_envs,
                    )
                    .output()
                    .expect("inject non-owned key in section");
                    assert!(out.status.success());
                })),
                after_second_step_inject_error: Some(AppError::io_error(
                    "simulated remote_add step 2 failure with foreign key",
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("remote_add step 2 failure with foreign key must fail");
        let d3 = err_add_other_key.details.as_ref().expect("d3 details");
        assert_eq!(d3["rollbackSucceeded"], serde_json::json!(false));
        assert_eq!(d3["partialWrite"], serde_json::json!(true));
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.work_repo,
                &["config", "--local", "--get", "remote.staged2.tagOpt"]
            ),
            "--no-tags",
            "compensation must NEVER --remove-section and destroy non-owned keys in the section"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-16（Remotes 补偿启动守卫）：补偿前若出现外部 `index.lock` 或会话已关闭，
/// 补偿绝不得绕过守卫修改 `.git/config`，且必须诚实报告 `rollbackSucceeded=false` 与 `partialWrite=true`。
#[test]
fn r3_p1_16_compensation_blocked_by_external_lock_or_closed_session() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-p1-16-comp-guard");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);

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

        // 1. 补偿启动前注入外部 index.lock -> 补偿被守卫阻止，诚实报 partialWrite=true & rollbackSucceeded=false
        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin");

        let lock_path = fx.work_repo.join(".git").join("index.lock");
        let lock_path_for_hook = lock_path.clone();
        let cancel_1 = CancellationToken::new();
        let cancel_1_hook = cancel_1.clone();
        let err_lock = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_b_url.clone()),
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r3-p1-16-comp-lock".to_string(),
                expected_state_version: list1.state_version,
            },
            Some(&cancel_1),
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    cancel_1_hook.cancel();
                })),
                before_compensation_spawn: Some(Box::new(move || {
                    fs::write(&lock_path_for_hook, b"external-lock").expect("write index.lock");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("cancelled step 2 with external lock blocking compensation must fail");
        let d_lock = err_lock.details.as_ref().expect("lock details");
        assert_eq!(d_lock["rollbackSucceeded"], serde_json::json!(false));
        assert_eq!(d_lock["partialWrite"], serde_json::json!(true));
        // 核验因外部锁阻断，补偿并未静默改写第一步已落盘的 fetch URL
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["config", "--local", "--get", "remote.origin.url"]),
            bare_b_url
        );
        let _ = fs::remove_file(&lock_path);

        // 2. 补偿启动前关闭仓库会话 -> 补偿同样被启动许可阻断，诚实报 rollbackSucceeded=false & partialWrite=true
        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes 2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 2");
        let cancel_2 = CancellationToken::new();
        let cancel_2_hook = cancel_2.clone();
        let mgr_for_close = Arc::clone(&state.repo_manager);
        let repo_id_for_close = repo_id.clone();

        let err_closed = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_a_url.clone()),
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_b_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r3-p1-16-comp-closed".to_string(),
                expected_state_version: list2.state_version,
            },
            Some(&cancel_2),
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    cancel_2_hook.cancel();
                })),
                before_compensation_spawn: Some(Box::new(move || {
                    let _ = mgr_for_close.close_repo_session(&repo_id_for_close);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("compensation under closed session must be refused");
        let d_closed = err_closed.details.as_ref().expect("closed details");
        assert_eq!(d_closed["rollbackSucceeded"], serde_json::json!(false));
        assert_eq!(d_closed["partialWrite"], serde_json::json!(true));
        // 核验关闭会话后第一步已落盘值未被未授权补偿改写
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.work_repo, &["config", "--local", "--get", "remote.origin.url"]),
            bare_a_url
        );
    });
}

/// W4A-R2-P1-01：混合配置来源（`include.path` + 本地 `.git/config`）或外部来源分支关联的远端
/// 必须被拒绝执行 Rename 与 Delete，防止旧新双存、丢有效端点或删除后远端依然残存却误报成功。
#[test]
fn r3_r2_p1_01_mixed_include_config_blocks_remote_rename_and_delete() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r3-r2-p1-01-mixed");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();

    let extra_inc = fx.root.path().join("included-remote.gitconfig");
    fs::write(
        &extra_inc,
        format!(
            "[remote \"mixed\"]\n\turl = {bare_a_url}\n\tpushurl = {bare_b_url}\n"
        ),
    )
    .expect("write included remote config");
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "include.path",
            &extra_inc.to_string_lossy(),
        ],
    );
    // 同时在本地 .git/config 叠加定义同远端的 url 与默认 fetch，形成混合来源远端
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "remote.mixed.url", &bare_a_url],
    );
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "remote.mixed.fetch",
            "+refs/heads/*:refs/remotes/mixed/*",
        ],
    );

    // 另构造本地远端 `localonly`，但将其分支关联 `branch.main.remote = localonly` 写在外部 include 中
    let branch_inc = fx.root.path().join("included-branch.gitconfig");
    fs::write(
        &branch_inc,
        "[branch \"main\"]\n\tremote = localonly\n\tmerge = refs/heads/main\n",
    )
    .expect("write included branch config");
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "localonly", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &[
            "config",
            "--local",
            "--add",
            "include.path",
            &branch_inc.to_string_lossy(),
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
        let mixed = list
            .remotes
            .iter()
            .find(|r| r.name == "mixed")
            .expect("mixed remote");
        let localonly = list
            .remotes
            .iter()
            .find(|r| r.name == "localonly")
            .expect("localonly remote");

        // 1. 混合来源远端 Rename 必须被拒绝
        let err_ren = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "mixed".to_string(),
                new_name: "mixed-renamed".to_string(),
                expected_config_fingerprint: mixed.config_fingerprint.clone(),
                operation_id: "op-r3-r2-p1-01-ren-mixed".to_string(),
                expected_state_version: list.state_version,
            },
        )
        .await
        .expect_err("mixed-source remote rename must be rejected");
        assert_eq!(err_ren.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_ren
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("remote_config_has_non_local_source")
        );

        // 2. 混合来源远端 Delete 必须被拒绝
        let snap_before_del = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before delete");
        let err_del = commands::repo_remote_delete_in_state(
            &state,
            RemoteDeleteRequest {
                repo_id: repo_id.clone(),
                name: "mixed".to_string(),
                expected_config_fingerprint: mixed.config_fingerprint.clone(),
                operation_id: "op-r3-r2-p1-01-del-mixed".to_string(),
                expected_state_version: snap_before_del.state_version,
            },
        )
        .await
        .expect_err("mixed-source remote delete must be rejected");
        assert_eq!(err_del.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_del
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("remote_config_has_non_local_source")
        );

        // 3. 分支关联来自 include 的本地远端同样必须拒绝 Rename，避免留下断链外部配置
        let snap_before_localonly = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh snapshot before localonly rename");
        let err_branch_inc = commands::repo_remote_rename_in_state(
            &state,
            RemoteRenameRequest {
                repo_id: repo_id.clone(),
                old_name: "localonly".to_string(),
                new_name: "localonly-new".to_string(),
                expected_config_fingerprint: localonly.config_fingerprint.clone(),
                operation_id: "op-r3-r2-p1-01-ren-branch-inc".to_string(),
                expected_state_version: snap_before_localonly.state_version,
            },
        )
        .await
        .expect_err("remote with non-local branch association must reject rename");
        assert_eq!(err_branch_inc.code, AppErrorCode::InvalidInput);

        // 核验工作区仓库未产生任何旧新双存的混合远端
        let remotes_after = fx.git_readonly_stdout_in(&fx.work_repo, &["remote"]);
        assert!(!remotes_after.lines().any(|l| l == "mixed-renamed"));
        assert!(!remotes_after.lines().any(|l| l == "localonly-new"));
        assert!(remotes_after.lines().any(|l| l == "mixed"));

        let _ = state.close_repo(&repo_id).await;
    });
}
