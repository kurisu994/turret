//! c05 回归测试：Stash Save（含/不含 `-u`、空工作区拒写、自定义备注、keepIndex）、List、Detail（含未跟踪文件与 Diff 预览、OID 不匹配拒读）、
//! Apply（保留条目 + 冲突保留条目）、Pop（干净成功删除 + 冲突绝不删除）与 Drop（序号漂移按 OID 精准删除 + 不存在 OID 拒删）

use super::*;
use crate::ipc::{
    StashApplyRequest, StashDetailRequest, StashDropRequest, StashListRequest, StashPopRequest,
    StashSaveRequest,
};

#[test]
fn c05_stash_save_empty_untracked_only_and_keep_index_and_list() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-save", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c05-save-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let head_oid = snap0.head_oid.clone().expect("initial head oid");

        // 1. 初始空 Stash 列表返回空数组不报错
        let list0 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("empty stash list should succeed");
        assert!(list0.stashes.is_empty());

        // 2. 完全干净工作区拒绝创建 Stash（清晰中文错误，不静默吞掉）
        let empty_err = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap0.repo_id.clone(),
                message: Some("空工作区测试".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-c05-save-empty".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect_err("clean worktree must reject stash save");
        assert_eq!(empty_err.code, AppErrorCode::InvalidInput);
        assert!(empty_err.message.contains("可贮藏"));

        // 3. 仅有未跟踪文件且未开启 -u 时必须拒绝，且未跟踪文件完好保留
        repo.write_file("untracked_only.txt", b"draft untracked content\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let no_u_err = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("未开 -u".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-c05-save-no-u".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect_err("untracked-only without -u must reject");
        assert_eq!(no_u_err.code, AppErrorCode::InvalidInput);
        assert!(no_u_err.message.contains("未跟踪"));
        assert!(repo.path().join("untracked_only.txt").exists());

        // 4. 开启 include_untracked=true 并附自定义备注创建 Stash（前序失败重扫推进了 stateVersion，获取最新快照版本）
        let snap1_latest = handle.latest_snapshot();
        let save_u = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1_latest.repo_id.clone(),
                message: Some("自定义备注：保存未跟踪草稿".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-c05-save-with-u".to_string(),
                expected_state_version: snap1_latest.state_version,
                expected_index_version: snap1_latest.index_version,
            },
        )
        .await
        .expect("stash save with -u should succeed");
        let saved_u_oid = save_u
            .created_stash_oid
            .clone()
            .expect("unique created stash oid");
        assert_eq!(saved_u_oid.len(), 40);
        assert!(!save_u.identity_uncertain);
        assert!(!repo.path().join("untracked_only.txt").exists());
        assert!(save_u.snapshot.files.is_empty());

        let list1 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after save -u");
        assert_eq!(list1.stashes.len(), 1);
        let entry0 = &list1.stashes[0];
        assert_eq!(entry0.stash_oid, saved_u_oid);
        assert_eq!(entry0.index, 0);
        assert_eq!(entry0.ref_name, "stash@{0}");
        assert_eq!(entry0.branch_name.as_deref(), Some("main"));
        assert_eq!(entry0.message, "自定义备注：保存未跟踪草稿");
        assert_eq!(entry0.base_commit_oid, head_oid);
        assert!(entry0.timestamp_ms > 0);
        assert!(entry0.has_untracked);
        assert_eq!(entry0.file_count, 1);

        // 5. 测试 keepIndex=true：已暂存改动留在暂存区，未暂存改动被贮藏
        repo.write_file("README.md", b"# Staged change\n");
        repo.git_ok(&["add", "README.md"]);
        repo.write_file("tracked.txt", b"unstaged work\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
        let save_keep = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("保留暂存区".to_string()),
                include_untracked: false,
                keep_index: true,
                operation_id: "op-c05-save-keep-index".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("stash save with keepIndex should succeed");
        assert_eq!(repo.read_file("README.md"), b"# Staged change\n");
        assert_eq!(repo.read_file("tracked.txt"), b"base line\n");
        assert!(save_keep.snapshot.allowed_actions.has_staged_changes);
    });
}

#[test]
fn c05_stash_detail_shows_tracked_and_untracked_previews_and_rejects_mismatched_oid() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-detail", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c05-detail-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.write_file("tracked.txt", b"base line\nadded in tracked\n");
        repo.write_file("extra/untracked.txt", b"brand new untracked line\n");
        let snap = handle.refresh_snapshot(None).await.expect("refresh");

        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap.repo_id.clone(),
                message: Some("混合追踪与未跟踪".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-c05-detail-save".to_string(),
                expected_state_version: snap.state_version,
                expected_index_version: snap.index_version,
            },
        )
        .await
        .expect("save mixed stash");

        let saved_oid = saved
            .created_stash_oid
            .clone()
            .expect("unique saved stash oid");

        // 1. 默认详情含两个文件与首个文件预览
        let detail_tracked = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap.repo_id.clone(),
                expected_stash_oid: saved_oid.clone(),
                preview_path: Some("tracked.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("get stash detail for tracked");
        assert_eq!(detail_tracked.entry.stash_oid, saved_oid);
        assert_eq!(detail_tracked.entry.branch_name.as_deref(), Some("main"));
        assert_eq!(detail_tracked.entry.message, "混合追踪与未跟踪");
        assert!(detail_tracked.entry.has_untracked);
        assert_eq!(detail_tracked.files.len(), 2);
        assert!(detail_tracked
            .files
            .iter()
            .any(|f| f.repo_path == "tracked.txt" && !f.is_untracked));
        assert!(detail_tracked.files.iter().any(|f| {
            f.repo_path == "extra/untracked.txt"
                && f.is_untracked
                && f.status == FileChangeStatus::Untracked
        }));
        let tracked_preview = detail_tracked.preview.expect("tracked preview");
        assert!(!tracked_preview.is_untracked);
        assert!(tracked_preview.diff_text.contains("+added in tracked"));

        // 2. 指定第 3 父提交未跟踪文件预览
        let detail_untracked = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap.repo_id.clone(),
                expected_stash_oid: saved_oid.clone(),
                preview_path: Some("extra/untracked.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("get stash detail for untracked");
        let untracked_preview = detail_untracked.preview.expect("untracked preview");
        assert!(untracked_preview.is_untracked);
        assert!(untracked_preview
            .diff_text
            .contains("+brand new untracked line"));

        // 3. 错误/不匹配的 expectedStashOid（合法非全零）必须拒读并返回 StaleState
        let fake_oid = "f".repeat(40);
        let mismatch_err = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap.repo_id.clone(),
                expected_stash_oid: fake_oid,
                preview_path: None,
                preview_source: None,
            },
        )
        .await
        .expect_err("mismatched expectedStashOid must fail");
        assert_eq!(mismatch_err.code, AppErrorCode::StaleState);
    });
}

#[test]
fn c05_stash_apply_preserves_entry_and_conflict_keeps_stash_intact() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-apply", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c05-apply-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.write_file("tracked.txt", b"stash version line\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("待应用条目".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-c05-apply-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save stash");

        let saved_oid = saved
            .created_stash_oid
            .clone()
            .expect("unique saved stash oid");

        // 1. 干净 Apply：恢复内容且原 Stash 完整保留
        let apply_ok = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: saved.snapshot.repo_id.clone(),
                expected_stash_oid: saved_oid.clone(),
                restore_index: false,
                operation_id: "op-c05-apply-clean".to_string(),
                expected_state_version: saved.snapshot.state_version,
                expected_index_version: saved.snapshot.index_version,
            },
        )
        .await
        .expect("clean apply should succeed");
        assert!(!apply_ok.has_conflicts);
        assert!(apply_ok.stash_preserved);
        assert!(!apply_ok.stash_dropped);
        assert_eq!(repo.read_file("tracked.txt"), b"stash version line\n");

        let list_after_apply = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after apply");
        assert_eq!(list_after_apply.stashes.len(), 1);
        assert_eq!(list_after_apply.stashes[0].stash_oid, saved_oid);

        // 2. 制造冲突提交后再 Apply：返回 hasConflicts=true 与刷新后快照，且原 Stash 绝不丢失
        repo.write_file("tracked.txt", b"conflicting committed line\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: conflicting commit"]);
        let snap_conflict_base = handle.refresh_snapshot(None).await.expect("refresh");

        let apply_conflict = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_conflict_base.repo_id.clone(),
                expected_stash_oid: saved_oid.clone(),
                restore_index: false,
                operation_id: "op-c05-apply-conflict".to_string(),
                expected_state_version: snap_conflict_base.state_version,
                expected_index_version: snap_conflict_base.index_version,
            },
        )
        .await
        .expect("conflicting apply must return structured conflict response");
        assert!(apply_conflict.has_conflicts);
        assert!(apply_conflict.stash_preserved);
        assert!(!apply_conflict.stash_dropped);
        assert!(apply_conflict.snapshot.conflict_count > 0);
        assert!(apply_conflict
            .snapshot
            .conflicted_paths
            .contains(&"tracked.txt".to_string()));

        let list_after_conflict = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after conflict apply");
        assert_eq!(list_after_conflict.stashes.len(), 1);
        assert_eq!(list_after_conflict.stashes[0].stash_oid, saved_oid);
    });
}

#[test]
fn c05_stash_pop_preserves_on_conflict_and_drops_exact_oid_on_clean_success() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-pop", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c05-pop-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let base_oid = snap0.head_oid.clone().expect("base head");

        repo.write_file("tracked.txt", b"pop stash change\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("待弹出条目".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-c05-pop-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save stash for pop");

        let saved_oid = saved
            .created_stash_oid
            .clone()
            .expect("unique saved stash oid");

        // 1. 制造冲突后执行 Pop：绝不可删除该 Stash 条目
        repo.write_file("tracked.txt", b"diverged commit line\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: diverge for pop conflict"]);
        let snap_div = handle.refresh_snapshot(None).await.expect("refresh");

        let pop_conflict = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_div.repo_id.clone(),
                expected_stash_oid: saved_oid.clone(),
                restore_index: false,
                operation_id: "op-c05-pop-conflict".to_string(),
                expected_state_version: snap_div.state_version,
                expected_index_version: snap_div.index_version,
            },
        )
        .await
        .expect("conflicting pop must return structured conflict response");
        assert!(pop_conflict.has_conflicts);
        assert!(pop_conflict.stash_preserved);
        assert!(!pop_conflict.stash_dropped);
        assert!(pop_conflict.snapshot.conflict_count > 0);

        let list_after_conflict_pop = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_div.repo_id.clone(),
            },
        )
        .await
        .expect("list after conflict pop");
        assert_eq!(
            list_after_conflict_pop.stashes.len(),
            1,
            "conflicting pop MUST NEVER drop the stash"
        );
        assert_eq!(list_after_conflict_pop.stashes[0].stash_oid, saved_oid);

        // 2. 重置回干净基准后再次 Pop：干净成功并精确删除该 Stash 条目
        repo.git_ok(&["reset", "--hard", &base_oid]);
        let snap_clean = handle.refresh_snapshot(None).await.expect("refresh clean");

        let pop_ok = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_clean.repo_id.clone(),
                expected_stash_oid: saved_oid,
                restore_index: false,
                operation_id: "op-c05-pop-clean".to_string(),
                expected_state_version: snap_clean.state_version,
                expected_index_version: snap_clean.index_version,
            },
        )
        .await
        .expect("clean pop should succeed");
        assert!(!pop_ok.has_conflicts);
        assert!(!pop_ok.stash_preserved);
        assert!(pop_ok.stash_dropped);
        assert_eq!(repo.read_file("tracked.txt"), b"pop stash change\n");

        let list_final = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_clean.repo_id.clone(),
            },
        )
        .await
        .expect("list after clean pop");
        assert!(list_final.stashes.is_empty());
    });
}

#[test]
fn c05_stash_drop_follows_drifted_oid_and_never_deletes_wrong_entry() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-drop", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c05-drop-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 创建 Stash A（最初在 stash@{0}）
        repo.write_file("tracked.txt", b"stash A content\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved_a = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Stash A".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-c05-save-a".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save stash A");
        let oid_a = saved_a
            .created_stash_oid
            .clone()
            .expect("unique oid for stash A");

        // 2. 外部插入 Stash B，使 Stash B 占据 stash@{0}、Stash A 漂移至 stash@{1}
        repo.write_file("README.md", b"# Stash B content\n");
        repo.git_ok(&["stash", "push", "-m", "Stash B"]);
        let oid_b = repo.git_stdout(&["rev-parse", "stash@{0}"]).trim().to_string();
        assert_ne!(oid_a, oid_b);

        // 3. 外部 stash push 修改过 Index 后，先确认旧版本会被写队列拦截，再以最新快照版本按 oid_a 精准删除漂移至 stash@{1} 的 A
        let stale_drop = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: saved_a.snapshot.repo_id.clone(),
                expected_stash_oid: oid_a.clone(),
                operation_id: "op-c05-drop-a-stale-ver".to_string(),
                expected_state_version: saved_a.snapshot.state_version,
                expected_index_version: saved_a.snapshot.index_version,
            },
        )
        .await
        .expect_err("stale version after external stash push must be rejected first");
        assert_eq!(stale_drop.code, AppErrorCode::StaleState);

        let snap_drifted = handle.latest_snapshot();
        let drop_a = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_drifted.repo_id.clone(),
                expected_stash_oid: oid_a.clone(),
                operation_id: "op-c05-drop-a-drifted".to_string(),
                expected_state_version: snap_drifted.state_version,
                expected_index_version: snap_drifted.index_version,
            },
        )
        .await
        .expect("drop drifted stash A by exact OID should succeed");
        assert!(drop_a.stash_dropped);
        assert!(!drop_a.stash_preserved);
        assert_eq!(drop_a.target_stash_oid, oid_a);

        let list_after_drop = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after drop A");
        assert_eq!(list_after_drop.stashes.len(), 1);
        assert_eq!(
            list_after_drop.stashes[0].stash_oid, oid_b,
            "Stash B must remain intact when dropping drifted Stash A"
        );
        assert_eq!(list_after_drop.stashes[0].message, "Stash B");

        // 4. 在不改动 Index 的情况下通过 git stash store 静默压入新条目（使 oid_b 漂移至 stash@{1}，且 stateVersion 未变）
        repo.git_ok(&["stash", "store", "-m", "Stash C stored", &oid_a]);
        assert_eq!(
            repo.git_stdout(&["rev-parse", "stash@{0}"]).trim(),
            oid_a,
            "stash@{{0}} is now Stash C"
        );
        assert_eq!(
            repo.git_stdout(&["rev-parse", "stash@{1}"]).trim(),
            oid_b,
            "stash@{{1}} is now drifted Stash B"
        );
        let snap_before_silent_drop = handle.latest_snapshot();
        let drop_b_silent = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_before_silent_drop.repo_id.clone(),
                expected_stash_oid: oid_b.clone(),
                operation_id: "op-c05-drop-b-silent-drift".to_string(),
                expected_state_version: snap_before_silent_drop.state_version,
                expected_index_version: snap_before_silent_drop.index_version,
            },
        )
        .await
        .expect("drop silently drifted stash B by exact OID must succeed without touching Stash C");
        assert!(drop_b_silent.stash_dropped);
        assert_eq!(drop_b_silent.target_stash_oid, oid_b);

        let list_after_silent = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after silent drift drop");
        assert_eq!(list_after_silent.stashes.len(), 1);
        assert_eq!(list_after_silent.stashes[0].stash_oid, oid_a);

        // 5. 再次以已不存在的 oid_b 请求 Drop：必须拒绝且绝不误删当前占据 stash@{0} 的条目
        let snap_after = handle.latest_snapshot();
        let drop_missing_err = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_after.repo_id.clone(),
                expected_stash_oid: oid_b,
                operation_id: "op-c05-drop-missing".to_string(),
                expected_state_version: snap_after.state_version,
                expected_index_version: snap_after.index_version,
            },
        )
        .await
        .expect_err("dropping nonexistent stash OID must fail");
        assert_eq!(drop_missing_err.code, AppErrorCode::StaleState);

        let list_final = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after rejected drop");
        assert_eq!(list_final.stashes.len(), 1);
        assert_eq!(list_final.stashes[0].stash_oid, oid_a);
    });
}
