//! M2 Wave 1A 第 4 轮终审聚焦回归单元测试（可控屏障与内部原语：R3-01, R3-02, R3-03, R3-04, R3-07, R3-17, R3-18, R3-20, R3-21）

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::capture::is_undo_capture_skippable_error;
use super::super::checkout_plan::{
    set_checkout_after_switch_before_overlap_hook_for_test,
    set_checkout_before_switch_hook_for_test,
};
use super::super::fs_safe::{
    capture_worktree_entry_state_sync, probe_worktree_entry_fingerprint_sync,
    restore_worktree_files_guarded_async, WorktreeRestoreGuard,
};
use super::super::index_io::{
    read_index_snapshot_readonly_bounded, set_index_before_lock_hook_for_test,
    set_index_publish_after_head_hook_for_test, set_index_while_locked_before_read_hook_for_test,
    LockedAtomicIndexPublisher, PreparedAtomicIndex,
};
use super::super::restore::set_head_restore_between_steps_hook_for_test;
use super::super::types::CapturedFileUndoItem;
use super::super::worktree_plan::{
    set_worktree_after_temp_synced_hook_for_test, set_worktree_publish_item_hook_for_test,
    set_worktree_stage_from_index_hook_for_test,
};
use super::super::UndoStackStore;
use super::{build_unit_rt, run_git_in_dir, UnitRepoFixture, GLOBAL_UNDO_HOOK_SERIAL as R4_HOOK_SERIAL};
use crate::commands::{
    repo_checkout_ref_in_state, repo_commit_in_state, repo_execute_undo_in_state,
    repo_get_snapshot_in_state, repo_get_undo_state_in_state, repo_open_in_state,
    repo_prepare_discard_files_in_state, repo_preview_undo_in_state, repo_reset_commit_in_state,
    repo_stage_paths_in_state,
};
use crate::env_fix::CancellationToken;
use crate::git::cli_writer::{
    detect_files_ref_backend_compat_sync, discard_files_with_hooks, parse_show_ref_format_output,
    DiscardTestHooks,
};
use crate::ipc::{
    AppError, AppErrorCode, CheckoutRefRequest, CommitRequest, DiscardFilesRequest,
    ExecuteUndoRequest, PrepareDiscardFilesRequest, RefSelectionIntent, ResetCommitRequest,
    ResetMode, StagePathsRequest, UndoPreviewRequest, UndoStateRequest,
};
use crate::platform::{ExclusiveTempDir, TrashTarget};

struct R4HookCleanupGuard;
impl Drop for R4HookCleanupGuard {
    fn drop(&mut self) {
        set_checkout_before_switch_hook_for_test(None);
        set_checkout_after_switch_before_overlap_hook_for_test(None);
        set_head_restore_between_steps_hook_for_test(None);
        set_index_before_lock_hook_for_test(None);
        set_index_publish_after_head_hook_for_test(None);
        set_index_while_locked_before_read_hook_for_test(None);
        set_worktree_publish_item_hook_for_test(None);
        set_worktree_after_temp_synced_hook_for_test(None);
        set_worktree_stage_from_index_hook_for_test(None);
    }
}

#[test]
fn undo_r3_01_checkout_undo_branch_and_detached_reject_external_stage_after_revalidation() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    // 同时验证正常本地分支与 Detached HEAD 两条 Checkout 撤销路径
    for is_detached in [false, true] {
        let fx = UnitRepoFixture::new(if is_detached {
            "turret-r301-detached"
        } else {
            "turret-r301-branch"
        });
        fs::write(fx.repo_dir.join("shared.txt"), "shared-v1\n").expect("write shared");
        fs::write(fx.repo_dir.join("overlap.txt"), "v1\n").expect("write overlap");
        fx.run_git(&["add", "."]);
        fx.run_git(&["commit", "-m", "base shared and overlap"]);
        let main_oid = fx.run_git(&["rev-parse", "HEAD"]);

        fx.run_git(&["checkout", "-b", "topic"]);
        fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("topic overlap v2");
        fs::write(fx.repo_dir.join("topic_only.txt"), "topic\n").expect("topic only");
        fx.run_git(&["add", "."]);
        fx.run_git(&["commit", "-m", "topic commit"]);
        let topic_oid = fx.run_git(&["rev-parse", "HEAD"]);

        if is_detached {
            fx.run_git(&["checkout", "--detach", &main_oid]);
        } else {
            fx.run_git(&["checkout", "main"]);
        }

        // 在原分支上暂存 overlap=v2（使切回时必须重写 Index 恢复 pre_index）
        fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("stage overlap v2");
        fx.run_git(&["add", "overlap.txt"]);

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

            let co = repo_checkout_ref_in_state(
                &fx.state,
                CheckoutRefRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_ref: if is_detached {
                        topic_oid.clone()
                    } else {
                        "refs/heads/topic".to_string()
                    },
                    intent: RefSelectionIntent::Checkout,
                    expected_target_oid: None,
                    operation_id: "op-r301-co".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("forward checkout");

            let pv = repo_preview_undo_in_state(
                &fx.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview checkout undo");
            assert!(pv.can_execute && !pv.has_external_changes);

            // 最终重验完成后、git switch 之前，外部 IDE 将两分支内容相同的 shared.txt 暂存为 B，再编辑工作区为 C
            let repo_c = fx.repo_dir.clone();
            let home_c = fx.git_home.clone();
            let cfg_c = fx.global_cfg.clone();
            set_checkout_before_switch_hook_for_test(Some(Box::new(move || {
                fs::write(repo_c.join("shared.txt"), "staged-B-after-reval\n")
                    .expect("write B");
                run_git_in_dir(&repo_c, &home_c, &cfg_c, &["add", "shared.txt"]);
                fs::write(repo_c.join("shared.txt"), "worktree-C-after-reval\n")
                    .expect("write C");
                Ok(())
            })));

            let err = repo_execute_undo_in_state(
                &fx.state,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: false,
                    operation_id: "op-r301-undo".to_string(),
                    expected_state_version: co.snapshot.state_version,
                    expected_index_version: Some(co.snapshot.index_version),
                },
            )
            .await
            .expect_err("R3-01: external stage after revalidation must abort index publish");
            assert_eq!(err.code, AppErrorCode::StaleState);

            // 关键断言：暂存版本 B 与工作区版本 C 均 100% 保留，绝不被旧 Index 覆盖！
            assert_eq!(
                fx.run_git(&["show", ":shared.txt"]),
                "staged-B-after-reval",
                "R3-01 (detached={is_detached}): staged version B must NOT be overwritten"
            );
            assert_eq!(
                fs::read_to_string(fx.repo_dir.join("shared.txt")).expect("read C"),
                "worktree-C-after-reval\n"
            );
        });
    }
}

#[test]
fn undo_r3_02_restore_head_state_cas_rolls_back_when_second_git_step_fails_or_cancels() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    // 场景 A：Branch 恢复需要两步（update-ref main + symbolic-ref HEAD main），在第一步成功后第二步取消
    {
        let fx = UnitRepoFixture::new("turret-r302-branch-steps");
        let c1_oid = fx.run_git(&["rev-parse", "HEAD"]);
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

            fs::write(fx.repo_dir.join("base.txt"), "c2\n").expect("edit");
            let r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let st1 = repo_stage_paths_in_state(
                &fx.state,
                StagePathsRequest {
                    repo_id: snap0.repo_id.clone(),
                    paths: vec!["base.txt".to_string()],
                    operation_id: "op-r302-stage".to_string(),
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
                    subject: "feat: c2".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-r302-commit".to_string(),
                    expected_state_version: st1.state_version,
                    expected_index_version: st1.index_version,
                },
            )
            .await
            .expect("commit c2");
            let c2_oid = fx.run_git(&["rev-parse", "refs/heads/main"]);
            assert_ne!(c2_oid, c1_oid);

            // 外部切到 detached HEAD（使撤销 Commit 时需要同时执行 update-ref main 与 symbolic-ref HEAD main）
            fx.run_git(&["checkout", "--detach", &c2_oid]);
            let r_ext = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
                .await
                .expect("refresh after detach");
            let pv = repo_preview_undo_in_state(
                &fx.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview");
            assert!(pv.can_execute && pv.has_external_changes);

            let handle = fx
                .state
                .repo_manager
                .get_handle(&snap0.repo_id)
                .expect("handle");
            let session = handle.session_token();
            let cancel = CancellationToken::new();
            let cancel_c = cancel.clone();

            // 在 update-ref main 成功后、symbolic-ref HEAD 前立即触发取消
            set_head_restore_between_steps_hook_for_test(Some(Box::new(move || {
                cancel_c.cancel();
                Ok(())
            })));

            let idx_before = fs::read(fx.repo_dir.join(".git").join("index")).expect("idx before");
            let err = super::super::execute_repo_undo(
                &handle,
                &session,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: true,
                    operation_id: "op-r302-undo-cancel".to_string(),
                    expected_state_version: r_ext.state_version,
                    expected_index_version: Some(r_ext.index_version),
                },
                Some(&cancel),
            )
            .await
            .expect_err("R3-02: cancel between update-ref and symbolic-ref must fail and rollback");
            assert_eq!(err.code, AppErrorCode::Cancelled);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("headRolledBack"))
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "R3-02: first step update-ref must be rolled back on second step cancel: {err:?}"
            );
            assert_eq!(
                fx.run_git(&["rev-parse", "refs/heads/main"]),
                c2_oid,
                "R3-02: refs/heads/main must be rolled back to c2"
            );
            assert_eq!(fx.run_git(&["rev-parse", "HEAD"]), c2_oid);
            assert_eq!(
                fs::read(fx.repo_dir.join(".git").join("index")).expect("idx after"),
                idx_before
            );
        });
    }

    // 场景 B：Unborn 首个提交撤销（先 symbolic-ref HEAD 后 update-ref -d），在两步之间注入失败
    {
        let fx = UnitRepoFixture::new_unborn("turret-r302-unborn-steps");
        let rt = build_unit_rt();
        rt.block_on(async {
            let snap0 = repo_open_in_state(
                &fx.state,
                fx.repo_dir.to_string_lossy().into_owned(),
                None,
                None,
            )
            .await
            .expect("open unborn");

            fs::write(fx.repo_dir.join("first.txt"), "root\n").expect("write first");
            let r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let st1 = repo_stage_paths_in_state(
                &fx.state,
                StagePathsRequest {
                    repo_id: snap0.repo_id.clone(),
                    paths: vec!["first.txt".to_string()],
                    operation_id: "op-r302-u-stage".to_string(),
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
                    subject: "feat: root commit".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-r302-u-commit".to_string(),
                    expected_state_version: st1.state_version,
                    expected_index_version: st1.index_version,
                },
            )
            .await
            .expect("root commit");
            let root_oid = fx.run_git(&["rev-parse", "refs/heads/main"]);
            // 切到 detached，迫使 Unborn 撤销先 symbolic-ref HEAD refs/heads/main 再 update-ref -d
            fx.run_git(&["checkout", "--detach", &root_oid]);

            let r_ext = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let pv = repo_preview_undo_in_state(
                &fx.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview");

            set_head_restore_between_steps_hook_for_test(Some(Box::new(|| {
                Err(AppError::io_error("模拟第二步 update-ref -d 失败"))
            })));

            let err = repo_execute_undo_in_state(
                &fx.state,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: true,
                    operation_id: "op-r302-u-undo-fail".to_string(),
                    expected_state_version: r_ext.state_version,
                    expected_index_version: Some(r_ext.index_version),
                },
            )
            .await
            .expect_err("R3-02: failure between symbolic-ref and update-ref -d must rollback HEAD");
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("headRolledBack"))
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "R3-02 unborn rollback failed: {err:?}"
            );
            assert_eq!(fx.run_git(&["rev-parse", "refs/heads/main"]), root_oid);
            assert_eq!(fx.run_git(&["rev-parse", "HEAD"]), root_oid);
            assert_eq!(fx.run_git(&["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
        });
    }
}

#[test]
fn undo_r3_03_memory_backup_restore_rechecks_content_fingerprint_after_temp_sync_before_publish() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r303-resave-after-sync");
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

        let target = fx.repo_dir.join("base.txt");
        fs::write(&target, "backup-original-v1\n").expect("write v1");
        let store = UndoStackStore::new();
        let mut acc = 0usize;
        let pre_state = capture_worktree_entry_state_sync(
            &fx.repo_dir,
            b"base.txt",
            "base.txt",
            &store,
            &mut acc,
        )
        .expect("capture v1");

        // 模拟操作后磁盘内容变为 v2，并以此作为预览确认的基线指纹
        fs::write(&target, "post-op-v2\n").expect("write v2");
        let fp_v2 =
            probe_worktree_entry_fingerprint_sync(&fx.repo_dir, b"base.txt").expect("probe v2");

        let mut expected_fps = HashMap::new();
        expected_fps.insert(b"base.txt".to_vec(), fp_v2.clone());

        // 在临时文件写完并 sync_all() 之后、最终原子替换之前，原地覆盖写入同一文件（保持 inode 不变！）
        let target_clone = target.clone();
        let fired = Arc::new(AtomicBool::new(false));
        let fired_c = Arc::clone(&fired);
        set_worktree_after_temp_synced_hook_for_test(Some(Box::new(move |disp| {
            if disp == "base.txt" && !fired_c.swap(true, Ordering::AcqRel) {
                use std::io::{Seek, Write};
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&target_clone)
                    .expect("open same inode for in-place resave");
                f.seek(std::io::SeekFrom::Start(0)).expect("seek");
                f.write_all(b"editor-saved-in-place-during-sync\n")
                    .expect("in-place write");
                f.sync_all().expect("sync in-place");
            }
        })));

        let guard = WorktreeRestoreGuard::new(
            &handle,
            &session,
            "op-r303-restore".to_string(),
            None,
            expected_fps,
        );
        let item = CapturedFileUndoItem {
            repo_path: "base.txt".to_string(),
            raw_path_bytes: b"base.txt".to_vec(),
            display_path: "base.txt".to_string(),
            is_tracked: true,
            pre_state,
            post_fingerprint: fp_v2,
            trashed_path: None,
        };
        let err = restore_worktree_files_guarded_async(guard, vec![item])
            .await
            .expect_err("R3-03: in-place resave after temp sync must be rejected before publish");
        assert_eq!(err.code, AppErrorCode::StaleState);
        assert!(fired.load(Ordering::Acquire), "hook must have fired");
        assert_eq!(
            fs::read_to_string(&target).expect("read protected file"),
            "editor-saved-in-place-during-sync\n",
            "R3-03: user's in-place save must NOT be silently overwritten"
        );
    });
}

#[test]
fn undo_r3_04_missing_tracked_file_discard_protects_concurrent_resave_and_undo_works_cleanly() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r304-missing-discard");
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
        let trash_dir = ExclusiveTempDir::new("turret-r304-trash").expect("trash dir");

        // 1. 删除已跟踪文件 a.txt，准备 Discard
        fs::remove_file(fx.repo_dir.join("a.txt")).expect("delete a.txt");
        let _r1 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep1 = repo_prepare_discard_files_in_state(
            &fx.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
        )
        .await
        .expect("prepare discard");

        // 在隔离检出与临时文件刷盘后、无覆盖原子发布前，编辑器重新创建保存 a.txt
        let repo_c = fx.repo_dir.clone();
        let injected = Arc::new(AtomicBool::new(false));
        let injected_c = Arc::clone(&injected);
        let mut hooks = DiscardTestHooks::default();
        hooks.after_restore_temp_prepared = Some(Arc::new(move |_| {
            if !injected_c.swap(true, Ordering::AcqRel) {
                fs::write(repo_c.join("a.txt"), "user-recreated-during-discard\n")
                    .expect("recreate a.txt");
            }
        }));
        let err = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: prep1.expected_targets,
                operation_id: "op-r304-discard-race".to_string(),
                expected_state_version: prep1.state_version,
                expected_index_version: prep1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            hooks,
        )
        .await
        .expect_err("R3-04: concurrent recreate before no-replace publish must return StaleState");
        assert_eq!(err.code, AppErrorCode::StaleState);
        assert!(injected.load(Ordering::Acquire));
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("a.txt")).expect("read recreated"),
            "user-recreated-during-discard\n",
            "R3-04: user's newly saved file must be preserved untouched"
        );
        let st_after_fail = repo_get_undo_state_in_state(
            &fx.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state");
        assert!(!st_after_fail.can_undo, "failed discard must not push undo entry");

        // 2. 无并发干扰时：删除跟踪文件 -> Discard（隔离无覆盖发布，零事后读盘） -> Undo 精确删回 Missing
        fs::remove_file(fx.repo_dir.join("a.txt")).expect("delete a.txt again");
        let _r2 = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh 2");
        let prep2 = repo_prepare_discard_files_in_state(
            &fx.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
            },
        )
        .await
        .expect("prepare discard 2");
        let disc2 = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-r304-discard-clean".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks::default(),
        )
        .await
        .expect("clean missing discard succeeds");
        assert!(fx.repo_dir.join("a.txt").exists());

        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview missing discard undo");
        assert!(pv.can_execute && !pv.has_external_changes);

        let _ = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r304-undo".to_string(),
                expected_state_version: disc2.snapshot.state_version,
                expected_index_version: Some(disc2.snapshot.index_version),
            },
        )
        .await
        .expect("undo restores missing state");
        assert!(!fx.repo_dir.join("a.txt").exists());
    });
}

#[test]
fn undo_r3_07_checkout_overlap_worktree_restore_rejects_resave_after_switch() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r307-overlap-resave");
    fs::write(fx.repo_dir.join("overlap.txt"), "v1\n").expect("write v1");
    fx.run_git(&["add", "overlap.txt"]);
    fx.run_git(&["commit", "-m", "main v1"]);
    fx.run_git(&["checkout", "-b", "topic"]);
    fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("write v2");
    fx.run_git(&["add", "overlap.txt"]);
    fx.run_git(&["commit", "-m", "topic v2"]);
    fx.run_git(&["checkout", "main"]);

    // 切前暂存与 topic 重合的 v2
    fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("stage v2");
    fx.run_git(&["add", "overlap.txt"]);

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

        let co = repo_checkout_ref_in_state(
            &fx.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r307-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("checkout topic");

        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(pv.can_execute && !pv.has_external_changes);

        // 在 git switch main + 恢复 Index 之后、恢复重合暂存工作区文件之前，编辑器将 overlap.txt 保存为 v3
        let repo_c = fx.repo_dir.clone();
        set_checkout_after_switch_before_overlap_hook_for_test(Some(Box::new(move || {
            assert_eq!(
                fs::read_to_string(repo_c.join("overlap.txt")).expect("v1 after switch"),
                "v1\n"
            );
            fs::write(repo_c.join("overlap.txt"), "user-saved-v3-after-switch\n")
                .expect("write v3");
            Ok(())
        })));

        let err = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r307-undo".to_string(),
                expected_state_version: co.snapshot.state_version,
                expected_index_version: Some(co.snapshot.index_version),
            },
        )
        .await
        .expect_err("R3-07: user resave after switch must abort overlap worktree restore");
        assert_eq!(err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("overlap.txt")).expect("read v3"),
            "user-saved-v3-after-switch\n",
            "R3-07: v3 saved after switch must NEVER be overwritten by stale backup v2"
        );
    });
}

#[test]
fn undo_r3_17_git_2_40_show_ref_format_echo_falls_back_to_compat_files_detection() {
    // 1. Git 2.40 原样回显 `--show-ref-format` 且退出 0 时必须返回 None 以进入兼容探测，绝不能判成非 files 后端
    assert_eq!(parse_show_ref_format_output("--show-ref-format\n"), None);
    assert_eq!(parse_show_ref_format_output("--show-ref-format\r\n"), None);
    assert_eq!(parse_show_ref_format_output(""), None);
    assert_eq!(parse_show_ref_format_output("files\n"), Some(true));
    assert_eq!(parse_show_ref_format_output("FILES\r\n"), Some(true));
    assert_eq!(parse_show_ref_format_output("reftable\n"), Some(false));

    // 2. 兼容探测验证普通 files 仓、含 reftable 目录仓、以及配置 extensions.refStorage=reftable 仓
    let tmp = ExclusiveTempDir::new("turret-r317-compat").expect("tmp");
    let gd_files = tmp.path().join("files-git");
    fs::create_dir_all(&gd_files).expect("mkdir");
    fs::write(gd_files.join("config"), "[core]\n\trepositoryformatversion = 0\n").expect("cfg");
    assert!(detect_files_ref_backend_compat_sync(&gd_files, &gd_files));

    let gd_reftable_dir = tmp.path().join("reftable-dir-git");
    fs::create_dir_all(gd_reftable_dir.join("reftable")).expect("mkdir reftable");
    assert!(!detect_files_ref_backend_compat_sync(
        &gd_reftable_dir,
        &gd_reftable_dir
    ));

    let gd_ext_reftable = tmp.path().join("ext-reftable-git");
    fs::create_dir_all(&gd_ext_reftable).expect("mkdir");
    fs::write(
        gd_ext_reftable.join("config"),
        "[core]\n\trepositoryformatversion = 1\n[extensions]\n\trefStorage = reftable\n",
    )
    .expect("cfg reftable");
    assert!(!detect_files_ref_backend_compat_sync(
        &gd_ext_reftable,
        &gd_ext_reftable
    ));

    let gd_ext_files = tmp.path().join("ext-files-git");
    fs::create_dir_all(&gd_ext_files).expect("mkdir");
    fs::write(
        gd_ext_files.join("config"),
        "[core]\n\trepositoryformatversion = 1\n[extensions]\n\trefStorage = files\n",
    )
    .expect("cfg files");
    assert!(detect_files_ref_backend_compat_sync(
        &gd_ext_files,
        &gd_ext_files
    ));
}

#[test]
fn undo_r3_18_locked_index_publisher_closes_handle_before_unlinking_on_cancel_or_read_error() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r318-lock-drop");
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
        let pctx = fx.probe_ctx();
        let cur_idx = read_index_snapshot_readonly_bounded(&pctx, None, 4 * 1024 * 1024, None)
            .await
            .expect("read idx");
        let lock_path = fx.repo_dir.join(".git").join("index.lock");

        // 1. 持锁读取 Index 期间返回读取错误：必须先关句柄再清理 index.lock，零残留
        let ctx_err = crate::repo_manager::WriteContext {
            repo_id: snap0.repo_id.clone(),
            operation_id: "op-r318-err".to_string(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: false,
            env_state: handle.env_state().clone(),
            git_env_overrides: handle.git_env_overrides(),
            cancel: None,
            base_state_version: snap0.state_version,
            base_index_version: snap0.index_version,
        };
        let lock_path_c = lock_path.clone();
        set_index_while_locked_before_read_hook_for_test(Some(Box::new(move || {
            assert!(
                lock_path_c.exists(),
                "index.lock must exist while locked before read"
            );
            Err(AppError::io_error("模拟持锁读取真实 Index I/O 失败"))
        })));
        let err = LockedAtomicIndexPublisher::acquire_and_stage(
            None,
            &handle,
            &session,
            &ctx_err,
            &pctx,
            &cur_idx.sha256_hex,
            4 * 1024 * 1024,
        )
        .await
        .err()
        .expect("must fail on injected read error");
        assert_eq!(err.code, AppErrorCode::IoError);
        assert!(
            !lock_path.exists(),
            "R3-18: own index.lock must be cleaned up on read error"
        );

        // 2. 持锁读取 Index 期间被取消：同样必须先关句柄再清理 index.lock，零残留
        let cancel = CancellationToken::new();
        let cancel_c = cancel.clone();
        let ctx_cancel = crate::repo_manager::WriteContext {
            cancel: Some(cancel),
            operation_id: "op-r318-cancel".to_string(),
            ..ctx_err
        };
        let runner = crate::env_fix::ProcessRunner::new(ctx_cancel.env_state.clone())
            .with_extra_envs(ctx_cancel.git_env_overrides.clone());
        let prepared = PreparedAtomicIndex::build_and_verify(
            &runner,
            &ctx_cancel,
            &pctx,
            &cur_idx,
            &ctx_cancel.git_env_overrides,
            4 * 1024 * 1024,
        )
        .await
        .expect("build prepared");
        set_index_while_locked_before_read_hook_for_test(Some(Box::new(move || {
            cancel_c.cancel();
            Ok(())
        })));
        let cerr = LockedAtomicIndexPublisher::acquire_and_stage(
            Some(prepared),
            &handle,
            &session,
            &ctx_cancel,
            &pctx,
            &cur_idx.sha256_hex,
            4 * 1024 * 1024,
        )
        .await
        .err()
        .expect("must cancel while locked");
        assert_eq!(cerr.code, AppErrorCode::Cancelled);
        assert!(
            !lock_path.exists(),
            "R3-18: own index.lock must be cleaned up on cancellation"
        );
    });
}

#[test]
fn undo_r3_20_hard_reset_undo_stages_worktree_before_mutating_real_head_and_index() {
    let _serial = R4_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R4HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r320-hard-reset-order");
    let c1_oid = fx.run_git(&["rev-parse", "HEAD"]);
    fs::write(fx.repo_dir.join("a.txt"), "c2-content\n").expect("write c2");
    fs::write(fx.repo_dir.join("added.txt"), "added-in-c2\n").expect("write added");
    fx.run_git(&["add", "."]);
    fx.run_git(&["commit", "-m", "c2 commit"]);
    let c2_oid = fx.run_git(&["rev-parse", "HEAD"]);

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

        let reset_resp = repo_reset_commit_in_state(
            &fx.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r320-reset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("hard reset to c1");

        let idx_before = fs::read(fx.repo_dir.join(".git").join("index")).expect("idx before");
        let base_before = fs::read_to_string(fx.repo_dir.join("a.txt")).expect("a before");

        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");

        // 1. 隔离检出准备阶段注入磁盘 I/O 失败：真实 HEAD、Index、工作区与栈顶必须纹丝不动！
        set_worktree_stage_from_index_hook_for_test(Some(Box::new(|| {
            Err(AppError::io_error("模拟隔离检出阶段磁盘空间不足 ENOSPC"))
        })));
        let err_io = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id.clone(),
                revalidation_token: pv.revalidation_token.clone(),
                allow_overwrite_external_changes: false,
                operation_id: "op-r320-undo-enospc".to_string(),
                expected_state_version: reset_resp.snapshot.state_version,
                expected_index_version: Some(reset_resp.snapshot.index_version),
            },
        )
        .await
        .expect_err("R3-20: staging I/O failure must abort before mutating HEAD/Index");
        assert_eq!(err_io.code, AppErrorCode::IoError);
        assert_eq!(fx.run_git(&["rev-parse", "HEAD"]), c1_oid);
        assert_eq!(
            fs::read(fx.repo_dir.join(".git").join("index")).expect("idx after enospc"),
            idx_before
        );
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("a.txt")).expect("a after enospc"),
            base_before
        );
        assert!(!fx.repo_dir.join("added.txt").exists());
        let st_mid = repo_get_undo_state_in_state(
            &fx.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after enospc");
        assert!(st_mid.can_undo, "undo record must remain on stack after staging failure");

        // 2. 隔离检出准备阶段注入取消：同样真实 HEAD、Index、工作区与栈顶纹丝不动，且后续可干净重试成功！
        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        let session = handle.session_token();
        let snap_mid = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("snap mid");
        let cancel = CancellationToken::new();
        let cancel_c = cancel.clone();
        set_worktree_stage_from_index_hook_for_test(Some(Box::new(move || {
            cancel_c.cancel();
            Ok(())
        })));
        let err_cancel = super::super::execute_repo_undo(
            &handle,
            &session,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id.clone(),
                revalidation_token: pv.revalidation_token.clone(),
                allow_overwrite_external_changes: false,
                operation_id: "op-r320-undo-cancel".to_string(),
                expected_state_version: snap_mid.state_version,
                expected_index_version: Some(snap_mid.index_version),
            },
            Some(&cancel),
        )
        .await
        .expect_err("R3-20: staging cancel must abort before mutating HEAD/Index");
        assert_eq!(err_cancel.code, AppErrorCode::Cancelled);
        assert_eq!(fx.run_git(&["rev-parse", "HEAD"]), c1_oid);
        assert_eq!(
            fs::read(fx.repo_dir.join(".git").join("index")).expect("idx after cancel"),
            idx_before
        );

        // 3. 无故障重试：干净恢复 c2
        let snap_retry = repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("snap retry");
        let pv_retry = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview retry");
        assert!(pv_retry.can_execute && !pv_retry.has_external_changes);
        let _ = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_retry.entry_id,
                revalidation_token: pv_retry.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r320-undo-ok".to_string(),
                expected_state_version: snap_retry.state_version,
                expected_index_version: Some(snap_retry.index_version),
            },
        )
        .await
        .expect("retry succeeds");
        assert_eq!(fx.run_git(&["rev-parse", "HEAD"]), c2_oid);
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("added.txt")).expect("added restored"),
            "added-in-c2\n"
        );
    });
}

#[test]
fn undo_r3_21_index_stdout_limit_exceeded_error_is_classified_as_skippable() {
    let fx = UnitRepoFixture::new("turret-r321-stdout-limit");
    let rt = build_unit_rt();
    rt.block_on(async {
        let pctx = fx.probe_ctx();
        let err = read_index_snapshot_readonly_bounded(&pctx, None, 16, None)
            .await
            .expect_err("16-byte stdout budget must trigger undo_index_stdout_limit_exceeded");
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("undo_index_stdout_limit_exceeded")
        );
        assert!(is_undo_capture_skippable_error(&err));
    });
}
