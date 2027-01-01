//! M1.2 Wave 4A 第 4 轮（Remotes URL 编辑与回滚顺序核验）精准回归测试：
//! 覆盖 `W4A-R1-P1-04`（重复 URL + `include` 交错写前拒绝与写后完整有效地址序列核验）
//! 与 `W4A-R1-P1-06`（交错配置双步失败补偿优先原位逆向替换保持顺序，以及顺序漂移时绝不谎报 `rollbackSucceeded=true`、`partialWrite=false`）。

use super::*;

/// 读取 `git remote get-url --all [--push]` 的有序实际生效 URL 列表（只读探针）
fn read_effective_remote_urls(fx: &DualBareRemotesFixture, remote: &str, push: bool) -> Vec<String> {
    let mut args = vec!["remote", "get-url", "--all"];
    if push {
        args.push("--push");
    }
    args.push(remote);
    fx.git_readonly_stdout_in(&fx.work_repo, &args)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// W4A-R1-P1-04：
/// 1) Git 2.46+ 交错重复 Push URL（主配置第一段 `pushurl=A` -> 中间 include 空 `pushurl=` -> 主配置第二段 `pushurl=A`）：
///    有效推送地址原本仅为 `[A]`；编辑有效项 `A -> C` 需要整体重建且存在交错来源，必须写前拒绝且零修改，绝不把推送目的地变成 `[A, C]`；
/// 2) 跨版本通用的重复 Fetch URL + include 交错（`local A -> include B -> local A`）：同样在写前拒绝且原样保留 `[A, B, A]`；
/// 3) 唯一本地值 + include 交错（`local A -> include B -> local fetch`）：走原位替换成功并完整保持有效序列 `[C, B]`；
/// 4) 若写后实际顺序/数量发生漂移（钩子模拟将 `[C, B]` 改为 `[B, C]`），写后完整有效序列核验必须捕获并置 `refreshFailed = true`。
#[test]
fn r4_p1_04_interleaved_duplicate_url_rejected_before_write_and_post_write_sequence_verified() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r4-p1-04-interleaved");
    let bare_a_url = fx.bare_a_url();
    let bare_b_url = fx.bare_b_url();
    let bare_c = fx.root.path().join("bare-c.git");
    fs::create_dir_all(&bare_c).expect("create bare_c");
    fx.git_ok_in(&bare_c, &["init", "--bare", "--template=", "-b", "main"]);
    let bare_c_url = bare_c.to_string_lossy().into_owned();

    let git_ver_text = fx.git_readonly_stdout_in(&fx.work_repo, &["--version"]);
    let supports_empty_url_reset =
        parse_git_version_major_minor(&git_ver_text).is_some_and(|ver| ver >= (2, 46));

    // 构造场景 1：主配置第一段 pushurl=A -> 中间 include 空 pushurl= -> 主配置第二段 url=F、fetch、pushurl=A
    let inc_reset_path = fx.root.path().join("inc-reset-pushurl.gitconfig");
    fs::write(&inc_reset_path, "[remote \"origin\"]\n\tpushurl =\n")
        .expect("write inc-reset-pushurl");
    let git_config_path = fx.work_repo.join(".git").join("config");
    let base_config = fs::read_to_string(&git_config_path).expect("read base config");
    let cfg_case1 = format!(
        "{base_config}\n[remote \"origin\"]\n\tpushurl = {bare_a_url}\n[include]\n\tpath = {}\n[remote \"origin\"]\n\turl = {bare_b_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tpushurl = {bare_a_url}\n",
        inc_reset_path.display()
    );
    fs::write(&git_config_path, &cfg_case1).expect("write case1 config");

    if supports_empty_url_reset {
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", true),
            vec![bare_a_url.clone()],
            "precondition: A -> include('') -> A on Git >= 2.46 must have single effective push URL [A]"
        );
    }

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
        let repo_id = snap0.repo_id.clone();

        let list1 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes case 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin case 1");
        let target_push_entry_id = origin1
            .push_url_entries
            .iter()
            .rev()
            .find(|e| e.editable && e.display_url == bare_a_url)
            .expect("editable effective pushurl A")
            .entry_id
            .clone();

        let before_config_bytes = fs::read(&git_config_path).expect("read config before reject");
        let err_dup_push = commands::repo_remote_set_url_in_state(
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
                target_push_url_entry_id: Some(target_push_entry_id),
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r4-p1-04-dup-interleaved-push".to_string(),
                expected_state_version: list1.state_version,
            },
        )
        .await
        .expect_err("duplicate pushurl interleaved with include must be rejected before write");
        assert_eq!(err_dup_push.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err_dup_push
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("interleaved_duplicate_remote_url_rebuild_not_supported")
        );
        assert_eq!(
            fs::read(&git_config_path).expect("read config after reject"),
            before_config_bytes,
            "rejected interleaved duplicate edit must leave .git/config byte-for-byte untouched"
        );
        if supports_empty_url_reset {
            assert_eq!(
                read_effective_remote_urls(&fx, "origin", true),
                vec![bare_a_url.clone()],
                "effective push URL must remain [A] and NEVER become [A, C]"
            );
        }

        // 场景 2：跨版本通用的重复 Fetch URL + include 交错（local A -> include B -> local A）-> 同样写前拒绝
        let inc_b_path = fx.root.path().join("inc-fetch-b.gitconfig");
        fs::write(&inc_b_path, format!("[remote \"origin\"]\n\turl = {bare_b_url}\n"))
            .expect("write inc-fetch-b");
        let cfg_case2 = format!(
            "{base_config}\n[remote \"origin\"]\n\turl = {bare_a_url}\n[include]\n\tpath = {}\n[remote \"origin\"]\n\turl = {bare_a_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
            inc_b_path.display()
        );
        fs::write(&git_config_path, &cfg_case2).expect("write case2 config");
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", false),
            vec![bare_a_url.clone(), bare_b_url.clone(), bare_a_url.clone()]
        );

        let list2 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes case 2");
        let origin2 = list2
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin case 2");
        let first_a_id = origin2
            .fetch_url_entries
            .iter()
            .find(|e| e.editable && e.display_url == bare_a_url)
            .expect("first local A")
            .entry_id
            .clone();
        let err_dup_fetch = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(first_a_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r4-p1-04-dup-interleaved-fetch".to_string(),
                expected_state_version: list2.state_version,
            },
        )
        .await
        .expect_err("duplicate fetch url interleaved with include must be rejected before write");
        assert_eq!(err_dup_fetch.code, AppErrorCode::InvalidInput);
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", false),
            vec![bare_a_url.clone(), bare_b_url.clone(), bare_a_url.clone()]
        );

        // 场景 3：唯一本地值 + include 交错（local A -> include B -> local fetch）：
        // 原位替换 A -> C 成功，且写后完整序列核验通过（精确保留 [C, B]）
        let cfg_case3 = format!(
            "{base_config}\n[remote \"origin\"]\n\turl = {bare_a_url}\n[include]\n\tpath = {}\n[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
            inc_b_path.display()
        );
        fs::write(&git_config_path, &cfg_case3).expect("write case3 config");
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", false),
            vec![bare_a_url.clone(), bare_b_url.clone()]
        );

        let list3 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes case 3");
        let origin3 = list3
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin case 3");
        let unique_a_id = origin3
            .fetch_url_entries
            .iter()
            .find(|e| e.editable && e.display_url == bare_a_url)
            .expect("unique local A")
            .entry_id
            .clone();

        let ok_resp = commands::repo_remote_set_url_in_state(
            &state,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(unique_a_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin3.config_fingerprint.clone(),
                operation_id: "op-r4-p1-04-unique-interleaved-ok".to_string(),
                expected_state_version: list3.state_version,
            },
        )
        .await
        .expect("unique local URL with include must update in-place preserving order");
        assert!(!ok_resp.refresh_failed);
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", false),
            vec![bare_c_url.clone(), bare_b_url.clone()],
            "in-place edit MUST preserve exact effective order [C, B]"
        );

        // 场景 4：写后完整有效序列比较检出顺序漂移（钩子在写后复读前将配置改为 [B, A]，尽管新值 A 仍在集合中，核验必须检出顺序漂移并标 refreshFailed=true）
        let list4 = commands::repo_list_remotes_in_state(
            &state,
            RemoteListRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list remotes case 4");
        let origin4 = list4
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin case 4");
        let unique_c_id = origin4
            .fetch_url_entries
            .iter()
            .find(|e| e.editable && e.display_url == bare_c_url)
            .expect("unique local C")
            .entry_id
            .clone();

        let handle = state.repo_manager.get_handle(&repo_id).expect("handle");
        let session = handle.session_token();
        let cfg_path_for_hook = git_config_path.clone();
        let cfg_drifted_order = format!(
            "{base_config}\n[include]\n\tpath = {}\n[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\turl = {bare_a_url}\n",
            inc_b_path.display()
        );
        let drifted_resp = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_a_url.clone()),
                push_url: None,
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_c_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(unique_c_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin4.config_fingerprint.clone(),
                operation_id: "op-r4-p1-04-post-order-drift".to_string(),
                expected_state_version: list4.state_version,
            },
            None,
            RemoteWriteTestHooks {
                before_post_write_metadata_read: Some(Box::new(move || {
                    fs::write(&cfg_path_for_hook, cfg_drifted_order)
                        .expect("simulate order drift [B, A]");
                })),
                ..Default::default()
            },
        )
        .await
        .expect("post-write sequence check returns response flagging refreshFailed");
        assert!(
            drifted_resp.refresh_failed,
            "post-write check MUST detect effective order drift [A, B] -> [B, A] even though A is still in set"
        );
        let err_msg = drifted_resp.refresh_error.as_deref().unwrap_or("");
        assert!(
            err_msg.contains("序列") || err_msg.contains("顺序"),
            "refresh_error must explain full sequence/order mismatch, got: {err_msg}"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}

/// W4A-R1-P1-06：
/// 1) 交错配置（主配置第一段 `url=A` -> 中间 include `url=B` -> 主配置第二段 `fetch=...`，有效 Fetch URL `[A, B]`）下，
///    双步编辑（第 1 步 `A -> C`，第 2 步修改 Push URL 失败）：
///    补偿必须优先使用原位逆向替换 `C -> A`，真实有效 Fetch URL 精确恢复为 `[A, B]`（绝不漂移为 `[B, A]`），
///    经全源槽位与完整有效序列复核一致后才返回 `rollbackSucceeded=true, partialWrite=false`；
/// 2) 当补偿无法保持原顺序导致实际有效序列漂移（如 `local A -> include B -> local C` 第 1 步把 `A` 原位改为 `C` 致双 `C`，
///    第 2 步失败后回滚重建使 `[A, B, C]` 漂移为 `[B, A, C]`）：
///    补偿终验必须检出顺序漂移，绝不谎报 `rollbackSucceeded=true, partialWrite=false`，
///    而是返回 `rollbackSucceeded=false, partialWrite=true` 并附带真实 `actualRemoteState`！
#[test]
fn r4_p1_06_interleaved_rollback_uses_in_place_reverse_and_never_falsely_reports_success_on_order_drift() {
    let fx = DualBareRemotesFixture::new("turret-w4a-r4-p1-06-rollback-order");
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

    let inc_b_path = fx.root.path().join("inc-rollback-b.gitconfig");
    fs::write(&inc_b_path, format!("[remote \"origin\"]\n\turl = {bare_b_url}\n"))
        .expect("write inc-rollback-b");

    let git_config_path = fx.work_repo.join(".git").join("config");
    let base_config = fs::read_to_string(&git_config_path).expect("read base config");

    // 场景 1：主配置第一段 url=A -> 中间 include url=B -> 主配置第二段 fetch=...（有效 Fetch URL = [A, B]）
    let cfg_interleaved_single = format!(
        "{base_config}\n[remote \"origin\"]\n\turl = {bare_a_url}\n[include]\n\tpath = {}\n[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
        inc_b_path.display()
    );
    fs::write(&git_config_path, &cfg_interleaved_single).expect("write interleaved single config");
    assert_eq!(
        read_effective_remote_urls(&fx, "origin", false),
        vec![bare_a_url.clone(), bare_b_url.clone()]
    );

    let rt = build_wave4a_rt();
    rt.block_on(async {
        let state = fx.create_app_state();
        let snap0 = state.open_repo(&fx.work_repo).await.expect("open work_repo");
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
        .expect("list remotes 1");
        let origin1 = list1
            .remotes
            .iter()
            .find(|r| r.name == "origin")
            .expect("origin 1");
        let entry_a_id = origin1
            .fetch_url_entries
            .iter()
            .find(|e| e.editable && e.display_url == bare_a_url)
            .expect("entry A")
            .entry_id
            .clone();

        // 双步编辑：Step 1 原位将 A -> C，Step 2 写 Push URL 后注入失败 -> 触发原位逆向替换回滚 C -> A
        let err_in_place_rb = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_d_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(entry_a_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin1.config_fingerprint.clone(),
                operation_id: "op-r4-p1-06-in-place-rb".to_string(),
                expected_state_version: list1.state_version,
            },
            None,
            RemoteWriteTestHooks {
                after_second_step_inject_error: Some(AppError::git_error(
                    "模拟第 2 步 Push URL 写入失败",
                    Some(1),
                    None,
                    Some("op-r4-p1-06-in-place-rb".to_string()),
                    None,
                    None,
                )),
                ..Default::default()
            },
        )
        .await
        .expect_err("step 2 failure must return error with rollback details");

        // 实测有效 Fetch URL 必须严格保持原顺序 [A, B]（而非被 --unset-all + --add 漂移成 [B, A]）
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", false),
            vec![bare_a_url.clone(), bare_b_url.clone()],
            "in-place reverse rollback MUST preserve exact effective Fetch URL order [A, B]"
        );
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", true),
            vec![bare_a_url.clone(), bare_b_url.clone()],
            "push URL must also revert to inherited [A, B]"
        );
        let d1 = err_in_place_rb.details.as_ref().expect("rollback details 1");
        assert_eq!(d1["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(d1["rollbackSucceeded"], serde_json::json!(true));
        assert_eq!(d1["partialWrite"], serde_json::json!(false));

        // 场景 2：自然顺序漂移场景：主配置第一段 url=A -> 中间 include url=B -> 主配置第二段 url=C、fetch=...（有效 Fetch URL = [A, B, C]）
        // 第 1 步将唯一 A 原位改为 C（主配置变为 [C, C]，有效序列 [C, B, C]），第 2 步写 Push URL 时取消/失败；
        // 补偿无法对重复 [C, C] 原位逆向替换，回退重建把 [A, C] 写入第二段使有效 Fetch URL 漂移为 [B, A, C]！
        // 补偿终验必须检出顺序漂移，绝不谎报 rollbackSucceeded=true / partialWrite=false！
        let cfg_drift_case = format!(
            "{base_config}\n[remote \"origin\"]\n\turl = {bare_a_url}\n[include]\n\tpath = {}\n[remote \"origin\"]\n\turl = {bare_c_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
            inc_b_path.display()
        );
        fs::write(&git_config_path, &cfg_drift_case).expect("write drift case config");
        assert_eq!(
            read_effective_remote_urls(&fx, "origin", false),
            vec![bare_a_url.clone(), bare_b_url.clone(), bare_c_url.clone()]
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
        let entry_a2_id = origin2
            .fetch_url_entries
            .iter()
            .find(|e| e.editable && e.display_url == bare_a_url)
            .expect("entry A in drift case")
            .entry_id
            .clone();

        let cancel_step2 = CancellationToken::new();
        let cancel_trigger = cancel_step2.clone();
        let err_drift_rb = remote_set_url_for_session_with_hooks(
            &handle,
            &session,
            RemoteSetUrlRequest {
                repo_id: repo_id.clone(),
                name: "origin".to_string(),
                fetch_url: Some(bare_c_url.clone()),
                push_url: Some(bare_d_url.clone()),
                reset_push_url_to_inherited: false,
                expected_fetch_url: Some(bare_a_url.clone()),
                expected_push_url: None,
                target_fetch_url_entry_id: Some(entry_a2_id),
                target_push_url_entry_id: None,
                expected_config_fingerprint: origin2.config_fingerprint.clone(),
                operation_id: "op-r4-p1-06-drift-rb".to_string(),
                expected_state_version: list2.state_version,
            },
            Some(&cancel_step2),
            RemoteWriteTestHooks {
                after_first_step_before_second: Some(Box::new(move || {
                    cancel_trigger.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("step 2 cancel after step 1 creating duplicate local C must fail");

        // 确认主配置数组虽然恢复为 [A, C]，但实际有效顺序已经从 [A, B, C] 漂移为 [B, A, C]
        let actual_eff_after_drift = read_effective_remote_urls(&fx, "origin", false);
        assert_eq!(
            actual_eff_after_drift,
            vec![bare_b_url.clone(), bare_a_url.clone(), bare_c_url.clone()],
            "rebuilding local [A, C] into trailing section drifts effective Fetch URL order to [B, A, C]"
        );

        let d2 = err_drift_rb.details.as_ref().expect("drift rollback details");
        assert_eq!(d2["rollbackAttempted"], serde_json::json!(true));
        assert_eq!(
            d2["rollbackSucceeded"],
            serde_json::json!(false),
            "order drift [A, B, C] -> [B, A, C] MUST NOT falsely report rollbackSucceeded=true: {d2:?}"
        );
        assert_eq!(
            d2["partialWrite"],
            serde_json::json!(true),
            "order drift MUST keep partialWrite=true: {d2:?}"
        );
        assert!(
            d2.get("rollbackError")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.contains("漂移")),
            "rollbackError must report order drift: {d2:?}"
        );
        let actual_remotes = d2["actualRemoteState"]
            .as_array()
            .expect("actualRemoteState must be returned when rollback fails");
        let actual_origin = actual_remotes
            .iter()
            .find(|r| r["name"] == "origin")
            .expect("actualRemoteState origin");
        assert_eq!(
            actual_origin["fetchUrls"],
            serde_json::json!([bare_b_url, bare_a_url, bare_c_url]),
            "actualRemoteState must expose the real drifted Fetch URL sequence"
        );

        let _ = state.close_repo(&repo_id).await;
    });
}
