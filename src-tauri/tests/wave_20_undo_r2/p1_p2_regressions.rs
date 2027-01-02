//! M2 Wave 1A 第 2 轮收敛回归测试：P1-01、P1-03 ~ P1-10、P1-12 ~ P1-14 与 P2-01 ~ P2-02

use super::*;
use turret_lib::commands::repo_close_in_state;
use turret_lib::ipc::UNDO_REVALIDATION_TOKEN_PREFIX;

#[test]
fn undo_p1_01_same_path_repo_replacement_isolates_undo_stack() {
    let h = IsolatedUndoHarness::new("turret-undo-p101");
    let repo_dir = h.init_seeded_repo("repo-slot");
    let backup_dir = h.root_path().join("repo-slot-old");

    let rt = build_rt();
    rt.block_on(async {
        let snap1 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open original repo");
        fs::write(repo_dir.join("README.md"), "repo 1 discard content\n").expect("edit");
        let _ = repo_get_snapshot_in_state(&h.state, snap1.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["README.md".to_string()],
            },
        )
        .await
        .expect("prep");
        let _ = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p101-disc".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard");
        let old_state = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("old state");
        let old_entry_id = old_state.top_entry.expect("top entry").entry_id;

        // 关闭旧仓，将相同提交的新物理克隆替换到完全相同的磁盘路径
        repo_close_in_state(&h.state, snap1.repo_id.clone())
            .await
            .expect("close old repo");
        fs::rename(&repo_dir, &backup_dir).expect("move old repo aside");
        h.run_git(
            h.root_path(),
            &[
                "clone",
                &backup_dir.to_string_lossy(),
                &repo_dir.to_string_lossy(),
            ],
        );

        let snap2 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open replacement repo at same path");
        let new_state = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap2.repo_id.clone(),
            },
        )
        .await
        .expect("new state");
        assert!(
            !new_state.can_undo && new_state.stack_depth == 0,
            "P1-01: replacement repo at same path must have an isolated empty undo stack"
        );

        let cross_err = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap2.repo_id.clone(),
                expected_entry_id: Some(old_entry_id),
            },
        )
        .await
        .expect_err("P1-01: old physical repo entryId must be rejected");
        assert_eq!(cross_err.code, AppErrorCode::InvalidInput);
    });
}

#[test]
fn undo_p1_03_index_extended_flags_lossless_round_trip_and_drift_detection() {
    let h = IsolatedUndoHarness::new("turret-undo-p103");
    let repo_dir = h.init_seeded_repo("repo-p103");
    fs::write(repo_dir.join("au.txt"), "assume-v1\n").expect("write au");
    fs::write(repo_dir.join("sw.txt"), "skip-v1\n").expect("write sw");
    h.run_git(&repo_dir, &["add", "au.txt", "sw.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: add au and sw"]);
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    fs::write(repo_dir.join("au.txt"), "assume-v2\n").expect("write au v2");
    fs::write(repo_dir.join("sw.txt"), "skip-v2\n").expect("write sw v2");
    fs::write(repo_dir.join("c2.txt"), "c2\n").expect("write c2");
    h.run_git(&repo_dir, &["add", "au.txt", "sw.txt", "c2.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: c2"]);
    let c2_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    // 设置三种扩展标志：intent-to-add、assume-unchanged、skip-worktree
    fs::write(repo_dir.join("ita.txt"), "intent-to-add body\n").expect("write ita");
    h.run_git(&repo_dir, &["add", "-N", "ita.txt"]);
    h.run_git(&repo_dir, &["update-index", "--assume-unchanged", "au.txt"]);
    h.run_git(&repo_dir, &["update-index", "--skip-worktree", "sw.txt"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let mixed = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Mixed,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-p103-reset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("reset mixed");

        // ResetMixed 到 c1 后 au.txt 与 sw.txt 的扩展标志已被清零；此时外部给 README.md 加上 assume-unchanged 必须被检出为 IndexModified
        h.run_git(&repo_dir, &["update-index", "--assume-unchanged", "README.md"]);
        let pv_drift = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview flag drift");
        assert!(pv_drift
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::IndexModified));

        // 恢复外部变动后执行干净撤销，核验全部 3 种扩展标志无损还原
        h.run_git(
            &repo_dir,
            &["update-index", "--no-assume-unchanged", "README.md"],
        );
        let pv_clean = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview clean");
        assert!(!pv_clean.has_external_changes);

        let ref_live = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let _undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_clean.entry_id,
                revalidation_token: pv_clean.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p103-undo".to_string(),
                expected_state_version: ref_live.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo reset mixed restoring all flags");
        let _ = mixed;

        let ls_v = h.run_git(&repo_dir, &["ls-files", "-v"]);
        assert!(
            ls_v.lines().any(|l| l.starts_with("h ") && l.ends_with("au.txt")),
            "assume-unchanged (h) must be restored: {ls_v}"
        );
        assert!(
            ls_v.lines().any(|l| l.starts_with("S ") && l.ends_with("sw.txt")),
            "skip-worktree (S) must be restored: {ls_v}"
        );
        let debug_ita = h.run_git(&repo_dir, &["ls-files", "--debug", "--", "ita.txt"]);
        let parsed_flags = debug_ita
            .split("flags:")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .expect("parse hex flags from ls-files --debug");
        assert_ne!(
            parsed_flags & 0x2000_0000,
            0,
            "intent-to-add flag (0x20000000) must be restored losslessly: {debug_ita}"
        );
    });
}

#[test]
fn undo_p1_04_active_merge_hard_block_and_conflict_resolution_commit_restores_merge_head() {
    let h = IsolatedUndoHarness::new("turret-undo-p104");
    let repo_dir = h.init_seeded_repo("repo-p104");
    h.run_git(&repo_dir, &["checkout", "-b", "feature/c"]);
    fs::write(repo_dir.join("README.md"), "branch side\n").expect("write branch");
    h.run_git(&repo_dir, &["add", "README.md"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: branch side"]);
    let branch_tip = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 先正常提交一次（制造冲突前压栈记录）
        fs::write(repo_dir.join("README.md"), "main side\n").expect("write main");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                operation_id: "op-p104-stage".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stage");
        let c_main = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: main side".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p104-commit-main".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit main");

        // 1. 触发冲突合并进入活动 MERGE_HEAD 状态 -> 即使 allowOverwrite=true 也必须硬阻断通用撤销！
        let _ = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "feature/c".to_string(),
                no_fast_forward: false,
                operation_id: "op-p104-merge-conflict".to_string(),
                expected_state_version: c_main.state_version,
            },
        )
        .await
        .expect_err("conflict expected");
        assert!(repo_dir.join(".git").join("MERGE_HEAD").exists());

        let pv_active = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview during active merge");
        assert!(pv_active
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::RepoOperationActive));

        let ref_conf = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh conf");
        let block_err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_active.entry_id,
                revalidation_token: pv_active.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p104-block-active".to_string(),
                expected_state_version: ref_conf.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P1-04: active MERGE_HEAD must hard-block generic undo");
        assert_eq!(block_err.code, AppErrorCode::RepoConflict);

        // 2. 解决冲突并提交合并 -> 撤销该冲突解决提交必须恢复 .git/MERGE_HEAD，使再次提交仍生成双亲合并提交！
        fs::write(repo_dir.join("README.md"), "resolved both sides\n").expect("resolve");
        let ref_res = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh res");
        let st_res = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                operation_id: "op-p104-stage-res".to_string(),
                expected_state_version: ref_res.state_version,
                expected_index_version: ref_res.index_version,
            },
        )
        .await
        .expect("stage resolved");
        let merge_commit = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "merge: resolve conflict".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p104-commit-merge".to_string(),
                expected_state_version: st_res.state_version,
                expected_index_version: st_res.index_version,
            },
        )
        .await
        .expect("commit conflict resolution");
        assert!(!repo_dir.join(".git").join("MERGE_HEAD").exists());

        let pv_mc = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview merge-resolution undo");
        assert!(!pv_mc.has_external_changes);
        let undone_mc = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_mc.entry_id,
                revalidation_token: pv_mc.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p104-undo-mc".to_string(),
                expected_state_version: merge_commit.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo conflict-resolution commit");

        let restored_merge_head =
            fs::read_to_string(repo_dir.join(".git").join("MERGE_HEAD")).expect("MERGE_HEAD restored");
        assert_eq!(restored_merge_head.trim(), branch_tip);

        // 再次提交应产生双亲合并提交而非单亲提交
        let _recommit = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "merge: re-commit after undo".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p104-recommit".to_string(),
                expected_state_version: undone_mc.snapshot.state_version,
                expected_index_version: undone_mc.snapshot.index_version,
            },
        )
        .await
        .expect("recommit");
        let parents = h.run_git(&repo_dir, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "P1-04: re-committing after undoing conflict resolution must preserve 2 parents: {parents}"
        );
    });
}

#[test]
fn undo_p1_05_delete_branch_restores_full_local_config_section_and_detects_drift() {
    let h = IsolatedUndoHarness::new("turret-undo-p105");
    let repo_dir = h.init_seeded_repo("repo-p105");
    h.run_git(&repo_dir, &["branch", "feature/cfg"]);
    let cfg_oid = h.run_git(&repo_dir, &["rev-parse", "refs/heads/feature/cfg"]);
    h.run_git(
        &repo_dir,
        &["config", "--local", "branch.feature/cfg.remote", "origin"],
    );
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "--add",
            "branch.feature/cfg.merge",
            "refs/heads/first",
        ],
    );
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "--add",
            "branch.feature/cfg.merge",
            "refs/heads/second",
        ],
    );
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "branch.feature/cfg.pushRemote",
            "fork-origin",
        ],
    );
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "branch.feature/cfg.description",
            "rich multi-key config",
        ],
    );

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let deleted = repo_branch_delete_in_state(
            &h.state,
            BranchDeleteRequest {
                repo_id: snap0.repo_id.clone(),
                name: "feature/cfg".to_string(),
                force: true,
                expected_oid: Some(cfg_oid.clone()),
                operation_id: "op-p105-del".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("delete branch");

        // 删除后外部仅修改 branch.feature/cfg.remote 必须被预览检出二改
        h.run_git(
            &repo_dir,
            &["config", "--local", "branch.feature/cfg.remote", "rogue"],
        );
        let pv_drift = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview config drift");
        assert!(pv_drift.has_external_changes);
        assert!(pv_drift
            .external_changes
            .iter()
            .any(|c| c.target.contains("branch.feature/cfg")));

        let ref_live = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_drift.entry_id,
                revalidation_token: pv_drift.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p105-undo".to_string(),
                expected_state_version: ref_live.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo delete branch overwriting rogue config");
        assert!(undone.overwrote_external_changes);
        let _ = deleted;

        assert_eq!(
            h.run_git(&repo_dir, &["rev-parse", "refs/heads/feature/cfg"]),
            cfg_oid
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.feature/cfg.remote"]
            ),
            "origin"
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get-all", "branch.feature/cfg.merge"]
            ),
            "refs/heads/first\nrefs/heads/second"
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.feature/cfg.pushRemote"]
            ),
            "fork-origin"
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.feature/cfg.description"]
            ),
            "rich multi-key config"
        );
    });
}

#[test]
fn undo_p1_06_p1_07_drop_stash_restores_exact_order_and_blocks_external_mutation() {
    let h = IsolatedUndoHarness::new("turret-undo-p106");
    let repo_dir = h.init_seeded_repo("repo-p106");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let mut cur_sv = snap0.state_version;
        let mut cur_iv = snap0.index_version;
        let mut created_oids = Vec::new();
        for idx in 0..3 {
            fs::write(repo_dir.join("README.md"), format!("stash-body-{idx}\n"))
                .expect("edit README");
            let r = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let saved = repo_stash_save_in_state(
                &h.state,
                StashSaveRequest {
                    repo_id: snap0.repo_id.clone(),
                    message: Some(format!("S{idx}")),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-p106-save-{idx}"),
                    expected_state_version: r.state_version,
                    expected_index_version: r.index_version,
                },
            )
            .await
            .expect("save stash");
            created_oids.push(saved.created_stash_oid.expect("oid"));
            cur_sv = saved.snapshot.state_version;
            cur_iv = saved.snapshot.index_version;
        }
        // 栈顺序自顶向下为 [S2, S1, S0]
        let expected_order = vec![
            created_oids[2].clone(),
            created_oids[1].clone(),
            created_oids[0].clone(),
        ];

        // 1. 删除中间项 stash@{1} (S1) -> 撤销必须严格还原 [S2, S1, S0]，绝不放到顶部
        let dropped = repo_stash_drop_in_state(
            &h.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: created_oids[1].clone(),
                operation_id: "op-p106-drop-mid".to_string(),
                expected_state_version: cur_sv,
                expected_index_version: cur_iv,
            },
        )
        .await
        .expect("drop middle stash");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview mid drop");
        assert!(!pv.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p106-undo-mid".to_string(),
                expected_state_version: dropped.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo middle stash drop");

        let list = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list");
        let actual_order: Vec<String> = list.stashes.iter().map(|s| s.stash_oid.clone()).collect();
        assert_eq!(
            actual_order, expected_order,
            "P1-06: dropped stash@{{1}} must be restored to exact original position"
        );

        // 2. 再次删除 S1 后由外部向 refs/stash 压入新条目 -> 必须硬阻断，绝不静默错序
        let dropped2 = repo_stash_drop_in_state(
            &h.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: created_oids[1].clone(),
                operation_id: "op-p106-drop-mid-2".to_string(),
                expected_state_version: undone.snapshot.state_version,
                expected_index_version: undone.snapshot.index_version,
            },
        )
        .await
        .expect("drop mid 2");
        fs::write(repo_dir.join("README.md"), "external stash push\n").expect("edit");
        h.run_git(&repo_dir, &["stash", "push", "-m", "ExternalS3"]);

        let pv_ext = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview external stash change");
        assert!(pv_ext
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::StashChanged));
        let ref_after_ext = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let block = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_ext.entry_id,
                revalidation_token: pv_ext.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p106-block-ext".to_string(),
                expected_state_version: ref_after_ext.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P1-06: external stash stack mutation must hard-block out-of-order restore");
        assert_eq!(block.code, AppErrorCode::RepoConflict);
        let _ = dropped2;
    });
}

#[test]
fn undo_p1_08_file_directory_type_transition_in_merge_and_reset_hard() {
    let h = IsolatedUndoHarness::new("turret-undo-p108");
    let repo_dir = h.init_seeded_repo("repo-p108");
    fs::create_dir_all(repo_dir.join("node")).expect("mkdir node");
    fs::write(repo_dir.join("node").join("inner.txt"), "inside dir\n").expect("write inner");
    h.run_git(&repo_dir, &["add", "node/inner.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: node is dir"]);
    let dir_commit_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    h.run_git(&repo_dir, &["checkout", "-b", "feature/file-node"]);
    h.run_git(&repo_dir, &["rm", "-r", "node"]);
    fs::write(repo_dir.join("node"), "node is now regular file\n").expect("write node file");
    h.run_git(&repo_dir, &["add", "node"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: node is file"]);
    let file_commit_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 1. Merge 把目录 node/inner.txt 变成普通文件 node -> 撤销 Merge 必须干净恢复 node/inner.txt
        let merged = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "feature/file-node".to_string(),
                no_fast_forward: false,
                operation_id: "op-p108-merge".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("merge dir->file");
        assert!(repo_dir.join("node").is_file());

        let pv_m = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview dir->file merge undo");
        assert!(!pv_m.has_external_changes);
        let u_m = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_m.entry_id,
                revalidation_token: pv_m.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p108-undo-merge".to_string(),
                expected_state_version: merged.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo dir->file merge");
        assert_eq!(
            fs::read_to_string(repo_dir.join("node").join("inner.txt")).expect("inner restored"),
            "inside dir\n"
        );

        // 2. 反向：在 file_commit_oid 上 Hard Reset 到 dir_commit_oid -> 撤销 Hard Reset 恢复文件 node
        let sw = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "feature/file-node".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-p108-co".to_string(),
                expected_state_version: u_m.snapshot.state_version,
            },
        )
        .await
        .expect("checkout file-node");
        let reset = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: dir_commit_oid,
                mode: ResetMode::Hard,
                expected_head_oid: file_commit_oid.clone(),
                operation_id: "op-p108-reset-hard".to_string(),
                expected_state_version: sw.snapshot.state_version,
                expected_index_version: sw.snapshot.index_version,
            },
        )
        .await
        .expect("hard reset file->dir");
        assert!(repo_dir.join("node").is_dir());

        let pv_r = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview hard reset file->dir undo");
        assert!(!pv_r.has_external_changes);
        let u_r = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_r.entry_id,
                revalidation_token: pv_r.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p108-undo-reset".to_string(),
                expected_state_version: reset.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo hard reset file->dir");
        assert_eq!(
            u_r.snapshot.head_oid.as_deref(),
            Some(file_commit_oid.as_str())
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("node")).expect("file node restored"),
            "node is now regular file\n"
        );
    });
}

#[test]
fn undo_p1_09_hard_reset_protects_dirty_submodule_gitlink() {
    let h = IsolatedUndoHarness::new("turret-undo-p109");
    let sub_origin = h.init_seeded_repo("sub-origin");
    let repo_dir = h.init_seeded_repo("repo-p109");
    h.run_git(
        &repo_dir,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_origin.to_string_lossy(),
            "submod",
        ],
    );
    h.run_git(&repo_dir, &["commit", "-m", "feat: add submodule"]);
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    fs::write(repo_dir.join("parent.txt"), "parent v2\n").expect("write parent");
    h.run_git(&repo_dir, &["add", "parent.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: parent v2"]);
    let c2_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    // 同时让子模块变脏 + 修改父仓普通文件
    fs::write(
        repo_dir.join("submod").join("README.md"),
        "dirty inside submodule\n",
    )
    .expect("dirty submod");
    fs::write(repo_dir.join("parent.txt"), "precious dirty parent\n").expect("dirty parent");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let hard = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-p109-hard".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("hard reset with dirty submodule");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview hard reset with submodule");
        assert!(!pv.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p109-undo".to_string(),
                expected_state_version: hard.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo hard reset must succeed without choking on submodule .git");
        assert_eq!(undone.snapshot.head_oid.as_deref(), Some(c2_oid.as_str()));
        assert_eq!(
            fs::read_to_string(repo_dir.join("parent.txt")).expect("parent restored"),
            "precious dirty parent\n"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("submod").join("README.md"))
                .expect("submodule dirty content untouched"),
            "dirty inside submodule\n"
        );
    });
}

#[test]
fn undo_p1_10_file_discard_restores_symlink_and_empty_subdirs() {
    let h = IsolatedUndoHarness::new("turret-undo-p110");
    let repo_dir = h.init_seeded_repo("repo-p110");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 1. 仓内符号链接 + 包含空子目录的未跟踪目录
        let sym_path = repo_dir.join("readme_link");
        turret_lib::platform::create_symlink_entry(Path::new("README.md"), &sym_path, false)
            .expect("create symlink");
        let dir_root = repo_dir.join("tree_with_empty");
        fs::create_dir_all(dir_root.join("empty_level1").join("empty_level2"))
            .expect("mkdir empty subdirs");
        fs::write(dir_root.join("leaf.txt"), "leaf payload\n").expect("write leaf");

        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["readme_link".to_string(), "tree_with_empty".to_string()],
            },
        )
        .await
        .expect("prep");
        let disc = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["readme_link".to_string(), "tree_with_empty".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p110-disc".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard symlink and dir");
        assert!(
            !disc.partial_failure,
            "discard partial failure: {:?}",
            disc.error_message
        );
        assert!(fs::symlink_metadata(&sym_path).is_err());
        assert!(!dir_root.exists());

        let undo_state = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state");
        assert!(
            undo_state.can_undo,
            "P1-10 undo record skipped: {:?}",
            undo_state.last_skipped_reason
        );

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(!pv.has_external_changes);

        let _undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p110-undo".to_string(),
                expected_state_version: disc.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo symlink and empty subdirs");

        assert!(
            fs::symlink_metadata(&sym_path)
                .expect("symlink restored")
                .file_type()
                .is_symlink(),
            "P1-10: symlink must be restored as symlink"
        );
        assert_eq!(
            fs::read_link(&sym_path).expect("read link target"),
            Path::new("README.md")
        );
        assert!(
            dir_root.join("empty_level1").join("empty_level2").is_dir(),
            "P1-10: empty subdirectories must be restored"
        );
        assert_eq!(
            fs::read_to_string(dir_root.join("leaf.txt")).expect("read leaf"),
            "leaf payload\n"
        );
    });
}

#[test]
fn undo_p1_12_local_undo_disables_hooks_on_checkout() {
    let h = IsolatedUndoHarness::new("turret-undo-p112-hooks");
    let repo_dir = h.init_seeded_repo("repo-p112-hooks");
    h.run_git(&repo_dir, &["branch", "other"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");
        let sw = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "other".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-p112-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("checkout other");

        // 安装危险的 post-checkout Hook：若撤销期间触发就会写标记文件并退出 1
        let hooks_dir = repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
        let marker = repo_dir.join(".git").join("p112-hook-triggered");
        let hook_path = hooks_dir.join("post-checkout");
        fs::write(
            &hook_path,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        )
        .expect("write hook");
        turret_lib::platform::set_executable_permissions(&hook_path).expect("chmod +x");
        h.run_git(&repo_dir, &["config", "--unset", "core.hooksPath"]);

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p112-undo".to_string(),
                expected_state_version: sw.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("P1-12: local undo must bypass configured hooks");
        assert_eq!(undone.snapshot.head_branch.as_deref(), Some("main"));
        assert!(
            !marker.exists(),
            "P1-12: post-checkout hook must NEVER run during local undo"
        );
    });
}

#[test]
fn undo_p1_13_checkout_from_unborn_restores_unborn_and_cleans_created_files() {
    let h = IsolatedUndoHarness::new("turret-undo-p113");
    let repo_dir = h.init_seeded_repo("repo-p113");
    // 已有分支 other 含 other_only.txt
    h.run_git(&repo_dir, &["checkout", "-b", "other"]);
    fs::write(repo_dir.join("other_only.txt"), "from other\n").expect("write other_only");
    h.run_git(&repo_dir, &["add", "other_only.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: other branch"]);

    // 切到一个全新的 Unborn 分支 fresh，清空暂存区与跟踪文件，但保留未跟踪文件 keep_unborn.txt
    h.run_git(&repo_dir, &["checkout", "--orphan", "fresh"]);
    h.run_git(&repo_dir, &["rm", "-rf", "."]);
    fs::write(repo_dir.join("keep_unborn.txt"), "must survive\n").expect("write keep_unborn");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open unborn fresh");
        assert_eq!(snap0.head_kind, HeadKind::Unborn);
        assert_eq!(snap0.head_branch.as_deref(), Some("fresh"));

        let sw = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "other".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-p113-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("checkout other from unborn");
        assert!(repo_dir.join("other_only.txt").exists());
        assert!(repo_dir.join("README.md").exists());

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview unborn undo");
        assert!(!pv.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p113-undo".to_string(),
                expected_state_version: sw.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo checkout back to unborn");
        assert_eq!(undone.snapshot.head_kind, HeadKind::Unborn);
        assert_eq!(undone.snapshot.head_branch.as_deref(), Some("fresh"));
        assert!(
            !repo_dir.join("other_only.txt").exists() && !repo_dir.join("README.md").exists(),
            "P1-13: files created by checkout from unborn must be cleanly removed"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("keep_unborn.txt")).expect("keep_unborn intact"),
            "must survive\n"
        );
    });
}

#[test]
fn undo_p1_14_overwrote_external_changes_reflects_actual_overwrite_fact() {
    let h = IsolatedUndoHarness::new("turret-undo-p114");
    let repo_dir = h.init_seeded_repo("repo-p114");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        fs::write(repo_dir.join("README.md"), "discarded edit\n").expect("edit README");
        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
            },
        )
        .await
        .expect("prep");
        let _disc = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p114-disc".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard");

        // 仅在外部修改 Index（暂存无关文件），目标工作区文件 README.md 本身未动
        fs::write(repo_dir.join("index_only.txt"), "staged externally\n").expect("write idx");
        h.run_git(&repo_dir, &["add", "index_only.txt"]);

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview with index-only external change");
        assert!(pv.has_external_changes);
        assert!(pv
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::IndexModified));

        let ref_live = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh live");
        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p114-undo".to_string(),
                expected_state_version: ref_live.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("confirmed undo succeeds");
        assert!(
            !undone.overwrote_external_changes,
            "P1-14: Index was NOT overwritten when restoring untouched README.md, so overwroteExternalChanges must be false"
        );
        assert_eq!(
            h.run_git(&repo_dir, &["diff", "--cached", "--name-only"]),
            "index_only.txt"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("README.md")).expect("README restored"),
            "discarded edit\n"
        );
    });
}

#[test]
fn undo_p2_02_early_errors_include_operation_id_and_versions() {
    let h = IsolatedUndoHarness::new("turret-undo-p202");
    let repo_dir = h.init_seeded_repo("repo-p202");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let token = format!("{UNDO_REVALIDATION_TOKEN_PREFIX}{}", "a".repeat(64));
        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: "undo-missing-top".to_string(),
                revalidation_token: token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p202-empty-check".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("empty stack execute must error");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err.operation_id.as_deref(),
            Some("op-p202-empty-check"),
            "P2-02: early empty-stack error must carry operationId"
        );
        assert_eq!(err.latest_state_version, Some(snap0.state_version));
        assert_eq!(err.latest_index_version, Some(snap0.index_version));
    });
}
