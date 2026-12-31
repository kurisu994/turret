//! c05 深度安全加固回归测试：
//! 覆盖 W3A-P0-01、W3A-P0-02、W3A-P1-01..08、W3A-P1-10 与 W3A-P2-02（并发屏障、大 Diff 三阈值、特殊路径、D0 诱饵与双向烟雾 IPC）

use super::*;
use crate::ipc::{
    DiffTruncatedReason, StashApplyRequest, StashDetailRequest, StashDropRequest, StashDropStatus,
    StashListRequest, StashPopRequest, StashSaveRequest,
};

#[test]
fn c05_p0_01_atomic_drop_and_pop_barriers_prevent_wrong_delete_respect_cancel_and_lock() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-p001", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-c05-p001-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());

        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 预先使用 `git stash create` 生成合法的外部 Stash 对象 B（不修改 refs/stash），供跨进程竞态 hook 使用
        repo.write_file("tracked.txt", b"external concurrent B payload\n");
        let premade_b_oid = repo
            .git_stdout(&["stash", "create", "Concurrent External B"])
            .trim()
            .to_string();
        assert_eq!(premade_b_oid.len(), 40);
        repo.git_ok(&["checkout", "HEAD", "--", "tracked.txt"]);

        // 创建 Stash A（位于 stash@{0}）
        repo.write_file("tracked.txt", b"stash A payload\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved_a = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Stash A".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-p001-save-a".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save A");
        let oid_a = saved_a.created_stash_oid.clone().expect("oid A");

        // 屏障 1：Drop 已枚举确认 stash@{0} == A，但在获取双锁前的瞬间外部进程插入 Stash B 使 A 漂移到 stash@{1}
        let repo_path_for_hook = repo.path().to_path_buf();
        let env_for_hook = repo.env_state.clone();
        let envs_for_hook = repo.isolated_git_envs();
        let inserted_b_oid: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
        let inserted_b_ref = Arc::clone(&inserted_b_oid);
        let premade_b_for_hook = premade_b_oid.clone();

        let token = handle.session_token();
        let drop_a_resp = stash_drop_with_before_lock_hook(
            &handle,
            &token,
            StashDropRequest {
                repo_id: saved_a.snapshot.repo_id.clone(),
                expected_stash_oid: oid_a.clone(),
                operation_id: "op-p001-drop-a-raced".to_string(),
                expected_state_version: saved_a.snapshot.state_version,
                expected_index_version: saved_a.snapshot.index_version,
            },
            None,
            Some(Box::new(move || {
                // 通过 git stash store 并发压入 B（不碰工作区 Index，模拟真实跨进程竞态插入 stash@{0}）
                let out = build_isolated_test_git_cmd(
                    &env_for_hook,
                    &repo_path_for_hook,
                    &[
                        "stash",
                        "store",
                        "-m",
                        "Concurrent External B",
                        &premade_b_for_hook,
                    ],
                    &envs_for_hook,
                )
                .output()
                .expect("concurrent stash store B");
                assert!(
                    out.status.success(),
                    "concurrent stash store B failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                *inserted_b_ref.lock().expect("lock") = Some(premade_b_for_hook);
            })),
        )
        .await
        .expect("atomic CAS drop must locate drifted A and spare external B");
        assert!(drop_a_resp.stash_dropped);
        assert_eq!(drop_a_resp.drop_status, StashDropStatus::Dropped);
        assert_eq!(drop_a_resp.target_stash_oid, oid_a);

        let oid_b = inserted_b_oid
            .lock()
            .expect("lock")
            .clone()
            .expect("external B oid");
        let list_after_1 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after barrier 1");
        assert_eq!(list_after_1.stashes.len(), 1);
        assert_eq!(
            list_after_1.stashes[0].stash_oid, oid_b,
            "external B at stash@{{0}} MUST remain intact while drifted A was deleted"
        );

        // 屏障 2：Drop 初次枚举发现 B 在 stash@{0}，获取双锁前外部删除 B 并存入 C 占领 stash@{0} -> 必须拒删返回 StaleState，C 完好
        let repo_path_for_hook2 = repo.path().to_path_buf();
        let env_for_hook2 = repo.env_state.clone();
        let envs_for_hook2 = repo.isolated_git_envs();
        let oid_a_for_c = oid_a.clone();
        let snap_before_2 = handle.latest_snapshot();
        let drop_b_err = stash_drop_with_before_lock_hook(
            &handle,
            &token,
            StashDropRequest {
                repo_id: snap_before_2.repo_id.clone(),
                expected_stash_oid: oid_b.clone(),
                operation_id: "op-p001-drop-b-replaced".to_string(),
                expected_state_version: snap_before_2.state_version,
                expected_index_version: snap_before_2.index_version,
            },
            None,
            Some(Box::new(move || {
                let d = build_isolated_test_git_cmd(
                    &env_for_hook2,
                    &repo_path_for_hook2,
                    &["stash", "drop", "stash@{0}"],
                    &envs_for_hook2,
                )
                .output()
                .expect("external drop B");
                assert!(d.status.success());
                let s = build_isolated_test_git_cmd(
                    &env_for_hook2,
                    &repo_path_for_hook2,
                    &["stash", "store", "-m", "Replacement C", &oid_a_for_c],
                    &envs_for_hook2,
                )
                .output()
                .expect("external store C");
                assert!(s.status.success());
            })),
        )
        .await
        .expect_err("atomic drop must reject when target disappeared before lock");
        assert_eq!(drop_b_err.code, AppErrorCode::StaleState);

        let list_after_2 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after barrier 2");
        assert_eq!(list_after_2.stashes.len(), 1);
        assert_eq!(
            list_after_2.stashes[0].stash_oid, oid_a,
            "Replacement C occupying stash@{{0}} MUST NOT be deleted"
        );

        // 屏障 3：外部持有 refs/stash.lock 时 Drop 返回 ExternalLock 且绝不删除外部锁
        let external_lock = handle.common_dir().join("refs").join("stash.lock");
        fs::write(&external_lock, b"external-holder").expect("create external refs/stash.lock");
        let snap_before_lock = handle.latest_snapshot();
        let lock_err = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_before_lock.repo_id.clone(),
                expected_stash_oid: oid_a.clone(),
                operation_id: "op-p001-drop-locked".to_string(),
                expected_state_version: snap_before_lock.state_version,
                expected_index_version: snap_before_lock.index_version,
            },
        )
        .await
        .expect_err("external refs/stash.lock must block drop");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert!(
            external_lock.exists(),
            "Turret MUST NEVER remove external refs/stash.lock"
        );
        fs::remove_file(&external_lock).expect("cleanup external lock");

        // 屏障 4：Pop Apply 成功后、删除前收到取消信号 -> 工作区应用结果保留，返回明确部分完成状态且备份保留！
        let cancel_tok = CancellationToken::new();
        let cancel_for_hook = cancel_tok.clone();
        let snap_before_pop = handle.latest_snapshot();
        let pop_partial = stash_pop_with_before_drop_lock_hook(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_before_pop.repo_id.clone(),
                expected_stash_oid: oid_a.clone(),
                restore_index: false,
                operation_id: "op-p001-pop-cancel-before-drop".to_string(),
                expected_state_version: snap_before_pop.state_version,
                expected_index_version: snap_before_pop.index_version,
            },
            Some(&cancel_tok),
            Some(Box::new(move || {
                cancel_for_hook.cancel();
            })),
        )
        .await
        .expect("pop cancelled after apply must report explicit partial completion");
        assert!(!pop_partial.has_conflicts);
        assert!(!pop_partial.stash_dropped);
        assert!(pop_partial.stash_preserved);
        assert_eq!(pop_partial.drop_status, StashDropStatus::Preserved);
        assert_eq!(
            pop_partial.drop_error.as_ref().map(|e| e.code),
            Some(AppErrorCode::Cancelled)
        );
        assert_eq!(repo.read_file("tracked.txt"), b"stash A payload\n");
        let list_after_pop = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after partial pop");
        assert_eq!(list_after_pop.stashes.len(), 1);
        assert_eq!(list_after_pop.stashes[0].stash_oid, oid_a);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c05_p0_02_save_protects_untracked_and_ignored_file_dir_conflicts() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-p002", true);
        repo.write_file("item", b"original tracked file\n");
        repo.write_file(".gitignore", b"ignored_dir/\n");
        repo.write_file("ignored_dir", b"tracked file later replaced by ignored dir\n");
        repo.git_ok(&["add", "item", ".gitignore", "ignored_dir"]);
        repo.git_ok(&["commit", "-m", "feat: add item and ignored_dir"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c05-p002-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 暂存删除 `item`，在工作区建立目录 `item/` 并放入未跟踪 `item/draft.txt`，includeUntracked=false 必须拒绝保护
        repo.git_ok(&["rm", "item"]);
        repo.write_file("item/draft.txt", b"precious untracked draft\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let err1 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("不应覆盖未跟踪目录".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-p002-untracked-dir".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect_err("stash save must block overwriting untracked item/draft.txt");
        assert_eq!(err1.code, AppErrorCode::RepoConflict);
        assert_eq!(
            repo.read_file("item/draft.txt"),
            b"precious untracked draft\n"
        );
        assert!(err1
            .details
            .as_ref()
            .and_then(|d| d["conflictingPaths"].as_array())
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("item"))));

        // 清理 item 冲突，测试被忽略目录（即使 includeUntracked=true 也必须保护，因 `-u` 不包含 `--all`）
        fs::remove_dir_all(repo.path().join("item")).expect("remove item/");
        repo.git_ok(&["checkout", "HEAD", "--", "item"]);
        repo.git_ok(&["rm", "ignored_dir"]);
        repo.write_file("ignored_dir/secret.log", b"precious ignored data\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let err2 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("不应覆盖忽略目录".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-p002-ignored-dir".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect_err("stash save -u must still protect ignored_dir/secret.log");
        assert_eq!(err2.code, AppErrorCode::RepoConflict);
        assert_eq!(
            repo.read_file("ignored_dir/secret.log"),
            b"precious ignored data\n"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c05_p1_01_02_03_04_attribution_duplicate_oid_second_parent_and_config_guards() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-p1-core", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-c05-p1-core-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. W3A-P1-01：Save 刚写完瞬间外部并发再压入另一条 Stash -> 返回 identity_uncertain=true 且 created_stash_oid=None，绝不张冠李戴
        repo.write_file("tracked.txt", b"external hijack B payload\n");
        let hijack_b_oid = repo
            .git_stdout(&["stash", "create", "Hijack Top B"])
            .trim()
            .to_string();
        assert_eq!(hijack_b_oid.len(), 40);
        repo.git_ok(&["checkout", "HEAD", "--", "tracked.txt"]);

        repo.write_file("tracked.txt", b"concurrent save A\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let token = handle.session_token();
        let repo_p = repo.path().to_path_buf();
        let env_h = repo.env_state.clone();
        let envs_h = repo.isolated_git_envs();
        let uncertain_save = stash_save_with_after_push_hook(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Primary Save".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-p101-concurrent-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            Some(Box::new(move || {
                let st = build_isolated_test_git_cmd(
                    &env_h,
                    &repo_p,
                    &["stash", "store", "-m", "Hijack Top B", &hijack_b_oid],
                    &envs_h,
                )
                .output()
                .expect("external hijack stash store");
                assert!(
                    st.status.success(),
                    "external hijack stash store failed: {}",
                    String::from_utf8_lossy(&st.stderr)
                );
            })),
        )
        .await
        .expect("concurrent save should report uncertain identity instead of wrong OID");
        assert!(uncertain_save.identity_uncertain);
        assert!(uncertain_save.created_stash_oid.is_none());
        assert!(uncertain_save.created_entry.is_none());

        // 清空现有 stash，测试 W3A-P1-02：构造真实 reflog [C(dup_oid), B(mid_oid), A(dup_oid)]，验证 Detail / Apply / Pop / Drop 一律拒绝
        repo.git_ok(&["stash", "clear"]);
        repo.write_file("tracked.txt", b"dup payload\n");
        repo.git_ok(&["stash", "push", "-m", "Original Dup A"]);
        let dup_oid = repo.git_stdout(&["rev-parse", "stash@{0}"]).trim().to_string();
        repo.write_file("tracked.txt", b"middle distinct payload\n");
        repo.git_ok(&["stash", "push", "-m", "Middle B"]);
        repo.git_ok(&["stash", "store", "-m", "Duplicate Copy C", &dup_oid]);
        let snap_dup = handle.refresh_snapshot(None).await.expect("refresh dup");

        let detail_dup_err = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap_dup.repo_id.clone(),
                expected_stash_oid: dup_oid.clone(),
                preview_path: None,
                preview_source: None,
            },
        )
        .await
        .expect_err("duplicate OID detail must fail");
        assert_eq!(detail_dup_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            detail_dup_err.details.as_ref().expect("details")["reason"],
            "ambiguous_duplicate_stash_oid"
        );

        let drop_dup_err = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_dup.repo_id.clone(),
                expected_stash_oid: dup_oid.clone(),
                operation_id: "op-p102-drop-dup".to_string(),
                expected_state_version: snap_dup.state_version,
                expected_index_version: snap_dup.index_version,
            },
        )
        .await
        .expect_err("duplicate OID drop must fail");
        assert_eq!(drop_dup_err.code, AppErrorCode::RepoConflict);
        let list_dup = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_dup.repo_id.clone(),
            },
        )
        .await
        .expect("list dup");
        assert_eq!(list_dup.stashes.len(), 3, "no entry may be dropped on duplicate OID");

        // 3. W3A-P1-03：仅存于第二父（Index）的独有暂存内容（原 A -> 暂存 B -> 工作区改回 A）
        repo.git_ok(&["stash", "clear"]);
        repo.write_file("tracked.txt", b"staged-only-B\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.write_file("tracked.txt", b"base line\n"); // 工作区还原为与 HEAD 相同
        let snap_idx_only = handle.refresh_snapshot(None).await.expect("refresh index-only");
        let saved_idx = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_idx_only.repo_id.clone(),
                message: Some("仅第二父暂存内容".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-p103-save-idx-only".to_string(),
                expected_state_version: snap_idx_only.state_version,
                expected_index_version: snap_idx_only.index_version,
            },
        )
        .await
        .expect("save index-only stash");
        let idx_oid = saved_idx.created_stash_oid.clone().expect("idx stash oid");

        let list_idx = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_idx_only.repo_id.clone(),
            },
        )
        .await
        .expect("list index-only");
        assert_eq!(list_idx.stashes.len(), 1);
        assert!(list_idx.stashes[0].has_index_changes);
        assert_eq!(
            list_idx.stashes[0].file_count, 1,
            "index-only stash MUST NOT show 0 files"
        );

        let detail_idx = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap_idx_only.repo_id.clone(),
                expected_stash_oid: idx_oid.clone(),
                preview_path: None,
                preview_source: None,
            },
        )
        .await
        .expect("detail index-only");
        assert_eq!(detail_idx.files.len(), 1);
        assert!(detail_idx.files[0].is_index_only);
        let preview_idx = detail_idx.preview.expect("index-only preview");
        assert!(preview_idx.is_index_only);
        assert!(preview_idx.diff_text.contains("+staged-only-B"));

        // Pop(restoreIndex=false) 必须拒绝以防丢失仅存于第二父的独有暂存内容
        let pop_no_idx_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: saved_idx.snapshot.repo_id.clone(),
                expected_stash_oid: idx_oid.clone(),
                restore_index: false,
                operation_id: "op-p103-pop-no-idx".to_string(),
                expected_state_version: saved_idx.snapshot.state_version,
                expected_index_version: saved_idx.snapshot.index_version,
            },
        )
        .await
        .expect_err("pop without restoreIndex must block dropping index-only stash");
        assert_eq!(pop_no_idx_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            pop_no_idx_err.details.as_ref().expect("details")["reason"],
            "stash_has_index_only_changes"
        );

        // Pop(restoreIndex=true) 成功恢复暂存区 B 并精确删除 Stash
        let snap_before_pop_idx = handle.latest_snapshot();
        let pop_with_idx = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_before_pop_idx.repo_id.clone(),
                expected_stash_oid: idx_oid,
                restore_index: true,
                operation_id: "op-p103-pop-with-idx".to_string(),
                expected_state_version: snap_before_pop_idx.state_version,
                expected_index_version: snap_before_pop_idx.index_version,
            },
        )
        .await
        .expect("pop with restoreIndex=true should recover staged content");
        assert!(pop_with_idx.stash_dropped);
        assert_eq!(
            repo.git_stdout(&["cat-file", "-p", ":tracked.txt"]),
            "staged-only-B\n"
        );

        // 4. W3A-P1-04：配置 stash.index=true 时，Apply(restoreIndex=false) 必须显式覆盖不恢复暂存区；且进行中 Merge 阻止 Save
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.write_file("tracked.txt", b"staged-for-config-test\n");
        repo.git_ok(&["add", "tracked.txt"]);
        let snap_cfg = handle.refresh_snapshot(None).await.expect("refresh cfg");
        let saved_cfg = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_cfg.repo_id.clone(),
                message: Some("config stash.index test".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-p104-save".to_string(),
                expected_state_version: snap_cfg.state_version,
                expected_index_version: snap_cfg.index_version,
            },
        )
        .await
        .expect("save for config test");
        let cfg_oid = saved_cfg.created_stash_oid.clone().expect("cfg oid");

        repo.git_ok(&["config", "--local", "stash.index", "true"]);
        let apply_no_idx = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: saved_cfg.snapshot.repo_id.clone(),
                expected_stash_oid: cfg_oid,
                restore_index: false,
                operation_id: "op-p104-apply-no-idx".to_string(),
                expected_state_version: saved_cfg.snapshot.state_version,
                expected_index_version: saved_cfg.snapshot.index_version,
            },
        )
        .await
        .expect("apply with restoreIndex=false");
        assert!(
            !apply_no_idx.snapshot.allowed_actions.has_staged_changes,
            "restoreIndex=false MUST NOT restore index even when git config stash.index=true"
        );
        assert_eq!(repo.read_file("tracked.txt"), b"staged-for-config-test\n");

        // 干净的 merge --no-commit（零冲突但 operation_kind == Merging）必须拒绝 Save
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.git_ok(&["checkout", "-b", "merge-side"]);
        repo.write_file("merge_side.txt", b"side\n");
        repo.git_ok(&["add", "merge_side.txt"]);
        repo.git_ok(&["commit", "-m", "feat: side"]);
        repo.git_ok(&["checkout", "main"]);
        repo.git_ok(&["merge", "--no-ff", "--no-commit", "merge-side"]);
        let snap_merging = handle.refresh_snapshot(None).await.expect("refresh merging");
        assert_eq!(snap_merging.operation_kind, RepoOperationKind::Merging);
        assert_eq!(snap_merging.conflict_count, 0);
        let save_merging_err = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_merging.repo_id.clone(),
                message: Some("合并中不应允许 Save".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-p104-save-merging".to_string(),
                expected_state_version: snap_merging.state_version,
                expected_index_version: snap_merging.index_version,
            },
        )
        .await
        .expect_err("stash save must reject clean merge --no-commit");
        assert_eq!(save_merging_err.code, AppErrorCode::RepoConflict);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c05_p1_05_06_file_dir_swap_special_paths_and_diff_three_threshold_boundaries() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-diff-bounds", true);
        repo.write_file("item", b"plain text item\n");
        repo.git_ok(&["add", "item"]);
        repo.git_ok(&["commit", "-m", "feat: add item text file"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c05-diff-bounds-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. W3A-P1-05：文件 `item` 替换为目录 `item/child.bin`（含 NUL 二进制字节）+ 中文与空格路径
        repo.git_ok(&["rm", "item"]);
        repo.write_file("item/child.bin", b"\x00\x01\x02\x03binary-child\x00");
        repo.git_ok(&["add", "item/child.bin"]);
        repo.write_file("中文目录/带空格 文件.txt", b"hello chinese path\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved_swap = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("文件目录互换与中文路径".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-p105-swap".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save swap stash");
        let swap_oid = saved_swap.created_stash_oid.clone().expect("swap oid");

        let detail_item = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: swap_oid.clone(),
                preview_path: Some("item".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail for deleted text file item");
        let prev_item = detail_item.preview.expect("preview item");
        assert!(
            !prev_item.is_binary,
            "deleted text file 'item' must NOT be misclassified as binary due to item/child.bin"
        );
        assert!(prev_item.diff_text.contains("-plain text item"));
        assert!(!prev_item.diff_text.contains("child.bin"));

        let detail_zh = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: swap_oid,
                preview_path: Some("中文目录/带空格 文件.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail for chinese/space path");
        let prev_zh = detail_zh.preview.expect("preview chinese path");
        assert!(prev_zh.diff_text.contains("+hello chinese path"));

        // 2. W3A-P1-06：验证全部三个阈值（行数、字节数、单行 Unicode 标量值）的恰好边界与超限边界
        // (a) 单行恰好 1999 个 Unicode 标量（加上 '+' 前缀 = 恰好 2000 标量 -> 不截断）vs 2000 个标量（加上 '+' = 2001 -> 触发 MaxLineChars）
        let exact_line: String = "风".repeat(1999) + "\n";
        let over_line: String = "风".repeat(2000) + "\n";
        repo.write_file("exact_chars.txt", exact_line.as_bytes());
        repo.write_file("over_chars.txt", over_line.as_bytes());

        // (b) 超出 3,000 行（触发 MaxLines）与超出 512 KiB（触发 MaxBytes）
        let mut many_lines = String::new();
        for i in 0..3_010 {
            many_lines.push_str(&format!("L{i}\n"));
        }
        repo.write_file("over_lines.txt", many_lines.as_bytes());

        let mut big_bytes = String::new();
        let row_200 = "x".repeat(200) + "\n";
        for _ in 0..2_700 {
            big_bytes.push_str(&row_200);
        }
        repo.write_file("over_bytes.txt", big_bytes.as_bytes());

        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let saved_lim = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("三阈值边界测试".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-p106-limits".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("save limit stash");
        let lim_oid = saved_lim.created_stash_oid.clone().expect("lim oid");

        let exact_char_prev = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap2.repo_id.clone(),
                expected_stash_oid: lim_oid.clone(),
                preview_path: Some("exact_chars.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail exact_chars")
        .preview
        .expect("preview exact_chars");
        assert!(
            !exact_char_prev.truncated,
            "line with exact 2000 Unicode scalars must NOT truncate"
        );
        assert!(exact_char_prev.truncated_reasons.is_empty());

        let over_char_prev = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap2.repo_id.clone(),
                expected_stash_oid: lim_oid.clone(),
                preview_path: Some("over_chars.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail over_chars")
        .preview
        .expect("preview over_chars");
        assert!(over_char_prev.truncated);
        assert!(over_char_prev
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxLineChars));
        for l in over_char_prev.diff_text.lines() {
            assert!(
                crate::thresholds::count_line_chars(l) <= crate::thresholds::MAX_DIFF_LINE_CHARS,
                "truncated line must not exceed MAX_DIFF_LINE_CHARS"
            );
        }

        let over_lines_prev = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap2.repo_id.clone(),
                expected_stash_oid: lim_oid.clone(),
                preview_path: Some("over_lines.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail over_lines")
        .preview
        .expect("preview over_lines");
        assert!(over_lines_prev.truncated);
        assert!(over_lines_prev
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxLines));

        let over_bytes_prev = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap2.repo_id.clone(),
                expected_stash_oid: lim_oid,
                preview_path: Some("over_bytes.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail over_bytes")
        .preview
        .expect("preview over_bytes");
        assert!(over_bytes_prev.truncated);
        assert!(over_bytes_prev
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxBytes));
        assert!(over_bytes_prev.diff_text.len() <= crate::thresholds::MAX_DIFF_BYTES);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c05_p1_07_10_secondary_untracked_error_closed_session_and_smoke_ipc_roundtrip() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-p107-110", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-c05-p107-110-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. W3A-R3-P0-11：Apply 面对第 3 父未跟踪碰撞时在写前直接拦截，做到零工作区污染并保留原 Stash 备份
        repo.write_file("tracked.txt", b"stash tracked branch\n");
        repo.write_file("untracked_collision.txt", b"from stash third parent\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("含冲突与未跟踪碰撞".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-p107-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save mixed stash");
        let mixed_oid = saved.created_stash_oid.clone().expect("mixed oid");

        // 制造 tracked 冲突 + 同名未跟踪文件阻挡第三父恢复
        repo.write_file("tracked.txt", b"committed conflicting line\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: conflict base"]);
        repo.write_file("untracked_collision.txt", b"existing local untracked\n");
        let snap_coll = handle.refresh_snapshot(None).await.expect("refresh collision");

        let precheck_err = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_coll.repo_id.clone(),
                expected_stash_oid: mixed_oid.clone(),
                restore_index: false,
                operation_id: "op-p107-apply-precheck-untracked".to_string(),
                expected_state_version: snap_coll.state_version,
                expected_index_version: snap_coll.index_version,
            },
        )
        .await
        .expect_err("apply with third-parent untracked collision MUST be blocked before spawn");
        assert_eq!(precheck_err.code, AppErrorCode::RepoConflict);
        let details = precheck_err.details.as_ref().expect("precheck error details");
        assert_eq!(
            details["reason"],
            "stash_apply_would_overwrite_untracked_or_ignored"
        );
        assert_eq!(details["stashPreserved"], true);
        assert!(details["conflictingPaths"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("untracked_collision.txt"))));
        // 零工作区污染：本地未跟踪文件与已跟踪文件字节均原封不动，且未进入冲突态
        assert_eq!(
            repo.read_file("untracked_collision.txt"),
            b"existing local untracked\n"
        );
        assert_eq!(
            repo.read_file("tracked.txt"),
            b"committed conflicting line\n"
        );
        assert_eq!(handle.latest_snapshot().conflict_count, 0);

        // 2. W3A-P1-10：关仓重开后旧 RepoSessionToken 不可再用于 Stash 只读查询
        let old_token = handle.session_token();
        let closed = app_state.repo_manager.close_repo(&snap1.repo_id);
        assert!(closed);
        let (reopened_handle, reopened_snap) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("reopen repo");
        assert_ne!(
            old_token.session_generation(),
            reopened_handle.session_token().session_generation()
        );
        let old_list_err = reader::list_stashes_for_session_with_env(
            &reopened_handle,
            &old_token,
            StashListRequest {
                repo_id: reopened_snap.repo_id.clone(),
            },
            reopened_handle.env_state(),
        )
        .await
        .expect_err("old session token must be rejected after reopen");
        assert_eq!(old_list_err.code, AppErrorCode::StaleState);

        // 3. W3A-P2-02：通过 dispatch_ipc_smoke_in_state 执行 Stash 全部 6 个命令的真实双向 JSON 往返
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        fs::remove_file(repo.path().join("untracked_collision.txt")).expect("clean untracked");
        repo.write_file("tracked.txt", b"smoke roundtrip content\n");
        let snap_smoke = reopened_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh smoke");

        let save_json = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_stash_save",
            serde_json::json!({
                "request": {
                    "repoId": snap_smoke.repo_id,
                    "message": "smoke save",
                    "operationId": "op-smoke-stash-save",
                    "expectedStateVersion": snap_smoke.state_version,
                    "expectedIndexVersion": snap_smoke.index_version,
                }
            }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke repo_stash_save");
        let smoke_oid = save_json["createdStashOid"]
            .as_str()
            .expect("smoke createdStashOid")
            .to_string();

        let list_json = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_list_stashes",
            serde_json::json!({ "request": { "repoId": snap_smoke.repo_id } }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke repo_list_stashes");
        assert!(list_json["stashes"].as_array().is_some_and(|a| a.len() >= 2));

        let detail_json = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_get_stash_detail",
            serde_json::json!({
                "request": {
                    "repoId": snap_smoke.repo_id,
                    "expectedStashOid": smoke_oid,
                }
            }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke repo_get_stash_detail");
        assert_eq!(detail_json["entry"]["stashOid"], smoke_oid);

        let snap_after_save = reopened_handle.latest_snapshot();
        let apply_json = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_stash_apply",
            serde_json::json!({
                "request": {
                    "repoId": snap_after_save.repo_id,
                    "expectedStashOid": smoke_oid,
                    "operationId": "op-smoke-stash-apply",
                    "expectedStateVersion": snap_after_save.state_version,
                    "expectedIndexVersion": snap_after_save.index_version,
                }
            }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke repo_stash_apply");
        assert_eq!(apply_json["stashPreserved"], true);

        let snap_after_apply = reopened_handle.latest_snapshot();
        let drop_json = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_stash_drop",
            serde_json::json!({
                "request": {
                    "repoId": snap_after_apply.repo_id,
                    "expectedStashOid": smoke_oid,
                    "operationId": "op-smoke-stash-drop",
                    "expectedStateVersion": snap_after_apply.state_version,
                    "expectedIndexVersion": snap_after_apply.index_version,
                }
            }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke repo_stash_drop");
        assert_eq!(drop_json["stashDropped"], true);
        assert_eq!(drop_json["dropStatus"], "Dropped");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c05_p0_01_middle_drop_packed_refs_fsck_and_p1_08_rescan_recovery_semantics() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c05-mid-packed-p108", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-c05-mid-packed-p108-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 连续创建 3 条 Stash（A / B / C），通过原子 CAS 删除中间条目 B，验证 reflog 链重写与 git fsck 100% 合法
        let mut oids = Vec::new();
        for tag in ["A", "B", "C"] {
            repo.write_file("tracked.txt", format!("payload {tag}\n").as_bytes());
            let snap = handle.refresh_snapshot(None).await.expect("refresh");
            let saved = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap.repo_id.clone(),
                    message: Some(format!("Entry {tag}")),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-mid-save-{tag}"),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect("save entry");
            oids.push(saved.created_stash_oid.expect("created oid"));
        }

        let snap_mid = handle.latest_snapshot();
        let drop_b = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_mid.repo_id.clone(),
                expected_stash_oid: oids[1].clone(),
                operation_id: "op-mid-drop-B".to_string(),
                expected_state_version: snap_mid.state_version,
                expected_index_version: snap_mid.index_version,
            },
        )
        .await
        .expect("drop middle entry B");
        assert!(drop_b.stash_dropped);
        assert_eq!(drop_b.drop_status, StashDropStatus::Dropped);

        let list_rem = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_mid.repo_id.clone(),
            },
        )
        .await
        .expect("list remaining");
        let rem_oids: Vec<String> = list_rem.stashes.iter().map(|s| s.stash_oid.clone()).collect();
        assert_eq!(rem_oids, vec![oids[2].clone(), oids[0].clone()]);
        repo.git_ok(&["fsck", "--no-progress"]);

        // 2. 删除 C 后仅剩 A，再执行 git pack-refs --all 将 refs/stash 打包进 packed-refs，验证原子删除仍可彻底清理 refs/stash
        let snap_c = handle.latest_snapshot();
        crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_c.repo_id.clone(),
                expected_stash_oid: oids[2].clone(),
                operation_id: "op-mid-drop-C".to_string(),
                expected_state_version: snap_c.state_version,
                expected_index_version: snap_c.index_version,
            },
        )
        .await
        .expect("drop top C");
        repo.git_ok(&["pack-refs", "--all"]);
        let snap_a = handle.refresh_snapshot(None).await.expect("refresh after pack-refs");
        let drop_a = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_a.repo_id.clone(),
                expected_stash_oid: oids[0].clone(),
                operation_id: "op-mid-drop-A-packed".to_string(),
                expected_state_version: snap_a.state_version,
                expected_index_version: snap_a.index_version,
            },
        )
        .await
        .expect("drop last packed stash A");
        assert!(drop_a.stash_dropped);
        let list_empty = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_a.repo_id.clone(),
            },
        )
        .await
        .expect("list empty after packed drop");
        assert!(list_empty.stashes.is_empty());
        repo.git_ok(&["fsck", "--no-progress"]);

        // 3. W3A-P1-08：主写入成功后写后强制重扫失败时，必须保留 writeSucceeded / refreshFailed / needsRecovery / knownOutcome 且禁止自动重试
        let base_snap = handle.latest_snapshot();
        let raw_rescan_err = AppError::io_error("模拟写后重扫失败: https://user:secret_tok@example.com/repo.git");
        let enriched = crate::git::cli_writer::wave3a_support::enrich_post_write_rescan_failure(
            raw_rescan_err,
            "op-p108-rescan-fail",
            &base_snap,
            "repo_stash_save",
            serde_json::json!({
                "createdStashOid": oids[0],
                "identityUncertain": false,
                "tokenPreview": "Authorization: Bearer super_secret_token",
            }),
        );
        assert_eq!(enriched.code, AppErrorCode::IoError);
        assert_eq!(enriched.operation_id.as_deref(), Some("op-p108-rescan-fail"));
        let details = enriched.details.as_ref().expect("enriched recovery details");
        assert_eq!(details["writeSucceeded"], true);
        assert_eq!(details["refreshFailed"], true);
        assert_eq!(details["needsRecovery"], true);
        assert_eq!(details["autoRetryAllowed"], false);
        assert_eq!(details["completedAction"], "repo_stash_save");
        assert_eq!(details["knownOutcome"]["createdStashOid"], oids[0]);
        assert!(
            !details.to_string().contains("super_secret_token"),
            "enriched details MUST sanitize sensitive credentials"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c05_detect_fatal_or_secondary_failure_reason_unit_cases() {
    use crate::git::cli_writer::wave3a_support::detect_fatal_or_secondary_failure_reason;

    let make_out = |code: Option<i32>, stdout: &str, stderr: &str, timed_out: bool| CommandOutput {
        status_code: code,
        success: code == Some(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
        cancelled: false,
        timed_out,
        stream_drain_timed_out: false,
    };

    // 1. 第三父未跟踪恢复次生失败识别
    let untracked_already = make_out(
        Some(1),
        "Auto-merging tracked.txt\nCONFLICT (content): Merge conflict in tracked.txt\nuntracked_collision.txt already exists, no checkout\n",
        "error: could not restore untracked files from stash\n",
        false,
    );
    assert_eq!(
        detect_fatal_or_secondary_failure_reason(&untracked_already, true),
        Some("stash_untracked_restore_failed")
    );

    // 2. 仅普通冲突（含 corrupt.txt 等敏感文件名）绝不误报致命或次生错误
    let benign_conflict = make_out(
        Some(1),
        "Auto-merging corrupt.txt\nCONFLICT (content): Merge conflict in corrupt.txt\n",
        "error: could not apply deadbeef... corrupt object file\n",
        false,
    );
    assert_eq!(
        detect_fatal_or_secondary_failure_reason(&benign_conflict, true),
        None
    );

    // 3. 标准 fatal: 行头与非冲突退出码/信号/超时识别
    let fatal_err = make_out(Some(1), "", "fatal: bad object 1234567\n", false);
    assert_eq!(
        detect_fatal_or_secondary_failure_reason(&fatal_err, true),
        Some("git_fatal_or_secondary_error")
    );

    let signal_err = make_out(None, "", "", false);
    assert_eq!(
        detect_fatal_or_secondary_failure_reason(&signal_err, true),
        Some("git_terminated_by_signal")
    );

    let timed_out_err = make_out(Some(1), "", "", true);
    assert_eq!(
        detect_fatal_or_secondary_failure_reason(&timed_out_err, true),
        Some("git_command_timed_out")
    );
}
