//! M1.2 Wave 4A 第 6 轮（Remotes 方向：4 项 P1）确定性回归测试套件：
//! - `W4A-R1-P1-04`（P1 残余）：多 Fetch URL 部分命中 `pushInsteadOf` 继承集合语义、重写规则单独漂移（原始 URL 不变）与条件 `includeIf "hasconfig:remote.*.url:..."` 回归；
//! - `W4A-R5-P1-01`：Git 2.46+ `config.worktree`（及后置外部 `include`）含空 `pushurl=` 时，继承态首次设置显式 Push URL 在修改 Fetch 前拒绝整个请求（零修改，绝不返回 `Ok(refreshFailed=true)`）；
//! - `W4A-R5-P1-04`：重复 Fetch / Push URL `--unset-all` 已落盘但在输出排流阶段触发 `ProcessRunnerPostSpawnFault::StreamDrainTimedOut` 时，安全恢复原始态/已清空态且不跳过补偿；
//! - `W4A-R5-P1-05`：单值非 UTF-8 Fetch / Push URL 执行需要多步补偿的编辑前，写前验证无损回滚并拒绝，保持 `.git/config` 逐字节不变（同时不误杀合法单步修改）。

use super::*;
use crate::env_fix::{set_next_post_spawn_fault_for_test, ProcessRunnerPostSpawnFault};

/// 读取 `git remote get-url --all [--push]` 的原始字节行序列（只读探针，无损保留非 UTF-8 原始字节）
fn read_effective_remote_url_bytes_r6(
    fx: &DualBareRemotesFixture,
    repo_dir: &Path,
    remote: &str,
    push: bool,
) -> Vec<Vec<u8>> {
    let mut args = vec!["--no-optional-locks", "remote", "get-url", "--all"];
    if push {
        args.push("--push");
    }
    args.push("--");
    args.push(remote);
    let mut envs = fx.isolated_git_envs();
    envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
    let out = build_isolated_test_git_cmd(&fx.env_state, repo_dir, &args, &envs)
        .output()
        .expect("run git remote get-url --all");
    assert!(
        out.status.success(),
        "git remote get-url failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .filter(|l| !l.is_empty())
        .map(|l| l.to_vec())
        .collect()
}

/// W4A-R1-P1-04（残余收口）：
/// 1) 两个 Fetch URL 仅第一条命中 `pushInsteadOf`（`[alias://x, file:///B]`）且无显式 `pushurl`：
///    Git 实测 Push URL 为 `[ssh://dest/x]`，修改任一条 Fetch URL 后写后核验必须通过（`refreshFailed=false`）；
///    同时覆盖全部命中（两条重写地址）与全部未命中（继承两条 Fetch 地址）；
/// 2) 写后原始 URL 槽位严格按预期更新、仅 `pushInsteadOf` 规则单独漂移（不改原始 URL）：
///    使用写前规则建立独立预期并对规则变更单独核验，必须检出漂移并置 `refreshFailed=true`；
/// 3) 条件配置 `includeIf "hasconfig:remote.*.url:..."` 在编辑 URL 后激活新 `pushInsteadOf` 规则：
///    必须检出规则变化与实际推送目的地偏离写前预期（`refreshFailed=true`）。
#[test]
fn r6_r1_p1_04_partial_push_instead_of_rule_drift_and_conditional_include_regression() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-04-rewrite");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let git_config_path = fx.work_repo.join(".git").join("config");
    let base_config = fs::read_to_string(&git_config_path).expect("read base config");

    // 场景 1：两个 Fetch URL 部分命中 pushInsteadOf（alias://x 命中，bare_b_url 未命中）
    let cfg_partial = format!(
        "{base_config}\n[url \"ssh://dest/\"]\n\tpushInsteadOf = alias://\n[remote \"origin\"]\n\turl = alias://x\n\turl = {bare_b_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
    );
    fs::write(&git_config_path, &cfg_partial).expect("write partial pushInsteadOf config");
    assert_eq!(
        read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
        vec![b"ssh://dest/x".to_vec()],
        "precondition: Git partial pushInsteadOf must yield ONLY [ssh://dest/x]"
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();

        // 1a) 部分命中 pushInsteadOf：修改第一条 alias://x -> alias://x2，预期有效 Push 仍为 [ssh://dest/x2]，refreshFailed 必须为 false
        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin1");
        let first_id = origin1.fetch_url_entries[0].entry_id.clone();
        let resp_partial = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("alias://x2".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some("alias://x".to_string()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(first_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-partial-hit".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect("partial pushInsteadOf edit must succeed");
        assert!(
            !resp_partial.refresh_failed,
            "partial pushInsteadOf MUST pass post-write check without false positive: {:?}",
            resp_partial.refresh_error
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
            vec![b"ssh://dest/x2".to_vec()]
        );

        // 1b) 全部命中 pushInsteadOf：将第二条也改为 alias://y -> 返回两条重写地址 [ssh://dest/x2, ssh://dest/y]
        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin2");
        let second_id = origin2.fetch_url_entries[1].entry_id.clone();
        let resp_all_hit = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("alias://y".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_b_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(second_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-all-hit".to_string(),
                expected_state_version: list2.state_version,
            },
        )
        .await
        .expect("all-hit pushInsteadOf edit must succeed");
        assert!(
            !resp_all_hit.refresh_failed,
            "all-hit pushInsteadOf must pass: {:?}",
            resp_all_hit.refresh_error
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
            vec![b"ssh://dest/x2".to_vec(), b"ssh://dest/y".to_vec()]
        );

        // 1c) 全部未命中 pushInsteadOf：改为两条普通地址 -> 继承两条 Fetch 地址
        let cfg_none_hit = format!(
            "{base_config}\n[url \"ssh://dest/\"]\n\tpushInsteadOf = alias://\n[remote \"origin\"]\n\turl = {bare_a_url}\n\turl = {bare_b_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        );
        fs::write(&git_config_path, &cfg_none_hit).expect("write none-hit config");
        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list3");
        let origin3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin3");
        let first_id3 = origin3.fetch_url_entries[0].entry_id.clone();
        let resp_none_hit = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("https://plain.example/a.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(first_id3),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin3.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-none-hit".to_string(),
                expected_state_version: list3.state_version,
            },
        )
        .await
        .expect("none-hit pushInsteadOf edit must succeed");
        assert!(
            !resp_none_hit.refresh_failed,
            "none-hit pushInsteadOf must inherit both fetch URLs: {:?}",
            resp_none_hit.refresh_error
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
            vec![
                b"https://plain.example/a.git".to_vec(),
                bare_b_url.as_bytes().to_vec(),
            ]
        );

        // 场景 2：原始 URL 槽位严格按预期更新，仅 pushInsteadOf 重写规则单独漂移（不改原始 URL！）
        let cfg_rule_only = format!(
            "{base_config}\n[url \"ssh://push-original.example/\"]\n\tpushInsteadOf = alias://\n[remote \"origin\"]\n\turl = alias://team/old.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        );
        fs::write(&git_config_path, &cfg_rule_only).expect("write rule drift config");
        let list4 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list4");
        let origin4 = list4
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin4");
        let fetch_id4 = origin4.fetch_url_entries[0].entry_id.clone();

        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();
        let cfg_path_hook = git_config_path.clone();
        // 写后原始 URL 仍保持预期的 `alias://team/new.git`，仅把 pushInsteadOf 规则从 push-original 漂移为 push-hijacked！
        let cfg_rule_drifted_only = format!(
            "{base_config}\n[url \"ssh://push-hijacked.example/\"]\n\tpushInsteadOf = alias://\n[remote \"origin\"]\n\turl = alias://team/new.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        );
        let resp_rule_drift = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("alias://team/new.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some("alias://team/old.git".to_string()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id4),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin4.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-rule-only-drift".to_string(),
                expected_state_version: list4.state_version,
            },
            None,
            RemoteWriteTestHooks {
                before_post_write_metadata_read: Some(Box::new(move || {
                    fs::write(&cfg_path_hook, cfg_rule_drifted_only)
                        .expect("drift pushInsteadOf rule only");
                })),
                ..Default::default()
            },
        )
        .await
        .expect("rule-only drift returns response flagging refreshFailed");
        assert!(
            resp_rule_drift.refresh_failed,
            "rule-only drift MUST NOT be masked by computing expectations from after_detailed.url_rewrite_rules"
        );
        let drift_err = resp_rule_drift
            .refresh_error
            .as_deref()
            .expect("rule drift refresh_error");
        assert!(
            drift_err.contains("重写规则") || drift_err.contains("有效地址"),
            "refresh_error should clearly report rule/destination drift: {drift_err}"
        );

        // 场景 3：合法条件配置 `includeIf "hasconfig:remote.*.url:..."` 在写后激活新 pushInsteadOf 规则
        let cond_inc_path = fx.root.path().join("cond-corp-rewrite.gitconfig");
        fs::write(
            &cond_inc_path,
            "[url \"ssh://corp-push.example/\"]\n\tpushInsteadOf = https://corp.example/\n",
        )
        .expect("write conditional include file");
        let cfg_cond = format!(
            "{base_config}\n[remote \"origin\"]\n\turl = https://other.example/repo.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[includeIf \"hasconfig:remote.*.url:https://corp.example/**\"]\n\tpath = {}\n",
            cond_inc_path.display()
        );
        fs::write(&git_config_path, &cfg_cond).expect("write conditional includeIf config");

        let list5 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list5");
        let origin5 = list5
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin5");
        let fetch_id5 = origin5.fetch_url_entries[0].entry_id.clone();

        // 修改 URL 为命中 includeIf 的 https://corp.example/repo.git -> 写后激活新 pushInsteadOf，实际推送目的地变为 ssh://corp-push.example/repo.git
        let resp_cond = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("https://corp.example/repo.git".to_string()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some("https://other.example/repo.git".to_string()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id5),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin5.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-cond-include".to_string(),
                expected_state_version: list5.state_version,
            },
        )
        .await
        .expect("conditional includeIf edit completes with post-write verification");
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
            vec![b"ssh://corp-push.example/repo.git".to_vec()],
            "Git must actually activate conditional includeIf pushInsteadOf rule"
        );
        assert!(
            resp_cond.refresh_failed,
            "conditional includeIf introducing new rewrite rule MUST be flagged in post-write check"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-01：
/// Git 2.46+ 仓库启用 `extensions.worktreeConfig`，主配置含 `url=F`，后读取的 `config.worktree` 含空 `pushurl=`（继承态）：
/// 1) 同时要求 Fetch 改为 C、首次设置 Push 为 P 时，必须在修改 Fetch 之前直接拒绝整个请求（零修改，绝不先改 Fetch 再返 `Ok(refreshFailed=true)`）；
/// 2) 仅要求首次设置 Push 为 P，或主配置后置 `[include]` 含空 `pushurl=` 时，同样在第一步写入前拒绝且配置逐字节不变。
#[test]
fn r6_p1_01_trailing_worktree_empty_pushurl_rejects_first_explicit_push_before_modifying_fetch() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-01-wt-empty-push");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    // 开启 extensions.worktreeConfig，主配置放 url=bare_a_url，config.worktree 放后置空 pushurl=
    fx.git_ok_in(&fx.work_repo, &["config", "--local", "core.repositoryformatversion", "1"]);
    fx.git_ok_in(&fx.work_repo, &["config", "--local", "extensions.worktreeConfig", "true"]);
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    let worktree_cfg_path = fx.work_repo.join(".git").join("config.worktree");
    fs::write(&worktree_cfg_path, "[remote \"origin\"]\n\tpushurl =\n")
        .expect("write config.worktree with empty pushurl=");

    let git_config_path = fx.work_repo.join(".git").join("config");
    assert_eq!(
        read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
        vec![bare_a_url.as_bytes().to_vec()],
        "precondition: effective push must inherit Fetch URL F"
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin1");
        assert!(origin1.push_url_inherited, "origin must be in inherited push state");
        let fetch_id = origin1.fetch_url_entries[0].entry_id.clone();

        let before_main_cfg = fs::read(&git_config_path).expect("read main config before");
        let before_wt_cfg = fs::read(&worktree_cfg_path).expect("read worktree config before");

        // 1. 同时要求修改 Fetch 为 C 且首次设置显式 Push 为 P -> 写前拒绝整个请求，Fetch 绝不被提前修改！
        let err_both = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r6-p1-01-wt-both".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect_err("trailing config.worktree empty pushurl= MUST reject before modifying Fetch");
        assert_eq!(err_both.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_both
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("external_trailing_empty_pushurl_blocks_explicit_push_url")
        );
        assert_eq!(
            fs::read(&git_config_path).expect("read main config after"),
            before_main_cfg,
            "main .git/config MUST remain byte-for-byte untouched (zero Fetch write)"
        );
        assert_eq!(
            fs::read(&worktree_cfg_path).expect("read worktree config after"),
            before_wt_cfg
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", false),
            vec![bare_a_url.as_bytes().to_vec()]
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
            vec![bare_a_url.as_bytes().to_vec()]
        );

        // 2. 单独首次设置显式 Push 为 P -> 同样写前拒绝且零修改
        let snap_after_both = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snap after both");
        let err_push_only = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: None,
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: None,
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r6-p1-01-wt-push-only".to_string(),
                expected_state_version: snap_after_both.state_version,
            },
        )
        .await
        .expect_err("push-only first explicit pushurl with trailing worktree empty reset must fail");
        assert_eq!(err_push_only.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&git_config_path).expect("read main config after push-only"),
            before_main_cfg
        );

        // 3. 后置 [include] 空 pushurl= 同样写前拒绝且零修改
        fs::remove_file(&worktree_cfg_path).expect("remove worktree config");
        let inc_reset_path = fx.root.path().join("inc-trailing-empty-pushurl.gitconfig");
        fs::write(&inc_reset_path, "[remote \"origin\"]\n\tpushurl =\n")
            .expect("write inc trailing empty pushurl");
        let cur_main = fs::read_to_string(&git_config_path).expect("read main");
        fs::write(
            &git_config_path,
            format!("{cur_main}\n[include]\n\tpath = {}\n", inc_reset_path.display()),
        )
        .expect("append trailing include");

        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin2");
        let fetch_id2 = origin2.fetch_url_entries[0].entry_id.clone();
        let before_inc_cfg = fs::read(&git_config_path).expect("read inc main config before");

        let err_inc = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id2),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r6-p1-01-inc-both".to_string(),
                expected_state_version: list2.state_version,
            },
        )
        .await
        .expect_err("trailing included empty pushurl= must reject before modifying Fetch");
        assert_eq!(err_inc.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&git_config_path).expect("read inc main config after"),
            before_inc_cfg
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-04：
/// 利用现有 `ProcessRunnerPostSpawnFault::StreamDrainTimedOut` 确定性复现重复 URL `--unset-all` 已落盘清空配置但在排流阶段超时的故障：
/// 1) 重复 Fetch URL `[A, A]` 编辑第 1 条为 C，`--unset-all` 落盘后排流超时 -> 不得跳过补偿，必须恢复为 `[A, A]` 且返回 `rollbackAttempted=true, rollbackSucceeded=true, partialWrite=false`；
/// 2) 双步编辑（Fetch `[F]` 改为 `F2` + 重复 Push URL `[A, A]` 改第 1 条为 C），第 2 步 Push `--unset-all` 落盘清空为 `[]` 后排流超时 -> Push 从已清空态恢复为 `[A, A]`、Fetch 同步恢复为 `[F]` 并通过外层全字段终验！
#[test]
fn r6_p1_04_duplicate_url_unset_all_stream_drain_timeout_triggers_compensation_recovery() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-04-unset-drain");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    // 场景 1：重复 Fetch URL [bare_a_url, bare_a_url]
    fx.git_ok_in(&fx.work_repo, &["remote", "add", "origin", &bare_a_url]);
    fx.git_ok_in(
        &fx.work_repo,
        &["config", "--local", "--add", "remote.origin.url", &bare_a_url],
    );
    assert_eq!(
        read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", false),
        vec![bare_a_url.as_bytes().to_vec(), bare_a_url.as_bytes().to_vec()]
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();
        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin1");
        let first_fetch_id = origin1.fetch_url_entries[0].entry_id.clone();

        // 在主写入首个子进程（正是重复 Fetch 的 `--unset-all`）启动前注入 StreamDrainTimedOut
        let fault_cwd_1 = handle.worktree_root().to_path_buf();
        let err_fetch_drain = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(first_fetch_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-fetch-unset-drain".to_string(),
                expected_state_version: list1.state_version,
            },
            None,
            RemoteWriteTestHooks {
                before_primary_write_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &fault_cwd_1,
                        Some(ProcessRunnerPostSpawnFault::StreamDrainTimedOut),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("StreamDrainTimedOut on --unset-all must fail and trigger compensation");

        let d1 = err_fetch_drain.details.as_ref().expect("fetch drain details");
        assert_eq!(d1["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(d1["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d1["partialWrite"], serde_json::json!(false));
        assert!(
            d1.get("rollbackError").is_none(),
            "successful compensation must not carry rollbackError: {d1:?}"
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", false),
            vec![bare_a_url.as_bytes().to_vec(), bare_a_url.as_bytes().to_vec()],
            "duplicate Fetch URL [A, A] MUST be fully restored after --unset-all StreamDrainTimedOut"
        );

        // 场景 2：单值 Fetch [bare_b_url] + 重复 Push URL [bare_a_url, bare_a_url]，双步编辑中对第 2 步 Push `--unset-all` 注入 StreamDrainTimedOut
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--replace-all", "remote.origin.url", &bare_b_url],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--add", "remote.origin.pushurl", &bare_a_url],
        );
        fx.git_ok_in(
            &fx.work_repo,
            &["config", "--local", "--add", "remote.origin.pushurl", &bare_a_url],
        );

        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin2");
        let fetch_id2 = origin2.fetch_url_entries[0].entry_id.clone();
        let first_push_id2 = origin2.push_url_entries[0].entry_id.clone();

        let fault_cwd_2 = handle.worktree_root().to_path_buf();
        let err_push_drain = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some("https://fetch-step1-updated.example/r.git".to_string()),
                push_url: Some(bare_c_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_b_url.clone()),
                expected_push_url: Some(bare_a_url.clone()),
                target_fetch_url_entry_id: Some(fetch_id2),
                target_push_url_entry_id: Some(first_push_id2),
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r6-p1-04-push-unset-drain".to_string(),
                expected_state_version: list2.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &fault_cwd_2,
                        Some(ProcessRunnerPostSpawnFault::StreamDrainTimedOut),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("StreamDrainTimedOut on Push --unset-all must fail and roll back both Push and Fetch");

        let d2 = err_push_drain.details.as_ref().expect("push drain details");
        assert_eq!(d2["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(d2["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d2["partialWrite"], serde_json::json!(false));
        assert!(d2.get("rollbackError").is_none());
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", false),
            vec![bare_b_url.as_bytes().to_vec()],
            "step-1 Fetch URL MUST be rolled back to [F]"
        );
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", true),
            vec![bare_a_url.as_bytes().to_vec(), bare_a_url.as_bytes().to_vec()],
            "step-2 duplicate Push URL MUST be restored from emptied [] back to [A, A]"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R5-P1-05：
/// 1) 唯一本地 Fetch URL 包含非 UTF-8 原始字节 `0xE9` 时，同时修改 Fetch 与首次设置 Push（或 Fetch + 恢复 Push 继承）
///    必须在第一步写入前拒绝整个请求，`.git/config` 逐字节完全不变（绝不先改 Fetch 后补偿失败）；
/// 2) 合法单值 Fetch + 单值非 UTF-8 Push URL 同时编辑时，同样在第一步写入前拒绝且零修改；
/// 3) 正向边界：仅单步修改单值非 UTF-8 Fetch URL（无需多步补偿）仍允许正常替换成功。
#[test]
fn r6_p1_05_single_non_utf8_url_multi_step_edit_rejected_before_any_write() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r6-p1-05-single-nonutf8");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    let git_config_path = fx.work_repo.join(".git").join("config");
    let base_bytes = fs::read(&git_config_path).expect("read base config bytes");

    let non_utf8_url_bytes: Vec<u8> = b"file:///tmp/turret-r6-nonutf8-\xe9.git".to_vec();
    let mut cfg_fetch_nonutf8 = base_bytes.clone();
    cfg_fetch_nonutf8.extend_from_slice(b"\n[remote \"origin\"]\n\turl = ");
    cfg_fetch_nonutf8.extend_from_slice(&non_utf8_url_bytes);
    cfg_fetch_nonutf8
        .extend_from_slice(b"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n");
    fs::write(&git_config_path, &cfg_fetch_nonutf8).expect("write single non-utf8 fetch config");
    assert_eq!(
        read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", false),
        vec![non_utf8_url_bytes.clone()]
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open repo");
        let repo_id = snap0.repo_id.clone();

        // 1. 单值非 UTF-8 Fetch URL + 同时设置 Push URL -> 写前拒绝，配置逐字节不变
        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin1");
        let fetch_id1 = origin1.fetch_url_entries[0].entry_id.clone();
        let before_bytes_1 = fs::read(&git_config_path).expect("read before_bytes_1");

        let err_multi_1 = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id1),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r6-p1-05-fetch-nonutf8-plus-push".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect_err("multi-step edit with single non-UTF-8 Fetch URL MUST reject before write");
        assert_eq!(err_multi_1.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_multi_1
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("non_utf8_remote_url_rollback_not_supported")
        );
        assert_eq!(
            fs::read(&git_config_path).expect("read after_bytes_1"),
            before_bytes_1,
            ".git/config MUST remain byte-for-byte untouched"
        );

        // 2. 单值非 UTF-8 Fetch URL + 同时 resetPushUrlToInherited=true -> 同样写前拒绝且零修改
        let mut cfg_fetch_nonutf8_with_push = cfg_fetch_nonutf8.clone();
        cfg_fetch_nonutf8_with_push
            .extend_from_slice(format!("\tpushurl = {bare_b_url}\n").as_bytes());
        fs::write(&git_config_path, &cfg_fetch_nonutf8_with_push)
            .expect("write non-utf8 fetch + explicit push");
        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin2");
        let fetch_id2 = origin2.fetch_url_entries[0].entry_id.clone();
        let before_bytes_2 = fs::read(&git_config_path).expect("read before_bytes_2");

        let err_multi_2 = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: true,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id2),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r6-p1-05-fetch-nonutf8-plus-reset".to_string(),
                expected_state_version: list2.state_version,
            },
        )
        .await
        .expect_err("multi-step edit with single non-UTF-8 Fetch + reset push MUST reject before write");
        assert_eq!(err_multi_2.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&git_config_path).expect("read after_bytes_2"),
            before_bytes_2
        );

        // 3. 合法单值 Fetch + 单值非 UTF-8 Push URL，同时修改 Fetch 与 Push -> 写前拒绝且零修改
        let mut cfg_push_nonutf8 = base_bytes.clone();
        cfg_push_nonutf8.extend_from_slice(
            format!("\n[remote \"origin\"]\n\turl = {bare_a_url}\n\tpushurl = ").as_bytes(),
        );
        cfg_push_nonutf8.extend_from_slice(&non_utf8_url_bytes);
        cfg_push_nonutf8
            .extend_from_slice(b"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n");
        fs::write(&git_config_path, &cfg_push_nonutf8).expect("write single non-utf8 push config");

        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list3");
        let origin3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin3");
        let fetch_id3 = origin3.fetch_url_entries[0].entry_id.clone();
        let push_id3 = origin3.push_url_entries[0].entry_id.clone();
        let before_bytes_3 = fs::read(&git_config_path).expect("read before_bytes_3");

        let err_multi_3 = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_b_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id3),
                target_push_url_entry_id: Some(push_id3),
                expected_config_fingerprint: origin3.config_fingerprint.clone(),
                operation_id: "op-r6-p1-05-push-nonutf8-multi".to_string(),
                expected_state_version: list3.state_version,
            },
        )
        .await
        .expect_err("multi-step edit with single non-UTF-8 Push URL MUST reject before write");
        assert_eq!(err_multi_3.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&git_config_path).expect("read after_bytes_3"),
            before_bytes_3
        );

        // 4. 正向边界：仅单步替换单值非 UTF-8 Fetch URL（无需多步补偿）仍允许正常成功
        fs::write(&git_config_path, &cfg_fetch_nonutf8).expect("restore single non-utf8 fetch");
        let list4 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list4");
        let origin4 = list4
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin4");
        let fetch_id4 = origin4.fetch_url_entries[0].entry_id.clone();

        let ok_single = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: None,
                expected_push_url: None,
                target_fetch_url_entry_id: Some(fetch_id4),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin4.config_fingerprint.clone(),
                operation_id: "op-r6-p1-05-single-step-ok".to_string(),
                expected_state_version: list4.state_version,
            },
        )
        .await
        .expect("single-step edit of single non-UTF-8 Fetch URL must still succeed");
        assert!(!ok_single.refresh_failed);
        assert_eq!(
            read_effective_remote_url_bytes_r6(&fx, &fx.work_repo, "origin", false),
            vec![bare_c_url.as_bytes().to_vec()]
        );

        let _ = state.close_repo(&repo_id).await;
    });
}
