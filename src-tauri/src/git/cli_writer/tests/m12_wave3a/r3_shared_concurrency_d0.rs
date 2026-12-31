//! M1.2 Wave 3A 第 3/4 轮回归测试（共享基础设施）：
//! - W3A-R2-P1-13 / W3A-R3-P1-11：SessionLaunchPermit 统一锁序 `session -> launch_gate` 零 `sleep` 双向确定性屏障无死锁验证；
//! - W3A-R2-P1-14：取消-spawn 空档闭合（`pre_spawn_check` 内取消阻止 spawn + 启动前/后取消语义区分）；
//! - W3A-R2-P1-15 / W3A-R3-P1-12：同实例 Smoke 数据目录访问审计、可失败诱饵只读/写入监测、一致性守卫与完整真值探针敏感性反证。

use super::*;
use crate::git::cli_writer::sync_exec::run_sync_git_command_with_pre_spawn;
use crate::git::cli_writer::sync_progress::SyncFrameEmitter;
use crate::git::cli_writer::wave3a_support::acquire_wave3a_spawn_permit;
use crate::ipc::{ResetCommitRequest, ResetMode, SyncAuthMode, WindowKind};
use crate::repo_manager::WriteContext;
use std::sync::{mpsc, Barrier};

#[test]
fn r3_p1_13_session_launch_permit_bidirectional_barriers_never_deadlock() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p113-lock-order", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-p113-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());

        // 双向竞争 1：写线程先经真实 `try_acquire_current_session_launch_permit` 持有 `launch_gate`，
        // 关仓线程经真实 `close_repo` 取得 `window_bindings -> registry -> session` 后命中 `before_close_launch_gate_hook` 撞上 `launch_gate`；
        // 全程双 `Barrier` + `mpsc::recv_timeout(3s)` 零 `sleep`，验证 `permit` 未释放前关仓未完成、释放后双方确定性无死锁退出且 `token.is_closed()`。
        {
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo for bidirectional barrier 1");
            let token = handle.session_token();
            let repo_id = snap.repo_id.clone();

            let b_permit_held = Arc::new(Barrier::new(2));
            let b_close_at_gate = Arc::new(Barrier::new(2));
            let close_done = Arc::new(AtomicBool::new(false));

            let b_close_at_gate_hook = Arc::clone(&b_close_at_gate);
            handle.set_before_close_launch_gate_hook_for_test(move || {
                // 此时关仓线程已持有 `window_bindings -> registry -> session`，即将调用 `token.mark_closed()` 争抢 `launch_gate`
                b_close_at_gate_hook.wait();
            });

            let (writer_tx, writer_rx) = mpsc::channel();
            let (close_tx, close_rx) = mpsc::channel();

            let b_permit_held_w = Arc::clone(&b_permit_held);
            let b_close_at_gate_w = Arc::clone(&b_close_at_gate);
            let close_done_w = Arc::clone(&close_done);
            let handle_for_writer = Arc::clone(&handle);
            let token_for_writer = Arc::clone(&token);

            let writer_thread = std::thread::spawn(move || {
                let permit = handle_for_writer
                    .try_acquire_current_session_launch_permit(&token_for_writer)
                    .expect("活跃会话必须成功获取 launch permit");
                b_permit_held_w.wait();
                // 同步等到关仓线程已持 `session` 锁并抵达 `token.mark_closed()` 前
                b_close_at_gate_w.wait();
                assert!(
                    !close_done_w.load(Ordering::Acquire),
                    "持有 SessionLaunchPermit 期间 close_repo 不得提前完成"
                );
                drop(permit);
                writer_tx.send(()).expect("notify writer finished");
            });

            let b_permit_held_c = Arc::clone(&b_permit_held);
            let close_done_c = Arc::clone(&close_done);
            let mgr_for_close = Arc::clone(&app_state.repo_manager);
            let close_thread = std::thread::spawn(move || {
                b_permit_held_c.wait();
                let closed = mgr_for_close.close_repo(&repo_id);
                assert!(closed, "close_repo 必须成功关闭目标仓库会话");
                close_done_c.store(true, Ordering::Release);
                close_tx.send(()).expect("notify close finished");
            });

            writer_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("竞争 1 写线程在 3 秒内未退出，疑似死锁");
            close_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("竞争 1 关仓线程在 3 秒内未退出，疑似与 SessionLaunchPermit 死锁");
            writer_thread
                .join()
                .expect("writer thread must exit cleanly");
            close_thread.join().expect("close thread must exit cleanly");
            assert!(token.is_closed(), "关仓完成后会话令牌必须处于关闭态");
        }

        // 双向竞争 2A：关仓线程先持 `session` 锁但尚未 `mark_closed()`，写线程调用 `try_acquire_current_session_launch_permit`
        // 通过 `token.is_closed()` 快速预检并命中 `before_acquire_session_lock_hook` 撞上 `session` 锁；
        // 随后关仓执行 `mark_closed()` 并释放 `session`，写线程确定性返回 `None`（无死锁、绝不穿透签发许可）。
        {
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("reopen repo for bidirectional barrier 2A");
            let token = handle.session_token();
            let repo_id = snap.repo_id.clone();

            let b_close_holding_session = Arc::new(Barrier::new(2));
            let b_writer_at_session_lock = Arc::new(Barrier::new(2));

            let b_close_hold_hook = Arc::clone(&b_close_holding_session);
            let b_writer_at_lock_close = Arc::clone(&b_writer_at_session_lock);
            handle.set_before_close_launch_gate_hook_for_test(move || {
                b_close_hold_hook.wait();
                b_writer_at_lock_close.wait();
            });

            let b_writer_at_lock_writer = Arc::clone(&b_writer_at_session_lock);
            handle.set_before_acquire_session_lock_hook_for_test(move || {
                // 此时写线程已通过 `token.is_closed()` 快检，即将争抢 `session` 锁
                b_writer_at_lock_writer.wait();
            });

            let (close_tx, close_rx) = mpsc::channel();
            let (writer_tx, writer_rx) = mpsc::channel();

            let mgr_for_close = Arc::clone(&app_state.repo_manager);
            let close_thread = std::thread::spawn(move || {
                let closed = mgr_for_close.close_repo(&repo_id);
                assert!(closed, "竞争 2A close_repo 必须成功");
                close_tx.send(()).expect("notify close 2A finished");
            });

            let b_close_hold_w = Arc::clone(&b_close_holding_session);
            let handle_for_writer = Arc::clone(&handle);
            let token_for_writer = Arc::clone(&token);
            let writer_thread = std::thread::spawn(move || {
                b_close_hold_w.wait();
                let permit =
                    handle_for_writer.try_acquire_current_session_launch_permit(&token_for_writer);
                writer_tx
                    .send(permit.is_none())
                    .expect("notify writer 2A finished");
            });

            close_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("竞争 2A 关仓线程超时，疑似死锁");
            let rejected = writer_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("竞争 2A 写线程超时，疑似死锁");
            close_thread.join().expect("close 2A thread must exit");
            writer_thread.join().expect("writer 2A thread must exit");
            assert!(
                rejected,
                "关仓持 session 期间通过快检撞锁的写线程在关仓完成后必须确定性返回 None"
            );
            assert!(token.is_closed());
        }

        // 双向竞争 2B：同向验证真实 Wave 3A 写启动屏障 `acquire_wave3a_spawn_permit` 在并发关仓持 `session` 撞锁时
        // 确定性返回 `StaleState` 且零死锁。
        {
            let (handle, snap) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("reopen repo for bidirectional barrier 2B");
            let token = handle.session_token();
            let repo_id = snap.repo_id.clone();

            let b_close_holding_session = Arc::new(Barrier::new(2));
            let b_writer_at_session_lock = Arc::new(Barrier::new(2));

            let b_close_hold_hook = Arc::clone(&b_close_holding_session);
            let b_writer_at_lock_close = Arc::clone(&b_writer_at_session_lock);
            handle.set_before_close_launch_gate_hook_for_test(move || {
                b_close_hold_hook.wait();
                b_writer_at_lock_close.wait();
            });

            let b_writer_at_lock_writer = Arc::clone(&b_writer_at_session_lock);
            handle.set_before_acquire_session_lock_hook_for_test(move || {
                b_writer_at_lock_writer.wait();
            });

            let write_ctx = WriteContext {
                repo_id: repo_id.clone(),
                operation_id: "op-r3-p111-spawn-permit-race".to_string(),
                worktree_root: handle.worktree_root().to_path_buf(),
                git_dir: handle.git_dir().to_path_buf(),
                common_dir: handle.common_dir().to_path_buf(),
                is_linked_worktree: handle.is_linked_worktree(),
                env_state: handle.env_state().clone(),
                git_env_overrides: handle.git_env_overrides(),
                cancel: None,
                base_state_version: snap.state_version,
                base_index_version: snap.index_version,
            };

            let (close_tx, close_rx) = mpsc::channel();
            let (writer_tx, writer_rx) = mpsc::channel();

            let mgr_for_close = Arc::clone(&app_state.repo_manager);
            let close_thread = std::thread::spawn(move || {
                let closed = mgr_for_close.close_repo(&repo_id);
                assert!(closed, "竞争 2B close_repo 必须成功");
                close_tx.send(()).expect("notify close 2B finished");
            });

            let b_close_hold_w = Arc::clone(&b_close_holding_session);
            let handle_for_writer = Arc::clone(&handle);
            let token_for_writer = Arc::clone(&token);
            let writer_thread = std::thread::spawn(move || {
                b_close_hold_w.wait();
                let outcome = acquire_wave3a_spawn_permit(
                    &handle_for_writer,
                    &token_for_writer,
                    &write_ctx,
                    "测试并发关仓屏障",
                )
                .map(|_| ());
                writer_tx.send(outcome).expect("notify writer 2B finished");
            });

            close_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("竞争 2B 关仓线程超时，疑似死锁");
            let permit_res = writer_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("竞争 2B acquire_wave3a_spawn_permit 超时，疑似死锁");
            close_thread.join().expect("close 2B thread must exit");
            writer_thread.join().expect("writer 2B thread must exit");
            let stale_err =
                permit_res.expect_err("并发关仓后 acquire_wave3a_spawn_permit 必须拒绝签发许可");
            assert_eq!(stale_err.code, AppErrorCode::StaleState);
            assert!(token.is_closed());
        }

        // 变体 2C（活跃态持 `session` 竞争）：保留 `with_session_lock_held_for_test`，
        // 改用 `before_acquire_session_lock_hook` 双 `Barrier` + `mpsc::recv_timeout(3s)` 零 `sleep`，验证释锁后确定性拿到 `Some(permit)`。
        {
            let (handle, _) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("reopen repo for active session holder barrier 2C");
            let token = handle.session_token();

            let b_holding_session = Arc::new(Barrier::new(2));
            let b_acquirer_at_lock = Arc::new(Barrier::new(2));

            let b_acquirer_at_lock_hook = Arc::clone(&b_acquirer_at_lock);
            handle.set_before_acquire_session_lock_hook_for_test(move || {
                b_acquirer_at_lock_hook.wait();
            });

            let (holder_tx, holder_rx) = mpsc::channel();
            let (acquirer_tx, acquirer_rx) = mpsc::channel();

            let b_holding_h = Arc::clone(&b_holding_session);
            let b_acquirer_h = Arc::clone(&b_acquirer_at_lock);
            let handle_for_holder = Arc::clone(&handle);
            let holder_thread = std::thread::spawn(move || {
                handle_for_holder.with_session_lock_held_for_test(|| {
                    b_holding_h.wait();
                    // 等申请线程过快检并抵达 `session` 锁前再释锁
                    b_acquirer_h.wait();
                });
                holder_tx.send(()).expect("notify holder 2C finished");
            });

            let b_holding_a = Arc::clone(&b_holding_session);
            let handle_for_acquirer = Arc::clone(&handle);
            let token_for_acquirer = Arc::clone(&token);
            let acquirer_thread = std::thread::spawn(move || {
                b_holding_a.wait();
                let permit = handle_for_acquirer
                    .try_acquire_current_session_launch_permit(&token_for_acquirer);
                let acquired = permit.is_some();
                drop(permit);
                acquirer_tx
                    .send(acquired)
                    .expect("notify acquirer 2C finished");
            });

            holder_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("变体 2C holder 线程超时，疑似死锁");
            let acquired = acquirer_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("变体 2C acquirer 线程超时，疑似死锁");
            holder_thread.join().expect("session holder must exit");
            acquirer_thread.join().expect("acquirer must exit");
            assert!(
                acquired,
                "活跃会话释放 session 锁后必须确定性拿到 Some(SessionLaunchPermit)"
            );
        }

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_p1_14_cancel_during_pre_spawn_check_blocks_spawn_and_distinguishes_started_cancel() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p114-cancel-spawn", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-p114-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. ProcessRunner: 在 `pre_spawn_check` 回调内部触发取消后仍返回 Ok(()) -> 绝不可 spawn 子进程！
        let runner = ProcessRunner::new(repo.env_state.clone())
            .with_extra_envs(repo.isolated_git_envs());
        let cancel_1 = CancellationToken::new();
        let cancel_1_cb = cancel_1.clone();
        let spawned_1 = AtomicBool::new(false);
        let cmd_1 = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["rev-parse", "HEAD"],
            &repo.isolated_git_envs(),
        );
        let out_1 = runner
            .run_command_tracking_spawn_with_post_spawn(
                cmd_1,
                Some(&cancel_1),
                Some(Duration::from_secs(5)),
                Some(&spawned_1),
                move || {
                    cancel_1_cb.cancel();
                    Ok(())
                },
                || {
                    panic!("on_spawned MUST NOT be invoked when cancelled during pre_spawn_check");
                },
            )
            .await
            .expect("cancelled before spawn should return Ok(cancelled output)");
        assert!(out_1.cancelled);
        assert!(
            !spawned_1.load(Ordering::Acquire),
            "process MUST NOT spawn when cancel happens during pre_spawn_check"
        );

        // 2. SyncExec: `run_sync_git_command_with_pre_spawn` 同样在 `pre_spawn_check` 内取消后绝不 spawn！
        let cancel_2 = CancellationToken::new();
        let cancel_2_cb = cancel_2.clone();
        let cmd_2 = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["rev-parse", "HEAD"],
            &repo.isolated_git_envs(),
        );
        let emitter = Arc::new(SyncFrameEmitter::new("op-r3-p114-sync".to_string(), |_| {}));
        let sync_out = run_sync_git_command_with_pre_spawn(
            &repo.env_state,
            cmd_2,
            emitter,
            SyncAuthMode::NonInteractive,
            &cancel_2,
            Duration::from_secs(5),
            move || {
                cancel_2_cb.cancel();
                Ok(())
            },
        )
        .await
        .expect("sync exec cancelled during pre_spawn_check");
        assert!(!sync_out.spawned, "sync command MUST NOT spawn after cancel");
        assert!(sync_out.output.cancelled);

        // 3. 本地写入口（Reset）：在 `before_spawn` 钩子取消 -> 启动前零写入取消，明确标注 `writeStarted == false`
        let c1_oid = snap0.head_oid.clone().expect("c1 oid");
        repo.write_file("tracked.txt", b"c2 for cancel test\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let c2_oid = snap1.head_oid.clone().expect("c2 oid");

        let cancel_3 = CancellationToken::new();
        let cancel_3_hook = cancel_3.clone();
        let token = handle.session_token();
        let err_before = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Mixed,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r3-p114-reset-cancel".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            Some(&cancel_3),
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    cancel_3_hook.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("reset cancelled right before spawn must return Cancelled");
        assert_eq!(err_before.code, AppErrorCode::Cancelled);
        assert_eq!(
            repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
            c2_oid,
            "zero write must occur when cancelled before spawn"
        );

        // 同时直接校验 `build_cancelled_write_error` 明确区分启动前与启动后语义
        let pre_err = crate::git::cli_writer::wave3a_support::build_cancelled_write_error(
            "op-pre",
            "git reset",
            false,
        );
        assert_eq!(pre_err.details.as_ref().expect("pre details")["writeStarted"], false);
        assert_eq!(
            pre_err.details.as_ref().expect("pre details")["writeOutcomeUncertain"],
            false
        );
        let post_err = crate::git::cli_writer::wave3a_support::build_cancelled_write_error(
            "op-post",
            "git reset",
            true,
        );
        assert_eq!(post_err.details.as_ref().expect("post details")["writeStarted"], true);
        assert_eq!(
            post_err.details.as_ref().expect("post details")["writeOutcomeUncertain"],
            true
        );
        assert_eq!(
            post_err.details.as_ref().expect("post details")["autoRetryAllowed"],
            false
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_p1_15_d0_smoke_isolation_decoy_detection_and_readonly_probe_optional_locks_audit() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p115-d0-audit", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-p115-d0");

        // 1. 构造唯一 `smoke_state` 传入同实例 `execute_ipc_smoke_report_in_state`（含全部 11 个 Wave 3A 命令、
        //    真实 `bookmarks_list_in_state` 与 `layout_load_in_state`），审计该唯一实例访问日志严格全部落在 `active_dir` 内、诱饵零读写命中！
        let smoke_state = d0.create_app_state(repo.isolated_git_envs());
        let report = crate::AppState::execute_ipc_smoke_report_in_state(
            &smoke_state,
            Ok(d0.active_dir.clone()),
            Some("main".to_string()),
            "r3-d0-isolation-audit",
        )
        .await
        .expect("isolated same-state smoke report must pass");
        assert!(report.passed);
        assert_eq!(
            report.bootstrap.app_data_dir,
            d0.active_dir.to_string_lossy()
        );
        let trash_target = smoke_state
            .resolve_trash_target()
            .expect("isolated smoke state must resolve isolated trash target");
        assert!(matches!(
            trash_target,
            crate::platform::TrashTarget::IsolatedDir(_)
        ));

        let access_log = smoke_state.data_dir_access_log_snapshot();
        assert!(
            !access_log.is_empty(),
            "同实例 Smoke 执行后持久化应用数据目录访问日志不得为空"
        );
        for required_op in [
            "app_bootstrap",
            "resolve_bookmark_data_dir",
            "bookmarks_list",
            "layout_load",
            "resolve_trash_target",
        ] {
            assert!(
                access_log.iter().any(|(op, _)| op == required_op),
                "同实例访问日志缺少关键操作 '{required_op}'，当前日志: {access_log:?}"
            );
        }

        let active_canon = fs::canonicalize(&d0.active_dir).expect("canonicalize active_dir");
        let decoy_canon = fs::canonicalize(&d0.decoy_dir).expect("canonicalize decoy_dir");
        for (op, accessed_path) in &access_log {
            assert!(
                accessed_path == &active_canon || accessed_path.starts_with(&active_canon),
                "同实例操作 '{op}' 访问了 active_dir 之外的路径 '{}' (active='{}')",
                accessed_path.display(),
                active_canon.display()
            );
            assert!(
                !(accessed_path == &decoy_canon || accessed_path.starts_with(&decoy_canon)),
                "同实例操作 '{op}' 严禁触碰诱饵目录 '{}'",
                accessed_path.display()
            );
        }

        // 1b. 验证 `smoke.rs` 目录一致性守卫：当入参 `app_data_dir` 与 `smoke_state` 绑定目录不一致时按 fail-closed 返回 `InvalidInput` 且不触碰诱饵
        let mismatch_bootstrap_err = crate::desktop::dispatch_ipc_smoke_in_state(
            &smoke_state,
            "app_bootstrap",
            serde_json::json!({}),
            Some(d0.decoy_dir.clone()),
        )
        .await
        .expect_err("app_bootstrap 入参与 state 绑定目录不一致时必须 fail-closed 拒绝");
        assert_eq!(mismatch_bootstrap_err.code, AppErrorCode::InvalidInput);

        let mismatch_layout_err = crate::desktop::dispatch_ipc_smoke_in_state(
            &smoke_state,
            "layout_load",
            serde_json::json!({ "repoId": null, "windowKind": "main" }),
            Some(d0.decoy_dir.clone()),
        )
        .await
        .expect_err("layout_load 入参与 state 绑定目录不一致时必须 fail-closed 拒绝");
        assert_eq!(mismatch_layout_err.code, AppErrorCode::InvalidInput);

        d0.assert_no_accidental_decoy_read(&smoke_state).await;
        d0.assert_decoy_untouched();

        // 2a. 只读误访反证（`bookmarks_list_in_state`）：仅执行只读查询、零写入时，`assert_decoy_untouched()` 必须确定性 panic 失败！
        {
            let probe_d0_bm = D0IsolatedAppDataPair::new("turret-m12-r3-p112-decoy-ro-bm");
            let wrong_bm_state = crate::AppState::with_data_dir(&probe_d0_bm.decoy_dir);
            let wrong_read = crate::commands::bookmarks_list_in_state(&wrong_bm_state)
                .await
                .expect("wrong state reads decoy bookmarks");
            assert!(
                wrong_read
                    .folders
                    .iter()
                    .any(|f| f.id == "turret-d0-decoy-sentinel"),
                "错误绑定诱饵目录时 bookmarks_list 应读到哨兵分组"
            );
            let readonly_bm_caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                probe_d0_bm.assert_decoy_untouched();
            }));
            assert!(
                readonly_bm_caught.is_err(),
                "仅对诱饵目录执行只读 bookmarks_list_in_state 后，assert_decoy_untouched() 必须确定性 panic 失败"
            );
        }

        // 2b. 只读误访反证（`layout_load_in_state`）：仅执行只读布局加载、零写入时，`assert_decoy_untouched()` 必须确定性 panic 失败！
        {
            let probe_d0_layout = D0IsolatedAppDataPair::new("turret-m12-r3-p112-decoy-ro-layout");
            let wrong_layout_state = crate::AppState::with_data_dir(&probe_d0_layout.decoy_dir);
            let wrong_layout = wrong_layout_state
                .layout_load_in_state(None, WindowKind::Main)
                .expect("wrong state reads decoy layout-store.json");
            assert_eq!(
                wrong_layout.width, 1444,
                "错误绑定诱饵目录时 layout_load_in_state 应读到诱饵布局哨兵"
            );
            let readonly_layout_caught =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    probe_d0_layout.assert_decoy_untouched();
                }));
            assert!(
                readonly_layout_caught.is_err(),
                "仅对诱饵目录执行只读 layout_load_in_state 后，assert_decoy_untouched() 必须确定性 panic 失败"
            );
        }

        // 2c. 写入误访反证：向错误绑定诱饵目录的 `AppState` 写入书签，`assert_decoy_untouched()` 必须确定性 panic 失败！
        {
            let probe_d0_wr = D0IsolatedAppDataPair::new("turret-m12-r3-p112-decoy-write");
            let wrong_state = crate::AppState::with_data_dir(&probe_d0_wr.decoy_dir);
            let mutated = crate::commands::bookmarks_mutate_in_state(
                &wrong_state,
                crate::ipc::BookmarkMutationRequest::AddBookmark {
                    name: "Wrong Target Bookmark".to_string(),
                    worktree_path: repo.path().to_string_lossy().into_owned(),
                    folder_id: None,
                },
            )
            .await;
            assert!(mutated.is_ok());
            let detected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                probe_d0_wr.assert_decoy_untouched();
            }));
            assert!(
                detected.is_err(),
                "decoy sentinel MUST detect accidental writes to decoy directory"
            );
        }

        // 3. 使用跨平台透明 git_spy 审计二进制实测验证全部只读探针（含 remote get-url / tag -l / fsck / branch --list / for-each-ref / show-ref 等）
        //    均真实传入 `GIT_OPTIONAL_LOCKS=0`、`--no-optional-locks` 与完整隔离环境变量！
        let spy_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p115-git-spy");
        let is_windows = platform::current_platform() == PlatformTarget::Windows;
        let spy_exe = spy_dir.path().join(if is_windows { "git.exe" } else { "git" });
        let spy_log = spy_dir.path().join("spy.jsonl");
        let real_git = repo.env_state.resolve_git_program(None);
        fs::write(&spy_exe, build_cross_platform_git_spy_binary_bytes()).expect("write spy exe");
        platform::set_executable_permissions(&spy_exe).expect("chmod spy exe");
        fs::write(
            spy_dir.path().join("git_spy.cfg"),
            format!("{real_git}\n{}\n", spy_log.display()),
        )
        .expect("write git_spy.cfg");

        let spy_env = EnvFixState::with_prepended_path_for_test(spy_dir.path().to_path_buf());
        repo.git_ok(&["remote", "add", "origin", "https://example.invalid/repo.git"]);
        repo.git_ok(&["tag", "v0.1.0"]);

        let readonly_probes: &[&[&str]] = &[
            &["remote", "get-url", "--push", "origin"],
            &["tag", "-l"],
            &["fsck", "--no-progress"],
            &["branch", "--list"],
            &["stash", "list"],
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
            &["status", "--porcelain=v2", "-z", "--branch"],
            &["ls-files", "--stage", "-z"],
            &["rev-parse", "HEAD"],
            &["for-each-ref", "--format=%(refname)%00%(objectname)%00%(symref)"],
        ];
        for probe_args in readonly_probes {
            let out = build_isolated_test_git_cmd(
                &spy_env,
                repo.path(),
                probe_args,
                &repo.isolated_git_envs(),
            )
            .output()
            .expect("run audited readonly probe");
            assert!(
                out.status.success(),
                "audited readonly probe {probe_args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        let log_raw = fs::read_to_string(&spy_log).expect("read git spy audit log");
        let records: Vec<serde_json::Value> = log_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("parse spy jsonl"))
            .collect();
        assert_eq!(records.len(), readonly_probes.len());
        for (idx, rec) in records.iter().enumerate() {
            assert_eq!(
                rec["optionalLocks"], "0",
                "probe #{idx} ({:?}) MUST execute with GIT_OPTIONAL_LOCKS=0",
                readonly_probes[idx]
            );
            assert!(
                rec["argv"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "--no-optional-locks")),
                "probe #{idx} ({:?}) MUST pass --no-optional-locks",
                readonly_probes[idx]
            );
            assert_eq!(rec["nosystem"], "1");
            assert_eq!(rec["home"], path_for_git_env(&repo.home_dir).to_string_lossy().as_ref());
            assert_eq!(
                rec["global"],
                path_for_git_env(&repo.empty_gitconfig).to_string_lossy().as_ref()
            );
        }

        // 4. W3A-R3-P1-12 完整真值探针敏感性反证：分别修改任意 ref、原始 `.git/index` 字节（仅改标志位不改 stage/status）
        //    与工作区文件（含被 `.gitignore` 忽略文件与普通修改），以及 stash reflog，断言 `readonly_git_truth_probe` 前后确定性不等！
        let truth_repo = TempGitRepo::new("turret-m12-r3-p112-truth-probe", true);
        truth_repo.write_file(".gitignore", b"ignored_truth.bin\n");
        truth_repo.write_file("ignored_truth.bin", b"ignored-v1");
        truth_repo.git_ok(&["add", ".gitignore"]);
        truth_repo.git_ok(&["commit", "-m", "chore: add gitignore for truth probe"]);

        let base_truth = readonly_git_truth_probe(
            &truth_repo.env_state,
            truth_repo.path(),
            &truth_repo.isolated_git_envs(),
        );
        assert_eq!(base_truth.head_oid.len(), 40);
        assert!(!base_truth.head_raw_bytes.is_empty());
        assert!(!base_truth.all_refs.is_empty());
        assert!(base_truth.stash_reflog.is_none());
        assert!(base_truth.raw_index_bytes.is_some());
        assert!(!base_truth.worktree_entries.is_empty());

        // 4a. 修改任意 ref（HEAD / status / stage 均不变，唯有 all_refs 变化）
        truth_repo.git_ok(&["update-ref", "refs/heads/truth-probe-extra", "HEAD"]);
        let after_ref_truth = readonly_git_truth_probe(
            &truth_repo.env_state,
            truth_repo.path(),
            &truth_repo.isolated_git_envs(),
        );
        assert_eq!(after_ref_truth.head_oid, base_truth.head_oid);
        assert_eq!(after_ref_truth.ls_files_stage_z, base_truth.ls_files_stage_z);
        assert_ne!(after_ref_truth.all_refs, base_truth.all_refs);
        assert_ne!(
            after_ref_truth, base_truth,
            "修改任意 ref 后完整真值探针必须判定前后不等"
        );
        truth_repo.git_ok(&["update-ref", "-d", "refs/heads/truth-probe-extra"]);

        // 4b. 修改原始 `.git/index` 字节（通过 `--assume-unchanged` 仅改 index 标志位与校验和，不改 status/stage/HEAD/worktree）
        truth_repo.git_ok(&["update-index", "--assume-unchanged", "tracked.txt"]);
        let after_index_truth = readonly_git_truth_probe(
            &truth_repo.env_state,
            truth_repo.path(),
            &truth_repo.isolated_git_envs(),
        );
        assert_eq!(after_index_truth.status_v2_z, base_truth.status_v2_z);
        assert_eq!(after_index_truth.ls_files_stage_z, base_truth.ls_files_stage_z);
        assert_ne!(after_index_truth.raw_index_bytes, base_truth.raw_index_bytes);
        assert_ne!(
            after_index_truth, base_truth,
            "修改原始 .git/index 字节后完整真值探针必须判定前后不等"
        );
        truth_repo.git_ok(&["update-index", "--no-assume-unchanged", "tracked.txt"]);

        // 4c. 修改工作区被忽略文件（`status --porcelain=v2` 不可见，唯有 `worktree_entries` 字节捕获）
        truth_repo.write_file("ignored_truth.bin", b"ignored-v2-mutated");
        let after_ignored_wt_truth = readonly_git_truth_probe(
            &truth_repo.env_state,
            truth_repo.path(),
            &truth_repo.isolated_git_envs(),
        );
        assert_eq!(after_ignored_wt_truth.status_v2_z, base_truth.status_v2_z);
        assert_ne!(
            after_ignored_wt_truth.worktree_entries,
            base_truth.worktree_entries
        );
        assert_ne!(
            after_ignored_wt_truth, base_truth,
            "修改工作区被忽略文件内容后完整真值探针必须判定前后不等"
        );

        // 4d. 修改已跟踪工作区文件并验证 stash reflog 采集
        truth_repo.write_file("tracked.txt", b"mutated tracked worktree bytes\n");
        let after_wt_truth = readonly_git_truth_probe(
            &truth_repo.env_state,
            truth_repo.path(),
            &truth_repo.isolated_git_envs(),
        );
        assert_ne!(after_wt_truth.worktree_entries, after_ignored_wt_truth.worktree_entries);
        assert_ne!(after_wt_truth, after_ignored_wt_truth);

        truth_repo.git_ok(&["stash", "push", "-m", "truth probe stash"]);
        let after_stash_truth = readonly_git_truth_probe(
            &truth_repo.env_state,
            truth_repo.path(),
            &truth_repo.isolated_git_envs(),
        );
        assert!(
            after_stash_truth.stash_reflog.as_ref().is_some_and(|raw| !raw.is_empty()),
            "存在 refs/stash 时必须采集非空 stash_reflog"
        );
        assert_ne!(after_stash_truth, after_ignored_wt_truth);

        d0.assert_decoy_untouched();
    });
}
