//! M2 Wave 1A 第 3 轮收敛内部单元与可控屏障回归测试（覆盖 R2-01, R2-02, R2-03, R2-04, R2-06, R2-07, R2-08, R2-13, R2-14, R2-19, R2-24）

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::super::capture::{
    capture_file_discard_pre_state, finalize_file_discard_undo_record, WorktreeFileCaptureInput,
};
use super::super::fs_safe::{
    capture_worktree_entry_state_sync, restore_worktree_files_guarded_async, WorktreeRestoreGuard,
};
use super::super::git_exec::{read_commit_parents_readonly, read_head_state_readonly};
use super::super::index_io::{
    set_index_before_lock_hook_for_test, set_index_publish_after_head_hook_for_test,
};
use super::super::probe::set_preview_after_identity_hook_for_test;
use super::super::stash_restore::{
    read_optional_file_bounded_sync, set_stash_restore_pre_publish_hook_for_test,
    verify_drop_stash_before_after_relation,
};
use super::super::types::{CapturedHeadState, CapturedStashEntry};
use super::super::worktree_plan::set_worktree_publish_item_hook_for_test;
use super::super::{UndoStackConfig, UndoStackStore};
use super::{build_unit_rt, run_git_in_dir, UnitRepoFixture, GLOBAL_UNDO_HOOK_SERIAL};
use crate::commands::{
    repo_close_in_state, repo_commit_in_state, repo_execute_undo_in_state,
    repo_get_snapshot_in_state, repo_get_undo_state_in_state, repo_list_stashes_in_state,
    repo_open_in_state, repo_preview_undo_in_state, repo_reset_commit_in_state,
    repo_stage_paths_in_state, repo_stash_drop_in_state, repo_stash_save_in_state,
};
use crate::env_fix::CancellationToken;
use crate::git::cli_writer::{
    commit_internal, reset_commit_with_hooks, stash_drop_with_hooks, ResetTestHooks,
    StashDropTestHooks,
};
use crate::ipc::{
    AppError, AppErrorCode, CommitRequest, DiscardFileOutcomeKind, DiscardFileResult,
    ExecuteUndoRequest, ResetCommitRequest, ResetMode, StagePathsRequest, StashDropRequest,
    StashListRequest, StashSaveRequest, UndoPreviewRequest, UndoStateRequest,
};
use crate::platform::{self, ExclusiveTempDir};

/// 串行化共享全局测试钩子的单元回归，避免多线程并行执行互相串扰
use GLOBAL_UNDO_HOOK_SERIAL as R3_HOOK_SERIAL;

struct HookCleanupGuard;
impl Drop for HookCleanupGuard {
    fn drop(&mut self) {
        set_stash_restore_pre_publish_hook_for_test(None);
        set_index_before_lock_hook_for_test(None);
        set_index_publish_after_head_hook_for_test(None);
        set_worktree_publish_item_hook_for_test(None);
        set_preview_after_identity_hook_for_test(None);
    }
}

#[test]
fn undo_r2_01_drop_stash_mid_restore_abort_preserves_other_stashes_and_reflog_timestamps() {
    let _serial = R3_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r201-stash");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open repo");

        // 创建 3 条不同内容的 Stash: [C, B, A]
        for (idx, label) in [(1, "stash-A"), (2, "stash-B"), (3, "stash-C")] {
            fs::write(fx.repo_dir.join("a.txt"), format!("content-{idx}\n")).expect("edit");
            let s = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let _ = repo_stash_save_in_state(
                &fx.state,
                StashSaveRequest {
                    repo_id: snap0.repo_id.clone(),
                    message: Some(label.to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-save-{idx}"),
                    expected_state_version: s.state_version,
                    expected_index_version: s.index_version,
                },
            )
            .await
            .expect("save stash");
        }

        let logs_path = fx.repo_dir.join(".git").join("logs").join("refs").join("stash");
        let original_logs = fs::read_to_string(&logs_path).expect("read original stash logs");
        let orig_lines: Vec<&str> = original_logs.lines().collect();
        assert_eq!(orig_lines.len(), 3, "expected 3 reflog lines for [A, B, C]");

        let list_before = repo_list_stashes_in_state(
            &fx.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        assert_eq!(list_before.stashes.len(), 3);
        let oid_c = list_before.stashes[0].stash_oid.clone();
        let oid_b = list_before.stashes[1].stash_oid.clone();
        let oid_a = list_before.stashes[2].stash_oid.clone();

        // 删除中间条目 B
        let snap_pre_drop = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh pre drop");
        let dropped = repo_stash_drop_in_state(
            &fx.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: oid_b.clone(),
                operation_id: "op-drop-b".to_string(),
                expected_state_version: snap_pre_drop.state_version,
                expected_index_version: snap_pre_drop.index_version,
            },
        )
        .await
        .expect("drop middle stash B");

        // 1. 注入原子发布前失败 -> 断言 C 和 A 完整无损保留在 refs/stash 中，栈顶记录未被消费
        let pv1 = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview stash undo");
        assert!(pv1.can_execute);

        set_stash_restore_pre_publish_hook_for_test(Some(Box::new(|| {
            Err(AppError::io_error("模拟中间 Stash 原子发布前故障"))
        })));
        let err = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv1.entry_id.clone(),
                revalidation_token: pv1.revalidation_token.clone(),
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-fail".to_string(),
                expected_state_version: dropped.snapshot.state_version,
                expected_index_version: Some(dropped.snapshot.index_version),
            },
        )
        .await
        .expect_err("injected failure must fail stash undo");
        assert_eq!(err.code, AppErrorCode::IoError);

        let list_after_fail = repo_list_stashes_in_state(
            &fx.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes after failure");
        let oids_after_fail: Vec<&str> = list_after_fail
            .stashes
            .iter()
            .map(|e| e.stash_oid.as_str())
            .collect();
        assert_eq!(
            oids_after_fail,
            vec![oid_c.as_str(), oid_a.as_str()],
            "R2-01: failure during mid-stash undo must never lose C or A"
        );

        // 2. 再次正常执行撤销 -> 精确恢复 [C, B, A] 且原始 reflog 字节（含 C 和 A 原始时间戳）100% 保持原样！
        let snap_retry = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh retry");
        let pv2 = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview retry");
        let _ = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv2.entry_id,
                revalidation_token: pv2.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-ok".to_string(),
                expected_state_version: snap_retry.state_version,
                expected_index_version: Some(snap_retry.index_version),
            },
        )
        .await
        .expect("undo middle stash succeeds");

        let list_restored = repo_list_stashes_in_state(
            &fx.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list restored");
        let oids_restored: Vec<&str> = list_restored
            .stashes
            .iter()
            .map(|e| e.stash_oid.as_str())
            .collect();
        assert_eq!(
            oids_restored,
            vec![oid_c.as_str(), oid_b.as_str(), oid_a.as_str()]
        );
        let restored_logs = fs::read_to_string(&logs_path).expect("read restored logs");
        assert_eq!(
            restored_logs, original_logs,
            "R2-01: atomic reflog restore must preserve original reflog timestamps & metadata"
        );
    });
}

#[test]
fn undo_r2_02_drop_stash_concurrent_insert_during_drop_never_deletes_new_stash() {
    let _serial = R3_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = HookCleanupGuard;

    // 1. 纯逻辑单测：写后列表与写前列表移除目标不严格匹配（含外部新增 D 或消息变化）一律拒绝入栈
    let pre = vec![
        CapturedStashEntry {
            oid: "c".repeat(40),
            message: "msg-c".to_string(),
        },
        CapturedStashEntry {
            oid: "b".repeat(40),
            message: "msg-b".to_string(),
        },
        CapturedStashEntry {
            oid: "a".repeat(40),
            message: "msg-a".to_string(),
        },
    ];
    let post_with_extra_d = vec![
        CapturedStashEntry {
            oid: "d".repeat(40),
            message: "msg-d".to_string(),
        },
        pre[0].clone(),
        pre[2].clone(),
    ];
    assert!(
        verify_drop_stash_before_after_relation(&"b".repeat(40), &pre, 1, &post_with_extra_d)
            .is_err(),
        "R2-02: extra stash D inserted after capture must fail relation check"
    );

    // 2. 真实写锁屏障：正向 Drop B 的 before_lock 期间外部插入新 Stash D -> Drop 重新定位并成功；
    // 撤销后必须恢复 [D, C, B, A]，绝不可删除外部新插入的 D！
    let fx = UnitRepoFixture::new("turret-r202-stash-race");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        for (idx, label) in [(1, "A"), (2, "B"), (3, "C")] {
            fs::write(fx.repo_dir.join("a.txt"), format!("v-{idx}\n")).expect("edit");
            let s = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let _ = repo_stash_save_in_state(
                &fx.state,
                StashSaveRequest {
                    repo_id: snap0.repo_id.clone(),
                    message: Some(label.to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-r202-save-{idx}"),
                    expected_state_version: s.state_version,
                    expected_index_version: s.index_version,
                },
            )
            .await
            .expect("save");
        }
        let list_before = repo_list_stashes_in_state(
            &fx.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list");
        let oid_c = list_before.stashes[0].stash_oid.clone();
        let oid_b = list_before.stashes[1].stash_oid.clone();
        let oid_a = list_before.stashes[2].stash_oid.clone();

        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let session = handle.session_token();
        let snap_pre = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");

        let repo_c = fx.repo_dir.clone();
        let home_c = fx.git_home.clone();
        let cfg_c = fx.global_cfg.clone();
        let inserted_d_oid = Arc::new(Mutex::new(String::new()));
        let inserted_d_clone = Arc::clone(&inserted_d_oid);

        let drop_resp = stash_drop_with_hooks(
            &handle,
            &session,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: oid_b.clone(),
                operation_id: "op-r202-drop-b".to_string(),
                expected_state_version: snap_pre.state_version,
                expected_index_version: snap_pre.index_version,
            },
            None,
            StashDropTestHooks {
                before_lock: Some(Box::new(move || {
                    fs::write(repo_c.join("a.txt"), "external-stash-D\n").expect("edit D");
                    run_git_in_dir(&repo_c, &home_c, &cfg_c, &["stash", "push", "-m", "D"]);
                    let d_oid =
                        run_git_in_dir(&repo_c, &home_c, &cfg_c, &["rev-parse", "refs/stash"]);
                    *inserted_d_clone
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = d_oid;
                })),
                after_prepare_before_commit: None,
            },
        )
        .await
        .expect("drop B with concurrent D insert succeeds");

        let oid_d = inserted_d_oid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(!oid_d.is_empty());

        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview undo after concurrent D");
        assert!(pv.can_execute);

        let _ = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r202-undo-b".to_string(),
                expected_state_version: drop_resp.snapshot.state_version,
                expected_index_version: Some(drop_resp.snapshot.index_version),
            },
        )
        .await
        .expect("undo B preserves D");

        let list_final = repo_list_stashes_in_state(
            &fx.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list final");
        let final_oids: Vec<&str> = list_final
            .stashes
            .iter()
            .map(|e| e.stash_oid.as_str())
            .collect();
        assert_eq!(
            final_oids,
            vec![
                oid_d.as_str(),
                oid_c.as_str(),
                oid_b.as_str(),
                oid_a.as_str()
            ],
            "R2-02: externally inserted stash D must survive undo of B"
        );
    });
}

#[test]
fn undo_r2_03_index_publish_rechecks_live_index_under_lock_prevents_overwriting_git_add() {
    let _serial = R3_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r203-idx-lock");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        fs::write(fx.repo_dir.join("c1.txt"), "commit-1\n").expect("write c1");
        let ref1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &fx.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["c1.txt".to_string()],
                operation_id: "op-r203-stage".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stage");
        let c1 = repo_commit_in_state(
            &fx.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: c1".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r203-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit");

        let head_before_undo = fx.run_git(&["rev-parse", "HEAD"]);
        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");

        // 在临时 Index 构造完毕、获取 index.lock 之前模拟外部执行 git add ext.txt 并释放锁
        let repo_c = fx.repo_dir.clone();
        let home_c = fx.git_home.clone();
        let cfg_c = fx.global_cfg.clone();
        set_index_before_lock_hook_for_test(Some(Box::new(move || {
            fs::write(repo_c.join("ext.txt"), "external-staged-payload\n").expect("write ext");
            run_git_in_dir(&repo_c, &home_c, &cfg_c, &["add", "ext.txt"]);
            Ok(())
        })));

        let err = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r203-undo".to_string(),
                expected_state_version: c1.state_version,
                expected_index_version: Some(c1.index_version),
            },
        )
        .await
        .expect_err("R2-03: concurrent git add before index.lock publish must be caught");
        assert_eq!(err.code, AppErrorCode::StaleState);

        // HEAD 绝未移动，且外部新暂存的 ext.txt 仍在真实 Index 中完整保留！
        assert_eq!(fx.run_git(&["rev-parse", "HEAD"]), head_before_undo);
        let staged_files = fx.run_git(&["diff", "--cached", "--name-only"]);
        assert!(
            staged_files.lines().any(|l| l == "ext.txt"),
            "R2-03: externally staged ext.txt must remain intact, got: {staged_files}"
        );
    });
}

#[test]
fn undo_r2_04_head_moved_index_publish_failure_rolls_back_head_even_when_cancelled() {
    let _serial = R3_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r204-rollback");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 构造一次 Hard Reset（既移动 HEAD 又改 Index，原先完全没有回滚！）
        fs::write(fx.repo_dir.join("base.txt"), "v2\n").expect("write v2");
        let r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &fx.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["base.txt".to_string()],
                operation_id: "op-r204-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
            },
        )
        .await
        .expect("stage");
        let c2 = repo_commit_in_state(
            &fx.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: v2".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r204-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit v2");
        let c1_oid = fx.run_git(&["rev-parse", "HEAD~1"]);

        let reset_resp = repo_reset_commit_in_state(
            &fx.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2.head_oid.clone().expect("c2 head oid"),
                operation_id: "op-r204-reset".to_string(),
                expected_state_version: c2.state_version,
                expected_index_version: c2.index_version,
            },
        )
        .await
        .expect("hard reset to c1");

        let index_bytes_before =
            fs::read(fx.repo_dir.join(".git").join("index")).expect("read index before");
        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview reset undo");

        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let session = handle.session_token();
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();

        // 在 HEAD 已移回 c2 之后立即触发取消，验证补偿回滚使用独立未取消上下文把 HEAD 完整回滚回 c1！
        set_index_publish_after_head_hook_for_test(Some(Box::new(move || {
            cancel_clone.cancel();
            Ok(())
        })));

        let err = super::super::execute_repo_undo(
            &handle,
            &session,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r204-undo-cancel".to_string(),
                expected_state_version: reset_resp.snapshot.state_version,
                expected_index_version: Some(reset_resp.snapshot.index_version),
            },
            Some(&cancel),
        )
        .await
        .expect_err("R2-04: cancelled index publish must fail and roll back HEAD");
        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("headRolledBack"))
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "R2-04: rollback must succeed with fresh non-cancelled context, err={err:?}"
        );
        assert_eq!(
            fx.run_git(&["rev-parse", "HEAD"]),
            c1_oid,
            "R2-04: HEAD must be rolled back to c1"
        );
        let index_bytes_after =
            fs::read(fx.repo_dir.join(".git").join("index")).expect("read index after");
        assert_eq!(
            index_bytes_after, index_bytes_before,
            "R2-04: real index bytes must remain untouched"
        );
    });
}

#[test]
fn undo_r2_06_and_r2_07_nested_dir_mid_flight_resave_and_dir_perm_symlink_swap_blocked() {
    let _serial = R3_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r206-r207");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");
        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let session = handle.session_token();

        // 1. R2-06：缺失预期指纹时必须拒绝恢复（不再放行 None）
        let guard_missing_fp = WorktreeRestoreGuard::new(
            &handle,
            &session,
            "op-r206-missing-fp".to_string(),
            None,
            HashMap::new(),
        );
        let miss_err = guard_missing_fp
            .verify_item_fingerprint_unchanged(b"base.txt", "base.txt", &[], &[])
            .expect_err("R2-06: missing expected fingerprint must be rejected");
        assert_eq!(miss_err.code, AppErrorCode::StaleState);

        // 2. R2-06：嵌套目录恢复两子文件之间，外部新建/保存第二个子文件 -> 必须立即中止并保留外部新文件！
        let dir_root = fx.repo_dir.join("bundle");
        fs::create_dir_all(dir_root.join("sub")).expect("mkdir bundle/sub");
        fs::write(dir_root.join("sub").join("a.txt"), "orig-a\n").expect("write a");
        fs::write(dir_root.join("sub").join("b.txt"), "orig-b\n").expect("write b");

        let store = UndoStackStore::new();
        let mut acc = 0usize;
        let captured_dir = capture_worktree_entry_state_sync(
            &fx.repo_dir,
            b"bundle",
            "bundle",
            &store,
            &mut acc,
        )
        .expect("capture bundle dir");
        fs::remove_dir_all(&dir_root).expect("remove bundle before restore");

        let item = super::super::types::CapturedFileUndoItem {
            repo_path: "bundle".to_string(),
            raw_path_bytes: b"bundle".to_vec(),
            display_path: "bundle".to_string(),
            is_tracked: false,
            pre_state: captured_dir.clone(),
            post_fingerprint: super::super::types::CapturedWorktreeEntryFingerprint::Missing,
            trashed_path: None,
        };
        let mut expected_fps = HashMap::new();
        expected_fps.insert(
            b"bundle".to_vec(),
            super::super::types::CapturedWorktreeEntryFingerprint::Missing,
        );
        expected_fps.insert(
            b"bundle/sub/a.txt".to_vec(),
            super::super::types::CapturedWorktreeEntryFingerprint::Missing,
        );
        expected_fps.insert(
            b"bundle/sub/b.txt".to_vec(),
            super::super::types::CapturedWorktreeEntryFingerprint::Missing,
        );

        let repo_for_resave = fx.repo_dir.clone();
        let triggered = Arc::new(AtomicBool::new(false));
        let triggered_c = Arc::clone(&triggered);
        set_worktree_publish_item_hook_for_test(Some(Box::new(move |path| {
            if path == "bundle/sub/b.txt" && !triggered_c.swap(true, Ordering::AcqRel) {
                fs::write(
                    repo_for_resave.join("bundle").join("sub").join("b.txt"),
                    "user-resaved-mid-flight\n",
                )
                .expect("write mid-flight resave");
            }
        })));

        let guard_nested = WorktreeRestoreGuard::new(
            &handle,
            &session,
            "op-r206-nested".to_string(),
            None,
            expected_fps.clone(),
        );
        let nested_err = restore_worktree_files_guarded_async(guard_nested, vec![item.clone()])
            .await
            .expect_err("R2-06: mid-flight resave on nested child must halt restore");
        assert_eq!(nested_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("bundle").join("sub").join("b.txt"))
                .expect("read protected b.txt"),
            "user-resaved-mid-flight\n"
        );
        set_worktree_publish_item_hook_for_test(None);

        // 3. R2-07：目录权限恢复前，若子目录被替换为指向仓库外的符号链接 -> 必须立即拒绝且绝不修改仓外目录权限！
        fs::remove_dir_all(&dir_root).expect("clean bundle");
        let outside_dir = ExclusiveTempDir::new("turret-r207-outside").expect("outside dir");
        let outside_path = outside_dir.path().to_path_buf();
        let outside_mode_before = platform::permissions_mode_fingerprint(
            &fs::metadata(&outside_path).expect("outside meta").permissions(),
        );

        let repo_for_swap = fx.repo_dir.clone();
        let outside_for_swap = outside_path.clone();
        let swapped = Arc::new(AtomicBool::new(false));
        let swapped_c = Arc::clone(&swapped);
        set_worktree_publish_item_hook_for_test(Some(Box::new(move |path| {
            if path == "dir-perm:bundle/sub" && !swapped_c.swap(true, Ordering::AcqRel) {
                let sub_path = repo_for_swap.join("bundle").join("sub");
                fs::remove_dir_all(&sub_path).expect("remove sub dir");
                platform::create_symlink_entry(&outside_for_swap, &sub_path, true)
                    .expect("swap sub with outside symlink");
            }
        })));

        let guard_perm = WorktreeRestoreGuard::new(
            &handle,
            &session,
            "op-r207-perm".to_string(),
            None,
            expected_fps,
        );
        let perm_err = restore_worktree_files_guarded_async(guard_perm, vec![item])
            .await
            .expect_err("R2-07: swapped symlink dir must block permission application");
        assert!(
            matches!(
                perm_err.code,
                AppErrorCode::InvalidInput | AppErrorCode::StaleState
            ),
            "unexpected error code for R2-07 symlink swap: {perm_err:?}"
        );
        let outside_mode_after = platform::permissions_mode_fingerprint(
            &fs::metadata(&outside_path).expect("outside meta after").permissions(),
        );
        assert_eq!(outside_mode_before, outside_mode_after);
    });
}

#[test]
fn undo_r2_08_missing_post_fingerprint_skips_record_instead_of_re_reading_disk() {
    let fx = UnitRepoFixture::new("turret-r208-no-reread");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");
        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let ctx = crate::repo_manager::WriteContext {
            repo_id: snap0.repo_id.clone(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: false,
            operation_id: "op-r208-test".to_string(),
            base_state_version: snap0.state_version,
            base_index_version: snap0.index_version,
            env_state: handle.env_state().clone(),
            git_env_overrides: handle.git_env_overrides(),
            cancel: None,
        };
        let pre = capture_file_discard_pre_state(
            &handle,
            &ctx,
            vec![WorktreeFileCaptureInput {
                repo_path: "base.txt".to_string(),
                raw_path_bytes: b"base.txt".to_vec(),
                display_path: "base.txt".to_string(),
                is_tracked: true,
            }],
            None,
        )
        .await
        .expect("capture pre");

        // 故意传入空的 per_item_post_fps（模拟写后指纹采集失败），必须拒绝延迟读盘并返回跳过原因
        let completed = vec![DiscardFileResult {
            repo_path: "base.txt".to_string(),
            kind: DiscardFileOutcomeKind::RestoredTracked,
            trashed_path: None,
        }];
        let res = finalize_file_discard_undo_record(&handle, &ctx, pre, &completed, &HashMap::new())
            .await
            .expect("finalize returns Ok(Err(skipped))");
        assert!(
            res.is_err(),
            "R2-08: missing precomputed post fingerprint must skip undo record rather than re-reading disk"
        );
    });
}

#[test]
fn undo_r2_13_write_succeeded_but_rescan_failed_invalidates_stale_undo_stack() {
    let fx = UnitRepoFixture::new("turret-r213-rescan-fail");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 1. 先执行一次 Commit 入栈一条旧撤销记录
        fs::write(fx.repo_dir.join("base.txt"), "c2\n").expect("edit");
        let r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &fx.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["base.txt".to_string()],
                operation_id: "op-r213-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
            },
        )
        .await
        .expect("stage");
        let c2 = repo_commit_in_state(
            &fx.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: c2".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r213-c2".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit c2");
        let c1_oid = fx.run_git(&["rev-parse", "HEAD~1"]);

        let state_before = repo_get_undo_state_in_state(
            &fx.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state before");
        assert!(state_before.can_undo);

        // 2. 通过 Reset 的 post_rescan 钩子在写后重扫身份复核前临时移走 .git，迫使写后重扫失败，验证旧栈顶立刻失效！
        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let session = handle.session_token();
        let git_dir = fx.repo_dir.join(".git");
        let hidden_git_dir = fx.repo_dir.join(".git.r213.hidden");
        let git_dir_for_hook = git_dir.clone();
        let hidden_for_hook = hidden_git_dir.clone();

        let err = reset_commit_with_hooks(
            &handle,
            &session,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Soft,
                expected_head_oid: c2.head_oid.clone().expect("c2 head oid"),
                operation_id: "op-r213-reset".to_string(),
                expected_state_version: c2.state_version,
                expected_index_version: c2.index_version,
            },
            None,
            ResetTestHooks {
                during_target_verify: None,
                before_spawn: None,
                post_rescan: Some(Box::new(move || {
                    // 在写后重扫后的实时身份复核前临时移走 .git，迫使 rescan_result 进入 Err 分支
                    fs::rename(&git_dir_for_hook, &hidden_for_hook).expect("hide .git");
                })),
            },
        )
        .await
        .expect_err("R2-13: hidden .git during post-rescan identity verify must fail rescan");
        // 恢复 .git 目录以便后续查询只读状态
        if hidden_git_dir.exists() {
            fs::rename(&hidden_git_dir, &git_dir).expect("restore .git");
        }
        assert_ne!(err.code, AppErrorCode::Cancelled);

        let state_after = repo_get_undo_state_in_state(
            &fx.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after rescan failure");
        assert!(
            !state_after.can_undo && state_after.stack_depth == 0,
            "R2-13: stale undo stack must be invalidated when Git write succeeded but rescan failed: {state_after:?}"
        );
        assert!(state_after.last_skipped_reason.is_some());
    });
}

#[test]
fn undo_r2_14_bounded_streaming_capture_rejects_oversized_meta_and_reads_large_commit_parents() {
    let fx = UnitRepoFixture::new("turret-r214-bounded");
    let big_meta = fx.repo_dir.join(".git").join("MERGE_MSG");
    fs::write(&big_meta, vec![b'x'; 1024]).expect("write 1 KiB meta");
    let err = read_optional_file_bounded_sync(&big_meta, 512, "MERGE_MSG")
        .expect_err("R2-14: file exceeding budget must fail bounded streaming read");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert_eq!(
        err.details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("undo_capture_budget_exceeded")
    );
    let _ = fs::remove_file(&big_meta);

    // 工作区文件有界读取
    let store = UndoStackStore::with_config(UndoStackConfig {
        max_entries_per_repo: 10,
        max_file_bytes: 256,
        max_entry_total_bytes: 512,
        max_repo_total_bytes: 2048,
    });
    fs::write(fx.repo_dir.join("big.bin"), vec![b'A'; 1024]).expect("write big.bin");
    let mut acc = 0usize;
    let file_err = capture_worktree_entry_state_sync(
        &fx.repo_dir,
        b"big.bin",
        "big.bin",
        &store,
        &mut acc,
    )
    .expect_err("R2-14: oversized worktree file must fail bounded capture");
    assert_eq!(file_err.code, AppErrorCode::InvalidInput);

    // 构造带超大（2 MiB）提交说明的提交，验证 read_commit_parents_readonly 仅用 %P 正常读取父提交不爆内存
    let huge_msg = format!("feat: huge\n\n{}", "M".repeat(2 * 1024 * 1024));
    let msg_file = fx._root.path().join("huge-msg.txt");
    fs::write(&msg_file, huge_msg).expect("write huge msg");
    let parent_oid = fx.run_git(&["rev-parse", "HEAD"]);
    fx.run_git(&[
        "commit",
        "--allow-empty",
        "-F",
        &msg_file.to_string_lossy(),
    ]);
    let child_oid = fx.run_git(&["rev-parse", "HEAD"]);

    let rt = build_unit_rt();
    rt.block_on(async {
        let pctx = fx.probe_ctx();
        let parents = read_commit_parents_readonly(&pctx, &child_oid, None)
            .await
            .expect("R2-14: reading parents of huge-message commit must succeed");
        assert_eq!(parents, vec![parent_oid]);
    });
}

#[test]
fn undo_r2_19_head_ref_parsing_no_recurse_trailing_unicode_ws_and_same_oid_branch_drift() {
    let fx = UnitRepoFixture::new("turret-r219-head");
    let rt = build_unit_rt();
    rt.block_on(async {
        let pctx = fx.probe_ctx();

        // 1. 合法尾随 Unicode 空白（全角空格 \u{3000}）分支名绝不被 .trim() 误裁剪
        let unicode_branch = "feat-ws\u{3000}";
        fx.run_git(&["checkout", "-b", unicode_branch]);
        let parsed = read_head_state_readonly(&pctx, None)
            .await
            .expect("read unicode trailing ws branch");
        assert_eq!(
            parsed,
            CapturedHeadState::Branch {
                branch_ref: format!("refs/heads/{unicode_branch}"),
                short_name: unicode_branch.to_string(),
                oid: fx.run_git(&["rev-parse", "HEAD"]),
            },
            "R2-19: trailing Unicode whitespace in branch name must be preserved"
        );

        // 2. 嵌套符号分支别名（HEAD -> refs/heads/alias -> refs/heads/main）不得静默递归折叠，必须明确拒绝
        fx.run_git(&["checkout", "main"]);
        fx.run_git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
        fx.run_git(&["symbolic-ref", "HEAD", "refs/heads/alias"]);
        let sym_err = read_head_state_readonly(&pctx, None)
            .await
            .expect_err("R2-19: nested symbolic branch alias must be rejected rather than folded");
        assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
        fx.run_git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        fx.run_git(&["symbolic-ref", "-d", "refs/heads/alias"]);

        // 3. Commit 捕获后、最终校验前切换到同 OID 的另一分支 branch-b -> commit_internal 必须检出分支名漂移！
        fx.run_git(&["branch", "branch-b", "HEAD"]);
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");
        fs::write(fx.repo_dir.join("base.txt"), "staged-for-main\n").expect("edit");
        let r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &fx.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["base.txt".to_string()],
                operation_id: "op-r219-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
            },
        )
        .await
        .expect("stage");

        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let repo_c = fx.repo_dir.clone();
        let home_c = fx.git_home.clone();
        let cfg_c = fx.global_cfg.clone();
        let err = commit_internal(
            &handle,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: commit on main".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r219-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
            None,
            None,
            Some(Box::new(move || {
                // 同 OID 切换分支：HEAD OID 相同，但分支名从 main 变成 branch-b
                run_git_in_dir(
                    &repo_c,
                    &home_c,
                    &cfg_c,
                    &["symbolic-ref", "HEAD", "refs/heads/branch-b"],
                );
            })),
        )
        .await
        .expect_err("R2-19: switching to same-OID branch before final check must be caught");
        assert_eq!(err.code, AppErrorCode::StaleState);
    });
}

#[test]
fn undo_r2_24_preview_rejects_session_reopen_after_async_identity_verify() {
    let _serial = R3_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r224-preview-reopen");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        fs::write(fx.repo_dir.join("base.txt"), "r224\n").expect("edit");
        let r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &fx.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["base.txt".to_string()],
                operation_id: "op-r224-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
            },
        )
        .await
        .expect("stage");
        let _ = repo_commit_in_state(
            &fx.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: r224".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r224-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit");

        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let old_session = handle.session_token();
        let old_session_to_close = Arc::clone(&old_session);

        // 在异步身份核验完成后、最终同步会话检查之前模拟关仓重开（原会话令牌被标记关闭）
        set_preview_after_identity_hook_for_test(Some(Box::new(move || {
            old_session_to_close.mark_closed_for_test();
        })));

        let err = super::super::preview_repo_undo(
            &handle,
            &old_session,
            &UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
            None,
        )
        .await
        .expect_err("R2-24: preview must reject stale session closed during async identity verify");
        assert_eq!(err.code, AppErrorCode::StaleState);

        // 真正关闭并重开同一物理仓库后，用新会话预览正常成功
        let _ = repo_close_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("close");
        let reopened = repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("reopen");
        let pv_ok = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: reopened.repo_id,
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview on reopened session succeeds");
        assert!(pv_ok.can_execute);
    });
}
