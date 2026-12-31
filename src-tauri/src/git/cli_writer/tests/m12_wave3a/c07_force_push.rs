//! c07 完整安全回归测试：独立显式租约安全 Force-Push（`--force-with-lease=<canonical_remote_ref>:<expected_remote_oid>`）
//!
//! 覆盖项：
//! - W3A-P0-07：已配置远端别名、唯一 pushUrl 锁定（拒绝多 pushurl 与地址漂移）、冻结本地源提交 OID（防非 HEAD 分支漂移与部分写入）；
//! - W3A-P0-08：危险 tracking fetch refspec（写入本地 `refs/heads/*`）拦截；
//! - W3A-P1-10：不可变会话令牌全程贯穿（关仓重开后旧会话拒绝）；
//! - W3A-P1-11：全零 40/64 位 OID 拒绝与仓库对象格式长度校验；
//! - W3A-P1-12：`push.followTags=true`、`push.recurseSubmodules=only`、`submodule.recurse=true` 配置隔离防越权；
//! - W3A-P1-13：过期 `[up to date]` 必判租约过期拒推 + 服务端策略 `[remote rejected]` 与 Hook 失败精确区分；
//! - W3A-P1-14：在途取消（bare 仓 `post-receive` Hook 屏障）后只读对账精准回报 `confirmed_written` 与 `autoRetryAllowed=false`；
//! - W3A-P2-02：同会话确认后经 `repo_fetch_in_state` 推进再强推、真实 `pre-push` 进程计数证明零重试、终态帧唯一计数、D0 诱饵与 smoke 往返。

use super::*;
use crate::ipc::{FetchRequest, ForcePushWithLeaseRequest, SyncAuthMode, SyncStreamFrame};

fn is_sync_terminal_frame(frame: &SyncStreamFrame) -> bool {
    matches!(
        frame,
        SyncStreamFrame::Completed { .. }
            | SyncStreamFrame::Failed { .. }
            | SyncStreamFrame::Cancelled { .. }
    )
}

fn assert_strict_unique_terminal_and_monotonic_seq(frames: &[SyncStreamFrame]) {
    let terminal_count = frames.iter().filter(|f| is_sync_terminal_frame(f)).count();
    assert_eq!(
        terminal_count, 1,
        "sync stream MUST emit exactly ONE terminal frame, got {terminal_count}: {frames:?}"
    );
    assert!(
        frames.last().is_some_and(is_sync_terminal_frame),
        "terminal frame MUST be the very last frame, got {frames:?}"
    );
    let mut prev_seq = 0u64;
    for frame in frames {
        let seq = match frame {
            SyncStreamFrame::Progress { seq, .. }
            | SyncStreamFrame::AuthWaiting { seq, .. }
            | SyncStreamFrame::Completed { seq, .. }
            | SyncStreamFrame::Failed { seq, .. }
            | SyncStreamFrame::Cancelled { seq, .. } => *seq,
        };
        assert!(seq > prev_seq, "frame seq must strictly increase: {frames:?}");
        prev_seq = seq;
    }
}

#[test]
fn c07_force_push_args_builder_and_porcelain_verdict_enforce_strict_invariants() {
    let oid_x = "a".repeat(40);
    let oid_local = "b".repeat(40);
    let zero_40 = "0".repeat(40);
    let zero_64 = "0".repeat(64);

    let locked_url = "https://example.com/team/repo.git";
    let (args, dst_ref) = build_safe_force_push_with_lease_git_args(
        "origin",
        locked_url,
        "feature/rewrite",
        &oid_local.to_ascii_uppercase(),
        "refs/heads/feature/rewrite",
        &oid_x.to_ascii_uppercase(),
    )
    .expect("valid force-with-lease args");

    assert_eq!(dst_ref, "refs/heads/feature/rewrite");
    let str_args: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    let expected_lease_flag = format!("--force-with-lease=refs/heads/feature/rewrite:{oid_x}");
    assert!(
        str_args.contains(&expected_lease_flag),
        "argv must contain explicit lease flag '{expected_lease_flag}', got {str_args:?}"
    );
    assert!(str_args.contains(&"push.followTags=false".to_string()));
    assert!(str_args.contains(&"push.recurseSubmodules=no".to_string()));
    assert!(str_args.contains(&"submodule.recurse=false".to_string()));
    assert!(str_args.contains(&"--no-follow-tags".to_string()));
    assert!(str_args.contains(&"--no-recurse-submodules".to_string()));
    assert!(str_args.contains(&"--porcelain".to_string()));
    assert!(str_args.contains(&"--progress".to_string()));
    // W3A-R3-P1-15：保留命名远端名以维持 pre-push Hook（$1=remote, $2=url）与远端配置语义，
    // 同时在 push 子命令之前通过 `-c remote.<name>.mirror=false`、`-c remote.<name>.pushurl=` 清空并锁定唯一推送 URL
    let push_pos = str_args
        .iter()
        .position(|a| a == "push")
        .expect("must contain 'push' subcommand");
    let pre_push = &str_args[..push_pos];
    let mirror_idx = pre_push
        .windows(2)
        .position(|w| w[0] == "-c" && w[1] == "remote.origin.mirror=false")
        .expect("must inject -c remote.origin.mirror=false before push");
    let clear_pushurl_idx = pre_push
        .windows(2)
        .position(|w| w[0] == "-c" && w[1] == "remote.origin.pushurl=")
        .expect("must inject -c remote.origin.pushurl= before push to clear existing pushurls");
    let locked_pushurl_kv = format!("remote.origin.pushurl={locked_url}");
    let set_pushurl_idx = pre_push
        .windows(2)
        .position(|w| w[0] == "-c" && w[1] == locked_pushurl_kv)
        .expect("must inject -c remote.origin.pushurl=<locked_url> before push");
    assert!(
        mirror_idx < push_pos && clear_pushurl_idx < set_pushurl_idx,
        "pushurl clear MUST precede locked pushurl assignment before push: {str_args:?}"
    );
    let dash_pos = str_args
        .iter()
        .position(|a| a == "--")
        .expect("must contain '--' separator");
    assert_eq!(
        str_args.get(dash_pos + 1).map(String::as_str),
        Some("origin"),
        "push target after '--' must keep named remote 'origin', got {str_args:?}"
    );
    // W3A-R2-P0-11：refspec 源提交必须使用 `<oid>^{commit}` 消歧表达式，杜绝与同名本地分支冲突
    assert_eq!(
        str_args.get(dash_pos + 2).map(String::as_str),
        Some(format!("{oid_local}^{{commit}}:refs/heads/feature/rewrite").as_str()),
        "refspec must use disambiguated <oid>^{{commit}} expression, got {str_args:?}"
    );

    // 含 `=` 远端名不得走 `-c remote.<name>.*`（改由命令构造阶段经 GIT_CONFIG_COUNT 注入），位置参数仍保留远端名
    let (eq_args, _) = build_safe_force_push_with_lease_git_args(
        "team=main",
        locked_url,
        "feature/rewrite",
        &oid_local,
        "refs/heads/feature/rewrite",
        &oid_x,
    )
    .expect("remote containing '=' must build safe args without -c key splitting");
    let eq_str_args: Vec<String> = eq_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !eq_str_args
            .iter()
            .any(|a| a.starts_with("remote.team=main.")),
        "remote containing '=' must not emit -c remote.<name>.* overrides: {eq_str_args:?}"
    );
    let eq_dash = eq_str_args
        .iter()
        .position(|a| a == "--")
        .expect("eq args must contain '--'");
    assert_eq!(
        eq_str_args.get(eq_dash + 1).map(String::as_str),
        Some("team=main")
    );

    // 严禁出现任何裸 lease、--force、-f、--no-verify、--mirror、--all 或 +refspec
    for forbidden in [
        "--force-with-lease",
        "--force",
        "-f",
        "--mirror",
        "--all",
        "--no-verify",
    ] {
        assert!(
            !str_args.iter().any(|a| a == forbidden),
            "forbidden flag '{forbidden}' must never appear in {str_args:?}"
        );
    }
    assert!(
        !str_args.iter().any(|a| a.starts_with('+')),
        "force refspec prefix '+' must never appear in {str_args:?}"
    );

    // 拒绝空、非法、全零 40/64 位 OID、路径/URL 远端别名与不可锁定推送目标（W3A-P0-07 / W3A-P1-11 / W3A-R2-P0-05）
    for bad_oid in ["", "1234567", &"g".repeat(40), "HEAD", &zero_40, &zero_64] {
        assert!(
            build_safe_force_push_with_lease_git_args(
                "origin",
                locked_url,
                "main",
                &oid_local,
                "refs/heads/main",
                bad_oid
            )
            .is_err(),
            "bad expectedRemoteOid '{bad_oid}' must be rejected"
        );
        assert!(
            build_safe_force_push_with_lease_git_args(
                "origin",
                locked_url,
                "main",
                bad_oid,
                "refs/heads/main",
                &oid_x
            )
            .is_err(),
            "bad expectedLocalOid '{bad_oid}' must be rejected"
        );
    }
    for bad_remote in [".", "..", "/tmp/bare.git", "file:///tmp/bare.git"] {
        assert!(
            build_safe_force_push_with_lease_git_args(
                bad_remote,
                locked_url,
                "main",
                &oid_local,
                "refs/heads/main",
                &oid_x
            )
            .is_err()
        );
    }
    for bad_locked_url in ["", "origin", "bare.git", "--upload-pack=evil", "ext::sh -c id"] {
        assert!(
            build_safe_force_push_with_lease_git_args(
                "origin",
                bad_locked_url,
                "main",
                &oid_local,
                "refs/heads/main",
                &oid_x
            )
            .is_err(),
            "unlockable push url '{bad_locked_url}' must be rejected"
        );
    }

    // Porcelain 解析严格核对唯一源表达式 `<oid>^{commit}`、目标引用、合法标记与进程状态（W3A-P1-13 / W3A-R2-P0-11 / W3A-R2-P1-09）
    let stale_stdout = format!(
        "To /tmp/bare.git\n!\t{oid_local}^{{commit}}:refs/heads/main\t[rejected] (stale info)\nDone\n"
    );
    assert!(parse_force_push_lease_porcelain_rejected(
        &stale_stdout,
        "refs/heads/main",
        &oid_local,
        &oid_x,
    ));

    let up_to_date_local_stdout = format!(
        "To /tmp/bare.git\n=\t{oid_local}^{{commit}}:refs/heads/main\t[up to date]\nDone\n"
    );
    assert!(
        matches!(
            evaluate_force_push_porcelain(
                &up_to_date_local_stdout,
                "refs/heads/main",
                &oid_local,
                &oid_x,
                true
            ),
            ForcePushPorcelainVerdict::StaleLeaseRejected { .. }
        ),
        "up-to-date when local != expected_remote MUST be classified as stale lease rejection"
    );
    // W3A-R2-P1-09：修复原测试假阳性——源字段为 oid_local 但预期源传 oid_x 时必须被拒绝，严禁忽略源字段！
    assert!(
        matches!(
            evaluate_force_push_porcelain(
                &up_to_date_local_stdout,
                "refs/heads/main",
                &oid_x,
                &oid_x,
                true
            ),
            ForcePushPorcelainVerdict::UnexpectedOutcome { .. }
        ),
        "mismatched porcelain source OID MUST NOT be accepted as UpToDateMatchingExpected"
    );
    // 当 porcelain 源字段与预期源/预期远端均严格匹配 oid_x 且退出码为 0 时才判为 UpToDateMatchingExpected
    let up_to_date_matching_stdout = format!(
        "To /tmp/bare.git\n=\t{oid_x}^{{commit}}:refs/heads/main\t[up to date]\nDone\n"
    );
    assert_eq!(
        evaluate_force_push_porcelain(
            &up_to_date_matching_stdout,
            "refs/heads/main",
            &oid_x,
            &oid_x,
            true
        ),
        ForcePushPorcelainVerdict::UpToDateMatchingExpected
    );
    // `=` 路径在进程非零退出时绝不可判为成功！
    assert!(
        matches!(
            evaluate_force_push_porcelain(
                &up_to_date_matching_stdout,
                "refs/heads/main",
                &oid_x,
                &oid_x,
                false
            ),
            ForcePushPorcelainVerdict::UnexpectedOutcome { .. }
        ),
        "up-to-date with non-zero exit status MUST NOT return success"
    );
    // `-` 删除标记与 `*` 新建标记绝不可计作目标成功更新！
    for illegal_flag in ["-", "*"] {
        let illegal_stdout = format!(
            "To /tmp/bare.git\n{illegal_flag}\t{oid_local}^{{commit}}:refs/heads/main\t[deleted]\nDone\n"
        );
        assert!(
            matches!(
                evaluate_force_push_porcelain(
                    &illegal_stdout,
                    "refs/heads/main",
                    &oid_local,
                    &oid_x,
                    true
                ),
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    partial_write: true,
                    ..
                }
            ),
            "flag '{illegal_flag}' MUST be classified as UnexpectedOutcome with partial_write=true"
        );
    }

    let partial_stdout = format!(
        "To /tmp/a.git\n+\t{oid_local}^{{commit}}:refs/heads/main\t1111..2222 (forced update)\nTo /tmp/b.git\n!\t{oid_local}^{{commit}}:refs/heads/main\t[rejected] (stale info)\nDone\n"
    );
    assert!(
        matches!(
            evaluate_force_push_porcelain(
                &partial_stdout,
                "refs/heads/main",
                &oid_local,
                &oid_x,
                false
            ),
            ForcePushPorcelainVerdict::UnexpectedOutcome {
                partial_write: true,
                ..
            }
        ),
        "mixed success + rejection MUST be reported as partial write, NOT clean rejection"
    );
}

#[test]
fn c07_same_session_fetch_zero_retry_count_unique_terminal_and_reconfirm_success() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = DualCloneBareFixture::new("turret-m12-c07-dual-same-session");
        let oid_x = fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let push_url = fx.origin_push_url(&fx.clone_a);

        // 1. 先打开克隆 A 会话并修改本地提交（确认阶段锁定 expectedRemoteOid = X 与 expectedLocalOid = oid_a_rewrite）
        fs::write(fx.clone_a.join("app.txt"), b"v1-rewritten-by-a\n").expect("write A");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(
            &fx.clone_a,
            &["commit", "--amend", "-m", "feat: rewritten by A"],
        );
        let oid_a_rewrite = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        assert_ne!(oid_a_rewrite, oid_x);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c07-dual-d0");
        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (_handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone A BEFORE fetch");

        // 安装本地计数 pre-push Hook（不阻止推送，仅精确记录实际启动的 git push 次数，证明零重试！）
        let count_file = d0.active_dir.join("pre_push_count.log");
        let local_hooks_dir = fx.clone_a.join(".git").join("hooks");
        fs::create_dir_all(&local_hooks_dir).expect("create local hooks dir");
        let pre_push_hook = local_hooks_dir.join("pre-push");
        fs::write(
            &pre_push_hook,
            format!(
                "#!/bin/sh\necho 1 >> \"{}\"\nexit 0\n",
                count_file.to_string_lossy()
            ),
        )
        .expect("write counting pre-push hook");
        platform::set_executable_permissions(&pre_push_hook).expect("chmod pre-push");
        let read_push_count = || -> usize {
            fs::read_to_string(&count_file)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        };

        // 2. B 推送 Y 到远端 bare 仓
        fs::write(fx.clone_b.join("app.txt"), b"v2-pushed-by-b\n").expect("write B");
        fx.git_ok_in(&fx.clone_b, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_b, &["commit", "-m", "feat: commit Y by B"]);
        fx.git_ok_in(&fx.clone_b, &["push", "origin", "main"]);
        let oid_y = fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        assert_ne!(oid_y, oid_x);

        // 3. 在同一会话内通过 repo_fetch_with_sink_in_state 执行后台 Fetch，将本地 tracking ref 推进到 Y！
        let fetch_resp = crate::commands::repo_fetch_with_sink_in_state(
            &app_state,
            FetchRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-bg-fetch".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect("background fetch in same session");
        assert_eq!(
            fx.git_stdout_in(&fx.clone_a, &["rev-parse", "refs/remotes/origin/main"]),
            oid_y
        );

        // 4. A 仍以先前锁定的 expectedRemoteOid = X 执行强推：必须被拒、仅启动 1 次 git push、终态帧唯一且远端保持在 Y
        let frames_stale: Arc<StdMutex<Vec<SyncStreamFrame>>> = Arc::new(StdMutex::new(Vec::new()));
        let frames_stale_cb = Arc::clone(&frames_stale);
        let stale_resp = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_a_rewrite.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-stale-lease".to_string(),
                expected_state_version: fetch_resp.snapshot.state_version,
            },
            move |frame| {
                frames_stale_cb.lock().expect("lock frames").push(frame);
            },
        )
        .await
        .expect("stale force-with-lease must return structured rejected response");

        assert!(stale_resp.rejected_non_fast_forward);
        assert_eq!(
            read_push_count(),
            1,
            "stale lease rejection MUST invoke git push exactly ONCE (zero auto-retry)"
        );
        assert_eq!(
            fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_y
        );
        {
            let recorded = frames_stale.lock().expect("lock frames");
            assert_strict_unique_terminal_and_monotonic_seq(&recorded);
            assert!(matches!(
                recorded.last(),
                Some(SyncStreamFrame::Completed { .. })
            ));
        }

        // 5. 预取消：0 次额外 git push 启动、终态帧唯一且为 Cancelled、remoteOutcome == "not_started"
        let cancel_op_id = "op-c07-pre-cancelled".to_string();
        let cancel_status = crate::cancel_repo_operation(&cancel_op_id, Some(&snap0.repo_id))
            .expect("record pre-cancel");
        assert_eq!(cancel_status, crate::OperationCancelStatus::RecordedPreCancel);

        let frames_cancel: Arc<StdMutex<Vec<SyncStreamFrame>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let frames_cancel_cb = Arc::clone(&frames_cancel);
        let cancel_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "main".to_string(),
                expected_local_oid: oid_a_rewrite.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_y.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: cancel_op_id,
                expected_state_version: stale_resp.snapshot.state_version,
            },
            move |frame| {
                frames_cancel_cb.lock().expect("lock frames").push(frame);
            },
        )
        .await
        .expect_err("pre-cancelled force push must fail with Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(
            cancel_err.details.as_ref().expect("details")["remoteOutcome"],
            "not_started"
        );
        assert_eq!(read_push_count(), 1, "pre-cancelled push must spawn 0 processes");
        {
            let recorded = frames_cancel.lock().expect("lock frames");
            assert_strict_unique_terminal_and_monotonic_seq(&recorded);
            assert!(matches!(
                recorded.last(),
                Some(SyncStreamFrame::Cancelled { .. })
            ));
        }

        // 6. 重新确认远端为 Y 后安全强推成功（通过 smoke 分发同步验证真实双向 JSON 往返）
        let ok_json = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_force_push_with_lease",
            serde_json::json!({
                "request": {
                    "repoId": snap0.repo_id,
                    "remoteName": "origin",
                    "expectedPushUrl": push_url,
                    "localBranch": "main",
                    "expectedLocalOid": oid_a_rewrite,
                    "remoteRef": "refs/heads/main",
                    "expectedRemoteOid": oid_y,
                    "authMode": "nonInteractive",
                    "operationId": "op-c07-valid-lease-smoke",
                    "expectedStateVersion": stale_resp.snapshot.state_version,
                },
                "onEvent": { "kind": "channel", "id": "ch-c07-smoke" }
            }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke force-with-lease with matching Y should succeed");
        assert_eq!(ok_json["rejectedNonFastForward"], false);
        assert_eq!(read_push_count(), 2);
        assert_eq!(
            fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_a_rewrite
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c07_p0_07_08_p1_11_12_remote_url_source_oid_fetch_refspec_and_config_guards() {
    let rt = build_test_rt();
    rt.block_on(async {
        let fx = DualCloneBareFixture::new("turret-m12-c07-guards");
        let oid_x = fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
        let push_url = fx.origin_push_url(&fx.clone_a);

        // 在 feature 分支制造提交 A，而 HEAD 留在 main，测试非 HEAD 源分支漂移（W3A-P0-07 场景 C）
        fx.git_ok_in(&fx.clone_a, &["checkout", "-b", "feature"]);
        fs::write(fx.clone_a.join("app.txt"), b"feature A\n").expect("write feature A");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "-m", "feat: feature A"]);
        let feat_a = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
        fx.git_ok_in(&fx.clone_a, &["tag", "-a", "v1.0.0", "-m", "reachable tag"]);
        fx.git_ok_in(&fx.clone_a, &["checkout", "main"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c07-guards-d0");
        let app_state = d0.create_app_state(fx.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(&fx.clone_a, None)
            .await
            .expect("open clone A");

        // 1. 未配置的远端别名必须拒绝（W3A-P0-07 场景 A）
        let unconf_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap0.repo_id.clone(),
                remote_name: "ghost-remote".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-unconfigured-remote".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("unconfigured remote name must be rejected");
        assert_eq!(unconf_err.code, AppErrorCode::InvalidInput);

        // 2. SHA-1 仓库传入 64 位非全零 OID 必须被写锁对象格式校验拦截（W3A-P1-11）
        let snap_cur = handle.latest_snapshot();
        let sha256_mismatch_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_cur.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: "a".repeat(64),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: "b".repeat(64),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-sha256-on-sha1".to_string(),
                expected_state_version: snap_cur.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("64-char OID on SHA-1 repo must be rejected");
        assert_eq!(sha256_mismatch_err.code, AppErrorCode::InvalidInput);

        // 3. 多 pushurl 配置必须拒绝（W3A-P0-07 场景 B）
        let extra_bare = d0.active_dir.join("extra-bare.git");
        fs::create_dir_all(&extra_bare).expect("mkdir extra bare");
        fx.git_ok_in(&extra_bare, &["init", "--bare", "--template=", "-b", "main"]);
        fx.git_ok_in(
            &fx.clone_a,
            &["remote", "set-url", "--add", "--push", "origin", &push_url],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                &extra_bare.to_string_lossy(),
            ],
        );
        let snap_cur = handle.latest_snapshot();
        let multi_url_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_cur.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-multi-pushurl".to_string(),
                expected_state_version: snap_cur.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("multiple pushurls must be rejected");
        assert_eq!(multi_url_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            multi_url_err.details.as_ref().expect("details")["reason"],
            "multiple_push_urls_not_allowed"
        );
        // 清理多余 pushurl，只留漂移后的错误 pushurl -> 返回 StaleState
        fx.git_ok_in(
            &fx.clone_a,
            &["config", "--local", "--unset-all", "remote.origin.pushurl"],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                &extra_bare.to_string_lossy(),
            ],
        );
        let snap_cur = handle.latest_snapshot();
        let drifted_url_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_cur.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-drifted-pushurl".to_string(),
                expected_state_version: snap_cur.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("drifted pushUrl must be rejected with StaleState");
        assert_eq!(drifted_url_err.code, AppErrorCode::StaleState);
        assert_eq!(
            drifted_url_err.details.as_ref().expect("details")["reason"],
            "push_url_drifted"
        );
        // 恢复唯一正确 pushurl
        fx.git_ok_in(
            &fx.clone_a,
            &["config", "--local", "--unset-all", "remote.origin.pushurl"],
        );

        // 4. 危险 tracking fetch refspec（直接写入 refs/heads/other）与间接符号引用链（refs/remotes/origin/main -> refs/heads/other）均必须拒绝（W3A-P0-08 / W3A-R2-P0-06）
        fx.git_ok_in(&fx.clone_a, &["branch", "other", &oid_x]);
        let heads_snapshot_before = fx.git_readonly_stdout_in(
            &fx.clone_a,
            &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &[
                "config",
                "--local",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/main:refs/heads/other",
            ],
        );
        let snap_cur = handle.latest_snapshot();
        let unsafe_fetch_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_cur.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-unsafe-fetch-refspec".to_string(),
                expected_state_version: snap_cur.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("dangerous fetch refspec targeting local refs/heads/* must be rejected");
        assert_eq!(unsafe_fetch_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            unsafe_fetch_err.details.as_ref().expect("details")["reason"],
            "unsafe_remote_fetch_refspec"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.clone_a,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
            ),
            heads_snapshot_before,
            "all local heads must remain unchanged after direct unsafe refspec rejection"
        );
        // 恢复标准 fetch refspec，再构造表面合规但实际为指向 refs/heads/other 的间接符号引用 tracking ref（W3A-R2-P0-06）
        fx.git_ok_in(
            &fx.clone_a,
            &["config", "--local", "--replace-all", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &["symbolic-ref", "refs/remotes/origin/main", "refs/heads/other"],
        );
        let snap_sym = handle.refresh_snapshot(None).await.expect("refresh symref");
        let unsafe_symref_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_sym.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-unsafe-tracking-symref".to_string(),
                expected_state_version: snap_sym.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("tracking ref symref pointing to local refs/heads/other must be rejected");
        assert_eq!(unsafe_symref_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            unsafe_symref_err.details.as_ref().expect("details")["reason"],
            "unsafe_remote_tracking_symref"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(
                &fx.clone_a,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"],
            ),
            heads_snapshot_before,
            "all local heads must remain unchanged after indirect tracking symref rejection"
        );
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            oid_x
        );
        // 清理测试构造的危险符号引用，恢复普通 tracking 引用
        fx.git_ok_in(
            &fx.clone_a,
            &["update-ref", "--no-deref", "-d", "refs/remotes/origin/main"],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &["update-ref", "refs/remotes/origin/main", &oid_x],
        );

        // 5. 本地非 HEAD 分支 `feature` 外部漂移到另一提交 B，而 HEAD 留在 main（HEAD/Index/版本均未变）-> 必须拒绝（W3A-P0-07 场景 C）
        let snap_before_drift = handle.refresh_snapshot(None).await.expect("refresh");
        fx.git_ok_in(&fx.clone_a, &["update-ref", "refs/heads/feature", &oid_x]);
        let drifted_src_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_before_drift.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url.clone(),
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x.clone(),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-drifted-source-branch".to_string(),
                expected_state_version: snap_before_drift.state_version,
            },
            |_| {},
        )
        .await
        .expect_err("drifted local source branch OID must be rejected with StaleState");
        assert_eq!(drifted_src_err.code, AppErrorCode::StaleState);
        assert_eq!(
            drifted_src_err.details.as_ref().expect("details")["reason"],
            "local_source_branch_drifted"
        );
        // 恢复 feature 指向 feat_a
        fx.git_ok_in(&fx.clone_a, &["update-ref", "refs/heads/feature", &feat_a]);

        // 6. W3A-P1-12：配置 push.followTags=true、push.recurseSubmodules=only 与 submodule.recurse=true
        //    安全强推必须仍成功推送父仓目标分支，且绝不附带推送可达附注标签 v1.0.0！
        fx.git_ok_in(&fx.clone_a, &["config", "--local", "push.followTags", "true"]);
        fx.git_ok_in(
            &fx.clone_a,
            &["config", "--local", "push.recurseSubmodules", "only"],
        );
        fx.git_ok_in(
            &fx.clone_a,
            &["config", "--local", "submodule.recurse", "true"],
        );

        let snap_cfg = handle.refresh_snapshot(None).await.expect("refresh cfg");
        let push_ok = crate::commands::repo_force_push_with_lease_with_sink_in_state(
            &app_state,
            ForcePushWithLeaseRequest {
                repo_id: snap_cfg.repo_id.clone(),
                remote_name: "origin".to_string(),
                expected_push_url: push_url,
                local_branch: "feature".to_string(),
                expected_local_oid: feat_a.clone(),
                remote_ref: "refs/heads/main".to_string(),
                expected_remote_oid: oid_x,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-c07-ignore-extra-push-config".to_string(),
                expected_state_version: snap_cfg.state_version,
            },
            |_| {},
        )
        .await
        .expect("force push must override push.followTags and push.recurseSubmodules=only");
        assert!(!push_ok.rejected_non_fast_forward);
        assert_eq!(
            fx.git_readonly_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
            feat_a,
            "parent repo branch MUST be updated despite push.recurseSubmodules=only"
        );
        let bare_tags = fx.git_readonly_stdout_in(&fx.bare_dir, &["tag", "-l"]);
        assert!(
            bare_tags.is_empty(),
            "annotated tag v1.0.0 MUST NOT be pushed despite push.followTags=true, got '{bare_tags}'"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c07_p1_13_14_10_stale_up_to_date_remote_policy_in_flight_cancel_reconcile_and_closed_session() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. W3A-P1-13a：A 确认远端是 X、本地准备推 Z；B 先把完全相同的 Z 推到远端 -> Git 报 [up to date]，Turret 必判租约过期拒推！
        {
            let fx = DualCloneBareFixture::new("turret-m12-c07-p113-uptodate");
            let oid_x = fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            let push_url = fx.origin_push_url(&fx.clone_a);

            // A 与 B 以完全相同的提交内容与固定时间戳产生完全相同的提交 OID Z
            for dir in [&fx.clone_a, &fx.clone_b] {
                fs::write(dir.join("app.txt"), b"identical-commit-Z\n").expect("write Z");
                fx.git_ok_in(dir, &["add", "app.txt"]);
                fx.git_ok_in(dir, &["commit", "-m", "feat: identical Z"]);
            }
            let oid_z_a = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);
            let oid_z_b = fx.git_stdout_in(&fx.clone_b, &["rev-parse", "HEAD"]);
            assert_eq!(oid_z_a, oid_z_b, "fixed test identity/date yields identical commit OID Z");
            fx.git_ok_in(&fx.clone_b, &["push", "origin", "main"]);
            assert_eq!(
                fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]),
                oid_z_a
            );

            let d0 = D0IsolatedAppDataPair::new("turret-m12-c07-p113a-d0");
            let app_state = d0.create_app_state(fx.isolated_git_envs());
            let (_handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open A");

            let resp = crate::commands::repo_force_push_with_lease_with_sink_in_state(
                &app_state,
                ForcePushWithLeaseRequest {
                    repo_id: snap0.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url,
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_z_a,
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_x, // 已过期！远端实际已是 Z
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-c07-stale-uptodate".to_string(),
                    expected_state_version: snap0.state_version,
                },
                |_| {},
            )
            .await
            .expect("stale up-to-date should return structured rejected response");
            assert!(
                resp.rejected_non_fast_forward,
                "stale expectedRemoteOid=X with remote already at Z MUST set rejectedNonFastForward=true"
            );
            d0.assert_decoy_untouched();
        }

        // 2. W3A-P1-13b：远端策略 receive.denyNonFastForwards=true 返回 [remote rejected] -> 绝不误报 HookFailed！
        //    以及远端 pre-receive Hook 拒绝 -> 精准归类 HookFailed！
        {
            let fx = DualCloneBareFixture::new("turret-m12-c07-p113-policy");
            let oid_x = fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            let push_url = fx.origin_push_url(&fx.clone_a);

            fs::write(fx.clone_a.join("app.txt"), b"rewritten-for-policy\n").expect("write");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: rewrite"]);
            let oid_rewritten = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

            // 在 bare 仓开启服务端禁止非快进策略（非 Hook！）
            fx.git_ok_in(
                &fx.bare_dir,
                &["config", "--local", "receive.denyNonFastForwards", "true"],
            );

            let d0 = D0IsolatedAppDataPair::new("turret-m12-c07-p113b-d0");
            let app_state = d0.create_app_state(fx.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open A");

            let policy_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
                &app_state,
                ForcePushWithLeaseRequest {
                    repo_id: snap0.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url.clone(),
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_rewritten.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_x.clone(),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-c07-remote-policy-deny".to_string(),
                    expected_state_version: snap0.state_version,
                },
                |_| {},
            )
            .await
            .expect_err("receive.denyNonFastForwards must return error");
            assert_eq!(
                policy_err.code,
                AppErrorCode::GitCliFailed,
                "server policy rejection MUST NOT be misclassified as HookFailed"
            );
            assert_eq!(
                policy_err.details.as_ref().expect("details")["reason"],
                "remote_policy_rejected"
            );

            // 关闭策略，改为真实远端 pre-receive Hook 拒绝 -> 必须分类为 HookFailed！
            fx.git_ok_in(
                &fx.bare_dir,
                &["config", "--local", "receive.denyNonFastForwards", "false"],
            );
            let bare_hooks_dir = fx.bare_dir.join("hooks");
            fs::create_dir_all(&bare_hooks_dir).expect("create bare hooks dir");
            let pre_receive = bare_hooks_dir.join("pre-receive");
            fs::write(
                &pre_receive,
                "#!/bin/sh\necho \"custom pre-receive hook declined\" >&2\nexit 1\n",
            )
            .expect("write pre-receive");
            platform::set_executable_permissions(&pre_receive).expect("chmod pre-receive");

            let snap1 = handle.latest_snapshot();
            let hook_err = crate::commands::repo_force_push_with_lease_with_sink_in_state(
                &app_state,
                ForcePushWithLeaseRequest {
                    repo_id: snap1.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url,
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_rewritten,
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_x,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-c07-remote-hook-deny".to_string(),
                    expected_state_version: snap1.state_version,
                },
                |_| {},
            )
            .await
            .expect_err("remote pre-receive hook rejection must fail");
            assert_eq!(hook_err.code, AppErrorCode::HookFailed);
            d0.assert_decoy_untouched();
        }

        // 3. W3A-P1-14 & W3A-P1-10：在途取消（post-receive 屏障：远端引用已更新后再取消客户端）+ 关仓重开旧会话拒绝
        {
            let fx = DualCloneBareFixture::new("turret-m12-c07-p114-inflight");
            let oid_x = fx.git_stdout_in(&fx.bare_dir, &["rev-parse", "refs/heads/main"]);
            let push_url = fx.origin_push_url(&fx.clone_a);

            fs::write(fx.clone_a.join("app.txt"), b"rewritten-inflight\n").expect("write");
            fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
            fx.git_ok_in(&fx.clone_a, &["commit", "--amend", "-m", "feat: inflight"]);
            let oid_new = fx.git_stdout_in(&fx.clone_a, &["rev-parse", "HEAD"]);

            let d0 = D0IsolatedAppDataPair::new("turret-m12-c07-p114-d0");
            let app_state = d0.create_app_state(fx.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("open A");

            let entered_flag = d0.active_dir.join("post_receive_entered");
            let release_flag = d0.active_dir.join("post_receive_release");
            let bare_hooks_dir = fx.bare_dir.join("hooks");
            fs::create_dir_all(&bare_hooks_dir).expect("create bare hooks dir");
            let post_receive = bare_hooks_dir.join("post-receive");
            fs::write(
                &post_receive,
                format!(
                    "#!/bin/sh\ntouch \"{}\"\ni=0\nwhile [ $i -lt 200 ]; do\n  if [ -f \"{}\" ]; then exit 0; fi\n  sleep 0.05\n  i=$((i + 1))\ndone\nexit 0\n",
                    entered_flag.to_string_lossy(),
                    release_flag.to_string_lossy(),
                ),
            )
            .expect("write post-receive barrier hook");
            platform::set_executable_permissions(&post_receive).expect("chmod post-receive");

            let op_id = "op-c07-inflight-cancel".to_string();
            let repo_id = snap0.repo_id.clone();
            let frames: Arc<StdMutex<Vec<SyncStreamFrame>>> = Arc::new(StdMutex::new(Vec::new()));
            let frames_cb = Arc::clone(&frames);

            let app_for_task = app_state.clone();
            let op_for_task = op_id.clone();
            let repo_for_task = repo_id.clone();
            let url_for_task = push_url.clone();
            let oid_new_for_task = oid_new.clone();
            let oid_x_for_task = oid_x.clone();
            let push_task = tokio::spawn(async move {
                crate::commands::repo_force_push_with_lease_with_sink_in_state(
                    &app_for_task,
                    ForcePushWithLeaseRequest {
                        repo_id: repo_for_task,
                        remote_name: "origin".to_string(),
                        expected_push_url: url_for_task,
                        local_branch: "main".to_string(),
                        expected_local_oid: oid_new_for_task,
                        remote_ref: "refs/heads/main".to_string(),
                        expected_remote_oid: oid_x_for_task,
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: op_for_task,
                        expected_state_version: snap0.state_version,
                    },
                    move |frame| {
                        frames_cb.lock().expect("lock frames").push(frame);
                    },
                )
                .await
            });

            // 确定性等待远端已实际写入引用并进入 post-receive Hook，然后立即触发在途取消
            let wait_deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !entered_flag.exists() && std::time::Instant::now() < wait_deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                entered_flag.exists(),
                "post-receive hook must have been entered after remote ref update"
            );

            let cancel_outcome = crate::cancel_repo_operation(&op_id, Some(&repo_id))
                .expect("signal in-flight cancel");
            assert_eq!(cancel_outcome, crate::OperationCancelStatus::CancelledActive);

            let push_res = push_task.await.expect("join push task");
            let _ = fs::write(&release_flag, b"done");

            let cancel_err =
                push_res.expect_err("in-flight cancelled force push must return Cancelled");
            assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
            let details = cancel_err
                .details
                .as_ref()
                .expect("in-flight cancel must carry reconciliation details");
            assert_eq!(
                details["clientProcessState"], "exited_confirmed",
                "reconciliation MUST report client exit confirmation state separately"
            );
            assert_eq!(
                details["observedRemoteState"], "matches_target_commit",
                "reconciliation MUST report observed remote ref matching target commit"
            );
            assert_eq!(
                details["writeAttribution"], "unproven",
                "single ls-remote observation MUST NOT claim unproven write attribution"
            );
            assert_eq!(
                details["remoteOutcome"], "uncertain_observed_target",
                "reconciliation MUST honestly report uncertain observed target instead of over-claiming"
            );
            assert_eq!(details["remoteWritePossible"], true);
            assert_eq!(details["observedRemoteOid"], oid_new);
            assert_eq!(details["autoRetryAllowed"], false);

            {
                let recorded = frames.lock().expect("lock frames");
                assert_strict_unique_terminal_and_monotonic_seq(&recorded);
                assert!(matches!(
                    recorded.last(),
                    Some(SyncStreamFrame::Cancelled { .. })
                ));
            }

            // W3A-P1-10：关仓重开后旧会话令牌不可再用于安全强推
            let old_token = handle.session_token();
            assert!(app_state.repo_manager.close_repo(&repo_id));
            let (reopened_handle, reopened_snap) = app_state
                .repo_manager
                .open_repo_handle(&fx.clone_a, None)
                .await
                .expect("reopen repo");
            let stale_sess_err = force_push_with_lease_for_session_with_env(
                &reopened_handle,
                &old_token,
                ForcePushWithLeaseRequest {
                    repo_id: reopened_snap.repo_id.clone(),
                    remote_name: "origin".to_string(),
                    expected_push_url: push_url,
                    local_branch: "main".to_string(),
                    expected_local_oid: oid_new.clone(),
                    remote_ref: "refs/heads/main".to_string(),
                    expected_remote_oid: oid_new,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-c07-stale-session".to_string(),
                    expected_state_version: reopened_snap.state_version,
                },
                |_| {},
                &[],
                None,
            )
            .await
            .expect_err("stale session token after reopen must be rejected");
            assert_eq!(stale_sess_err.code, AppErrorCode::StaleState);

            d0.assert_decoy_untouched();
        }
    });
}
