//! M2 Wave 1A 第 5 轮 6 项定点收口回归单元测试（可控屏障与内部原语：R4-01 归位护栏、R4-02 确定性归位指纹防覆盖 v4、R4-03 归位中途取消及切回后 Index 失败安全补偿）

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::checkout_plan::{
    prepare_checkout_overlapping_worktree_plan, set_checkout_before_switch_hook_for_test,
};
use super::super::fs_safe::{
    capture_worktree_entry_state_sync, probe_worktree_entry_fingerprint_sync,
};
use super::super::index_io::{
    read_index_snapshot_readonly_bounded, set_index_before_lock_hook_for_test,
};
use super::super::types::{CapturedHeadState, CheckoutAffectedPath, UndoEvaluationResult};
use super::super::worktree_plan::set_worktree_publish_item_hook_for_test;
use super::super::UndoStackStore;
use super::{
    build_unit_rt, run_git_in_dir, UnitRepoFixture, GLOBAL_UNDO_HOOK_SERIAL as R5_HOOK_SERIAL,
};
use crate::commands::{
    repo_checkout_ref_in_state, repo_execute_undo_in_state, repo_get_snapshot_in_state,
    repo_open_in_state, repo_preview_undo_in_state,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::ipc::{
    AppError, AppErrorCode, CheckoutRefRequest, ExecuteUndoRequest, RefSelectionIntent,
    UndoPreviewRequest,
};

struct R5HookCleanupGuard;
impl Drop for R5HookCleanupGuard {
    fn drop(&mut self) {
        set_checkout_before_switch_hook_for_test(None);
        set_index_before_lock_hook_for_test(None);
        set_worktree_publish_item_hook_for_test(None);
    }
}

/// R4-01（防线二）：直接调用 `prepare_checkout_overlapping_worktree_plan` 时，若重合暂存路径当前工作区内容（v3）
/// 与写前捕获状态（v2）不匹配且不属于已确认外部覆盖，必须在写入任何文件前直接拒绝归位，绝不覆盖 v3。
#[test]
fn undo_r4_01_overlap_park_plan_directly_rejects_worktree_mismatch_without_overwriting_v3() {
    let _serial = R5_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R5HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r401-park-guard");
    fs::write(fx.repo_dir.join("overlap.txt"), "v1\n").expect("write v1");
    fx.run_git(&["add", "overlap.txt"]);
    fx.run_git(&["commit", "-m", "main v1"]);
    let main_oid = fx.run_git(&["rev-parse", "HEAD"]);

    fx.run_git(&["checkout", "-b", "topic"]);
    fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("write v2");
    fx.run_git(&["add", "overlap.txt"]);
    fx.run_git(&["commit", "-m", "topic v2"]);
    let topic_oid = fx.run_git(&["rev-parse", "HEAD"]);

    // 捕获一份 v2 状态作为 pre_staged_worktree_state，再将磁盘覆写为 Hook 新写的 v3
    let store = UndoStackStore::default();
    let mut acc = 0usize;
    let pre_state_v2 = capture_worktree_entry_state_sync(
        &fx.repo_dir,
        b"overlap.txt",
        "overlap.txt",
        &store,
        &mut acc,
    )
    .expect("capture v2");
    fs::write(fx.repo_dir.join("overlap.txt"), "v3-from-hook\n").expect("write v3");
    let fp_v3 =
        probe_worktree_entry_fingerprint_sync(&fx.repo_dir, b"overlap.txt").expect("probe v3");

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
        let live_index = read_index_snapshot_readonly_bounded(&pctx, None, 4 * 1024 * 1024, None)
            .await
            .expect("read index");
        let ctx = crate::repo_manager::WriteContext {
            repo_id: snap0.repo_id.clone(),
            operation_id: "op-r401-park-guard".to_string(),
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
        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());
        let pre_head = CapturedHeadState::Branch {
            branch_ref: "refs/heads/main".to_string(),
            short_name: "main".to_string(),
            oid: main_oid,
        };
        let live_head = CapturedHeadState::Branch {
            branch_ref: "refs/heads/topic".to_string(),
            short_name: "topic".to_string(),
            oid: topic_oid,
        };
        let mut live_tree_paths = BTreeSet::new();
        live_tree_paths.insert(b"overlap.txt".to_vec());
        let affected = vec![CheckoutAffectedPath {
            raw_path_bytes: b"overlap.txt".to_vec(),
            display_path: "overlap.txt".to_string(),
            existed_in_pre_tree: true,
            created_from_unborn: false,
            post_fingerprint: fp_v3.clone(),
            pre_staged_worktree_state: Some(pre_state_v2),
        }];
        let mut current_fps = HashMap::new();
        current_fps.insert(b"overlap.txt".to_vec(), fp_v3.clone());
        let live_eval = UndoEvaluationResult {
            scope_items: Vec::new(),
            external_changes: Vec::new(),
            revalidation_token: "tok".to_string(),
            blocking_reason: None,
            live_head: live_head.clone(),
            live_index_sha256: live_index.sha256_hex.clone(),
            live_index,
            live_target_ref_state: None,
            live_worktree_fingerprints: current_fps.clone(),
            external_worktree_targets_changed: Vec::new(),
            live_branch_config_changed: false,
            live_branch_config_entries: Vec::new(),
        };

        let err = prepare_checkout_overlapping_worktree_plan(
            &handle,
            &session,
            &runner,
            &ctx,
            &pre_head,
            &live_head,
            &live_tree_paths,
            &affected,
            &live_eval,
            false,
            &mut current_fps,
            &[],
            &ctx.git_env_overrides,
        )
        .await
        .err()
        .expect("R4-01: mismatched worktree v3 vs captured v2 must be rejected before parking");
        assert_eq!(err.code, AppErrorCode::StaleState);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("undo_checkout_overlap_park_ownership_mismatch")
        );
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("overlap.txt")).expect("read v3"),
            "v3-from-hook\n",
            "R4-01: Hook-written v3 must remain completely untouched on disk"
        );
    });
}

/// R4-02：批量 R3-13 归位期间（`a.txt` 刚归位为 v2、准备归位 `z.txt` 前），编辑器将 `a.txt` 新保存为 v4。
/// 归位完成后绝不重读磁盘把 v4 当回滚许可基线；当 `git switch main` 因 `a.txt` 本地修改而失败回滚时，
/// 必须保留 `a.txt` 的最新 v4（绝不用旧 v3 覆盖），同时安全回滚仍匹配 v2 的 `z.txt` 回 v3 并返回明确冲突信息。
#[test]
fn undo_r4_02_batch_park_uses_deterministic_fingerprints_and_preserves_user_v4_on_switch_failure() {
    let _serial = R5_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R5HookCleanupGuard;

    let fx = UnitRepoFixture::new("turret-r402-park-v4");
    fs::write(fx.repo_dir.join("a.txt"), "a-v1\n").expect("write a v1");
    fs::write(fx.repo_dir.join("z.txt"), "z-v1\n").expect("write z v1");
    fx.run_git(&["add", "a.txt", "z.txt"]);
    fx.run_git(&["commit", "-m", "main v1"]);

    fx.run_git(&["checkout", "-b", "topic"]);
    fs::write(fx.repo_dir.join("a.txt"), "a-v2\n").expect("write a v2");
    fs::write(fx.repo_dir.join("z.txt"), "z-v2\n").expect("write z v2");
    fx.run_git(&["add", "a.txt", "z.txt"]);
    fx.run_git(&["commit", "-m", "topic v2"]);
    fx.run_git(&["checkout", "main"]);

    // 两个重合路径均构造合法 R3-13 状态：Index=v2 (与 topic 一致)，Worktree=v3
    fs::write(fx.repo_dir.join("a.txt"), "a-v2\n").expect("stage a v2");
    fs::write(fx.repo_dir.join("z.txt"), "z-v2\n").expect("stage z v2");
    fx.run_git(&["add", "a.txt", "z.txt"]);
    fs::write(fx.repo_dir.join("a.txt"), "a-v3-orig\n").expect("edit a v3");
    fs::write(fx.repo_dir.join("z.txt"), "z-v3-orig\n").expect("edit z v3");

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
                operation_id: "op-r402-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("forward checkout to topic");
        assert_eq!(co.snapshot.head_branch.as_deref(), Some("topic"));

        let pv = repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview undo");
        assert!(pv.can_execute && !pv.has_external_changes);

        // 屏障：当 a.txt 已归位为 v2、即将归位 z.txt 时，模拟编辑器将 a.txt 新保存为 v4
        let repo_c = fx.repo_dir.clone();
        let fired = Arc::new(AtomicBool::new(false));
        let fired_c = Arc::clone(&fired);
        set_worktree_publish_item_hook_for_test(Some(Box::new(move |display_path| {
            if display_path == "z.txt" && !fired_c.swap(true, Ordering::SeqCst) {
                assert_eq!(
                    fs::read_to_string(repo_c.join("a.txt")).expect("read parked a"),
                    "a-v2\n"
                );
                fs::write(repo_c.join("a.txt"), "a-v4-user-new-save\n").expect("write a v4");
            }
        })));

        let err = repo_execute_undo_in_state(
            &fx.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r402-undo".to_string(),
                expected_state_version: co.snapshot.state_version,
                expected_index_version: Some(co.snapshot.index_version),
            },
        )
        .await
        .expect_err("R4-02: switch must fail due to user v4 on a.txt and preserve v4 on rollback");
        assert!(fired.load(Ordering::SeqCst), "hook must have fired on z.txt");

        // 核心安全断言：a.txt 必须保留用户刚保存的 v4，绝不能被旧 v3 覆盖；z.txt 仍匹配 v2 应安全回滚回 v3！
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("a.txt")).expect("read a after rollback"),
            "a-v4-user-new-save\n",
            "R4-02: user-saved v4 on a.txt must NEVER be overwritten by stale v3 backup"
        );
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("z.txt")).expect("read z after rollback"),
            "z-v3-orig\n",
            "R4-02: unedited parked z.txt must be safely rolled back to v3"
        );
        assert_eq!(fx.run_git(&["symbolic-ref", "--short", "HEAD"]), "topic");

        let details = err.details.expect("rollback error must include structured details");
        assert_eq!(
            details
                .get("partialRecovery")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        let restored: Vec<&str> = details
            .get("parkedWorktreeRestoredPaths")
            .and_then(serde_json::Value::as_array)
            .expect("restored array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let unrestored: Vec<&str> = details
            .get("parkedWorktreeUnrestoredPaths")
            .and_then(serde_json::Value::as_array)
            .expect("unrestored array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(restored, vec!["z.txt"]);
        assert_eq!(unrestored, vec!["a.txt"]);
    });
}

/// R4-03（路径一）：批量归位中途取消时，必须通过独立未取消上下文将已归位路径补偿回原 v3；
/// 若期间已归位路径同时被用户新保存为 v4，则严格遵循确定性指纹保护保留 v4 而不覆盖。
#[test]
fn undo_r4_03_batch_park_cancel_midway_compensates_parked_file_and_protects_v4() {
    let _serial = R5_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R5HookCleanupGuard;

    for save_v4_before_cancel in [false, true] {
        let fx = UnitRepoFixture::new(if save_v4_before_cancel {
            "turret-r403-park-cancel-v4"
        } else {
            "turret-r403-park-cancel-clean"
        });
        fs::write(fx.repo_dir.join("a.txt"), "a-v1\n").expect("write a v1");
        fs::write(fx.repo_dir.join("z.txt"), "z-v1\n").expect("write z v1");
        fx.run_git(&["add", "a.txt", "z.txt"]);
        fx.run_git(&["commit", "-m", "main v1"]);

        fx.run_git(&["checkout", "-b", "topic"]);
        fs::write(fx.repo_dir.join("a.txt"), "a-v2\n").expect("write a v2");
        fs::write(fx.repo_dir.join("z.txt"), "z-v2\n").expect("write z v2");
        fx.run_git(&["add", "a.txt", "z.txt"]);
        fx.run_git(&["commit", "-m", "topic v2"]);
        fx.run_git(&["checkout", "main"]);

        fs::write(fx.repo_dir.join("a.txt"), "a-v2\n").expect("stage a v2");
        fs::write(fx.repo_dir.join("z.txt"), "z-v2\n").expect("stage z v2");
        fx.run_git(&["add", "a.txt", "z.txt"]);
        fs::write(fx.repo_dir.join("a.txt"), "a-v3-orig\n").expect("edit a v3");
        fs::write(fx.repo_dir.join("z.txt"), "z-v3-orig\n").expect("edit z v3");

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
                    operation_id: "op-r403-p1-co".to_string(),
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

            let handle = fx
                .state
                .repo_manager
                .get_handle(&snap0.repo_id)
                .expect("handle");
            let session = handle.session_token();
            let cancel = CancellationToken::new();
            let cancel_c = cancel.clone();
            let repo_c = fx.repo_dir.clone();
            let fired = Arc::new(AtomicBool::new(false));
            let fired_c = Arc::clone(&fired);

            set_worktree_publish_item_hook_for_test(Some(Box::new(move |display_path| {
                if display_path == "z.txt" && !fired_c.swap(true, Ordering::SeqCst) {
                    assert_eq!(
                        fs::read_to_string(repo_c.join("a.txt")).expect("parked a"),
                        "a-v2\n"
                    );
                    if save_v4_before_cancel {
                        fs::write(repo_c.join("a.txt"), "a-v4-saved-before-cancel\n")
                            .expect("write v4");
                    }
                    cancel_c.cancel();
                }
            })));

            let err = super::super::execute_repo_undo(
                &handle,
                &session,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: false,
                    operation_id: "op-r403-p1-undo".to_string(),
                    expected_state_version: co.snapshot.state_version,
                    expected_index_version: Some(co.snapshot.index_version),
                },
                Some(&cancel),
            )
            .await
            .expect_err("R4-03 path1: cancel midway must fail with Cancelled");
            assert_eq!(err.code, AppErrorCode::Cancelled);
            assert!(fired.load(Ordering::SeqCst));
            assert_eq!(fx.run_git(&["symbolic-ref", "--short", "HEAD"]), "topic");
            assert_eq!(
                fs::read_to_string(fx.repo_dir.join("z.txt")).expect("read z"),
                "z-v3-orig\n"
            );

            let details = err.details.expect("details");
            if save_v4_before_cancel {
                assert_eq!(
                    fs::read_to_string(fx.repo_dir.join("a.txt")).expect("read a v4"),
                    "a-v4-saved-before-cancel\n",
                    "R4-03 + R4-02: v4 saved before cancel must be preserved"
                );
                assert_eq!(
                    details
                        .get("partialRecovery")
                        .and_then(serde_json::Value::as_bool),
                    Some(true)
                );
                let unrestored: Vec<&str> = details
                    .get("parkedWorktreeUnrestoredPaths")
                    .and_then(serde_json::Value::as_array)
                    .expect("unrestored")
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect();
                assert_eq!(unrestored, vec!["a.txt"]);
            } else {
                assert_eq!(
                    fs::read_to_string(fx.repo_dir.join("a.txt")).expect("read compensated a"),
                    "a-v3-orig\n",
                    "R4-03 path1: already-parked a.txt must be compensated back to v3 via uncancelled context"
                );
                assert_eq!(
                    details
                        .get("partialRecovery")
                        .and_then(serde_json::Value::as_bool),
                    Some(false)
                );
                let restored: Vec<&str> = details
                    .get("parkedWorktreeRestoredPaths")
                    .and_then(serde_json::Value::as_array)
                    .expect("restored")
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect();
                assert_eq!(restored, vec!["a.txt"]);
            }
            let _ = repo_get_snapshot_in_state(&fx.state, snap0.repo_id).await;
        });
    }
}

/// R4-03（路径二）：切回 `main` 成功后若 Index 校验或发布失败提前返回，必须通过独立未取消上下文将已归位路径
/// 按切回预期指纹安全补偿回原 v3；若期间用户在切回后将重合文件新保存为 v4，则严格保留 v4 不覆盖。
#[test]
fn undo_r4_03_post_switch_index_failure_compensates_parked_v3_and_protects_user_v4() {
    let _serial = R5_HOOK_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _cleanup = R5HookCleanupGuard;

    // 场景 A：R3-13 (v1/v2/v3) + R3-01 外部并发暂存导致切回后 Index 发布报 StaleState -> 保留外部暂存 B，同时将 overlap.txt 补偿回 v3！
    {
        let fx = UnitRepoFixture::new("turret-r403-p2-compensate-v3");
        fs::write(fx.repo_dir.join("shared.txt"), "shared-v1\n").expect("write shared");
        fs::write(fx.repo_dir.join("overlap.txt"), "v1\n").expect("write v1");
        fx.run_git(&["add", "."]);
        fx.run_git(&["commit", "-m", "main v1"]);

        fx.run_git(&["checkout", "-b", "topic"]);
        fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("write v2");
        fx.run_git(&["add", "overlap.txt"]);
        fx.run_git(&["commit", "-m", "topic v2"]);
        fx.run_git(&["checkout", "main"]);

        // 构造 R3-13 重合暂存 + 继续编辑状态：Index=v2, Worktree=v3
        fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("stage v2");
        fx.run_git(&["add", "overlap.txt"]);
        fs::write(fx.repo_dir.join("overlap.txt"), "v3-unsaved-edit\n").expect("edit v3");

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
                    operation_id: "op-r403-p2a-co".to_string(),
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

            // R3-01 屏障：归位完成、git switch 之前，外部暂存 shared.txt = B 且写工作区 C
            let repo_c = fx.repo_dir.clone();
            let home_c = fx.git_home.clone();
            let cfg_c = fx.global_cfg.clone();
            set_checkout_before_switch_hook_for_test(Some(Box::new(move || {
                fs::write(repo_c.join("shared.txt"), "staged-B\n").expect("write B");
                run_git_in_dir(&repo_c, &home_c, &cfg_c, &["add", "shared.txt"]);
                fs::write(repo_c.join("shared.txt"), "worktree-C\n").expect("write C");
                Ok(())
            })));

            let err = repo_execute_undo_in_state(
                &fx.state,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: false,
                    operation_id: "op-r403-p2a-undo".to_string(),
                    expected_state_version: co.snapshot.state_version,
                    expected_index_version: Some(co.snapshot.index_version),
                },
            )
            .await
            .expect_err("R4-03 path2: Index drift after switch must abort index publish");
            assert_eq!(err.code, AppErrorCode::StaleState);

            // 关键断言：外部暂存 B、工作区 C 均完好，同时已归位的 overlap.txt 必须补偿写回原 v3！
            assert_eq!(fx.run_git(&["symbolic-ref", "--short", "HEAD"]), "main");
            assert_eq!(fx.run_git(&["show", ":shared.txt"]), "staged-B");
            assert_eq!(
                fs::read_to_string(fx.repo_dir.join("shared.txt")).expect("read C"),
                "worktree-C\n"
            );
            assert_eq!(
                fs::read_to_string(fx.repo_dir.join("overlap.txt")).expect("read compensated v3"),
                "v3-unsaved-edit\n",
                "R4-03 path2: parked overlap.txt must be compensated back to v3 on post-switch Index failure"
            );
            let details = err.details.expect("details");
            assert_eq!(
                details
                    .get("partialRecovery")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            let restored: Vec<&str> = details
                .get("parkedWorktreeRestoredPaths")
                .and_then(serde_json::Value::as_array)
                .expect("restored")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            assert_eq!(restored, vec!["overlap.txt"]);
            assert!(details
                .get("actualHead")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.contains("main")));
        });
    }

    // 场景 B：切回 main 成功后、发布 Index 获取锁前，用户已将 overlap.txt 保存为 v4 且发布 Index 失败 -> 补偿不得覆盖 v4！
    {
        let fx = UnitRepoFixture::new("turret-r403-p2-protect-v4");
        fs::write(fx.repo_dir.join("overlap.txt"), "v1\n").expect("write v1");
        fx.run_git(&["add", "overlap.txt"]);
        fx.run_git(&["commit", "-m", "main v1"]);

        fx.run_git(&["checkout", "-b", "topic"]);
        fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("write v2");
        fx.run_git(&["add", "overlap.txt"]);
        fx.run_git(&["commit", "-m", "topic v2"]);
        fx.run_git(&["checkout", "main"]);

        fs::write(fx.repo_dir.join("overlap.txt"), "v2\n").expect("stage v2");
        fx.run_git(&["add", "overlap.txt"]);
        fs::write(fx.repo_dir.join("overlap.txt"), "v3-unsaved-edit\n").expect("edit v3");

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
                    operation_id: "op-r403-p2b-co".to_string(),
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

            // 在 git switch main 完成后、发布 Index 获取 index.lock 之前：用户把 overlap.txt 保存为 v4 且触发 Index 发布失败
            let repo_c = fx.repo_dir.clone();
            set_index_before_lock_hook_for_test(Some(Box::new(move || {
                assert_eq!(
                    fs::read_to_string(repo_c.join("overlap.txt")).expect("read v1 after switch"),
                    "v1\n"
                );
                fs::write(repo_c.join("overlap.txt"), "v4-saved-after-switch\n")
                    .expect("write v4");
                Err(AppError::io_error("模拟切回后获取 index.lock 失败"))
            })));

            let err = repo_execute_undo_in_state(
                &fx.state,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: false,
                    operation_id: "op-r403-p2b-undo".to_string(),
                    expected_state_version: co.snapshot.state_version,
                    expected_index_version: Some(co.snapshot.index_version),
                },
            )
            .await
            .expect_err("R4-03 path2b: post-switch index failure must return error");
            assert_eq!(err.code, AppErrorCode::IoError);
            assert_eq!(
                fs::read_to_string(fx.repo_dir.join("overlap.txt")).expect("read v4"),
                "v4-saved-after-switch\n",
                "R4-03 path2b: post-switch compensation must NEVER overwrite user-saved v4"
            );
            let details = err.details.expect("details");
            let unrestored: Vec<&str> = details
                .get("parkedWorktreeUnrestoredPaths")
                .and_then(serde_json::Value::as_array)
                .expect("unrestored")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            assert_eq!(unrestored, vec!["overlap.txt"]);
        });
    }
}
