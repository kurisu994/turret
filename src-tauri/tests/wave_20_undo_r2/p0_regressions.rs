//! M2 Wave 1A 第 2 轮收敛回归测试：P0-01 ~ P0-06、P0-08、P0-10（注：P0-07 / P0-09 / P0-11 位于 `undo_stack::tests` 单元测试）

use std::io::Write;

use super::*;

#[test]
fn undo_p0_01_checkout_preserves_unstaged_edits_and_invalidates_stale_token() {
    let h = IsolatedUndoHarness::new("turret-undo-p001");
    let repo_dir = h.init_seeded_repo("repo-p001");
    fs::write(repo_dir.join("shared.txt"), "shared-base\n").expect("write shared.txt");
    fs::write(repo_dir.join("branch_only.txt"), "main-ver\n").expect("write branch_only.txt");
    h.run_git(&repo_dir, &["add", "shared.txt", "branch_only.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: base files"]);

    h.run_git(&repo_dir, &["checkout", "-b", "feature/p001"]);
    fs::write(repo_dir.join("branch_only.txt"), "feature-ver\n").expect("edit branch_only");
    h.run_git(&repo_dir, &["add", "branch_only.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: feature change"]);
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

        // 切分支前对共享未受分支差异影响的文件做未暂存本地编辑 A
        fs::write(repo_dir.join("shared.txt"), "precious-local-edit-A\n")
            .expect("unstaged edit A");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");

        let sw = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "feature/p001".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-p001-co".to_string(),
                expected_state_version: ref1.state_version,
            },
        )
        .await
        .expect("checkout feature/p001 preserving shared.txt");
        assert_eq!(
            fs::read_to_string(repo_dir.join("shared.txt")).expect("read shared after co"),
            "precious-local-edit-A\n"
        );

        // 1. 干净预览 -> 对本就处于 M 状态的 shared.txt 再次外部改写 -> 旧令牌必须失效！
        let pv_clean = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview clean checkout");
        assert!(!pv_clean.has_external_changes);

        fs::write(repo_dir.join("shared.txt"), "edited-after-preview-A2\n")
            .expect("edit M file after preview");
        let stale_err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_clean.entry_id.clone(),
                revalidation_token: pv_clean.revalidation_token.clone(),
                allow_overwrite_external_changes: true,
                operation_id: "op-p001-stale".to_string(),
                expected_state_version: sw.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P0-01: editing already-M file after preview must invalidate token");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);

        // 2. 新预览检出 shared.txt 二改，且新建无关未跟踪文件 B；确认撤销后既切回 main 又完整保留 A2 与 B！
        fs::write(repo_dir.join("unrelated_b.txt"), "keep-unrelated-B\n")
            .expect("create unrelated B");
        let pv_ext = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: Some(pv_clean.entry_id.clone()),
            },
        )
        .await
        .expect("preview ext");
        assert!(pv_ext.has_external_changes);
        assert!(pv_ext.external_changes.iter().any(|c| {
            c.kind == UndoExternalChangeKind::WorktreeFileModified && c.target == "shared.txt"
        }));

        let ref2 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh 2");
        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_ext.entry_id,
                revalidation_token: pv_ext.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p001-undo".to_string(),
                expected_state_version: ref2.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo checkout preserving A2 and B");
        assert_eq!(undone.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(
            fs::read_to_string(repo_dir.join("branch_only.txt")).expect("branch_only restored"),
            "main-ver\n"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("shared.txt")).expect("A2 must be preserved"),
            "edited-after-preview-A2\n"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("unrelated_b.txt")).expect("B must be preserved"),
            "keep-unrelated-B\n"
        );
    });
}

#[test]
fn undo_p0_02_fast_forward_merge_preserves_preexisting_worktree_content() {
    let h = IsolatedUndoHarness::new("turret-undo-p002");
    let repo_dir = h.init_seeded_repo("repo-p002");
    fs::write(repo_dir.join("f.txt"), "v1\n").expect("write f v1");
    h.run_git(&repo_dir, &["add", "f.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: f v1"]);
    let main_base_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
    fs::write(repo_dir.join("f.txt"), "v2\n").expect("write f v2");
    fs::write(repo_dir.join("topic_only.txt"), "from topic\n").expect("write topic_only");
    h.run_git(&repo_dir, &["add", "f.txt", "topic_only.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: topic v2"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 构造 Git rule-19 场景：Index 暂存与 topic 一致的 v2，同时工作区已有本地未暂存修改 v3
    fs::write(repo_dir.join("f.txt"), "v2\n").expect("stage v2");
    h.run_git(&repo_dir, &["add", "f.txt"]);
    fs::write(repo_dir.join("f.txt"), "v3-precious-pre-merge-worktree\n")
        .expect("write local v3");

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

        let merged = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "topic".to_string(),
                no_fast_forward: false,
                operation_id: "op-p002-ff".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("fast-forward merge succeeds with rule-19");
        assert!(repo_dir.join("topic_only.txt").exists());
        assert_eq!(
            fs::read_to_string(repo_dir.join("f.txt")).expect("f after ff"),
            "v3-precious-pre-merge-worktree\n"
        );

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview ff undo");
        assert!(!pv.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p002-undo".to_string(),
                expected_state_version: merged.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo ff merge");
        assert_eq!(
            undone.snapshot.head_oid.as_deref(),
            Some(main_base_oid.as_str())
        );
        assert!(!repo_dir.join("topic_only.txt").exists());
        assert_eq!(
            fs::read_to_string(repo_dir.join("f.txt")).expect("f must keep v3"),
            "v3-precious-pre-merge-worktree\n",
            "P0-02: fast-forward merge undo must preserve pre-existing worktree content"
        );
        // 且原暂存区的 v2 也被准确还原
        let staged_f = h.run_git(&repo_dir, &["show", ":f.txt"]);
        assert_eq!(staged_f, "v2");
    });
}

#[test]
fn undo_p0_03_index_restore_failure_preserves_real_index_and_head_atomically() {
    let h = IsolatedUndoHarness::new("turret-undo-p003");
    let repo_dir = h.init_seeded_repo("repo-p003");
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    fs::write(repo_dir.join("c2.txt"), "commit2\n").expect("write c2");
    h.run_git(&repo_dir, &["add", "c2.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: c2"]);
    let c2_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    // 写前在 Index 中暂存一个未提交的 loose blob 文件（不提交进任何 commit），便于后续制造真实的临时索引重建失败
    fs::write(repo_dir.join("ephemeral_blob.txt"), "ephemeral loose payload\n")
        .expect("write ephemeral_blob");
    h.run_git(&repo_dir, &["add", "ephemeral_blob.txt"]);
    let ephemeral_blob_oid = h.run_git(&repo_dir, &["rev-parse", ":ephemeral_blob.txt"]);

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
                operation_id: "op-p003-reset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("reset mixed");
        assert_eq!(mixed.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));

        // 删除未提交的 loose blob 对象使临时索引重建（update-index --index-info）必然失败，
        // 同时在真实暂存区暂存新文件以便验证真实 .git/index 丝毫未损（R2-11 已改为隔离工作区无损重建 ITA，故此处以真实缺失对象触发构建失败）
        let loose_obj_path = repo_dir
            .join(".git")
            .join("objects")
            .join(&ephemeral_blob_oid[..2])
            .join(&ephemeral_blob_oid[2..]);
        let mut perms = fs::metadata(&loose_obj_path)
            .expect("stat loose blob")
            .permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(&loose_obj_path, perms);
        fs::remove_file(&loose_obj_path).expect("remove loose blob object");
        fs::write(repo_dir.join("keep_staged.txt"), "do not wipe index\n")
            .expect("write keep_staged");
        h.run_git(&repo_dir, &["add", "keep_staged.txt"]);
        let real_index_before =
            fs::read(repo_dir.join(".git").join("index")).expect("read real index before");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        let ref_before = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");

        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p003-undo-fail".to_string(),
                expected_state_version: ref_before.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P0-03: missing loose blob object must abort temp index build");
        assert_eq!(err.code, AppErrorCode::StaleState);

        let real_index_after =
            fs::read(repo_dir.join(".git").join("index")).expect("read real index after");
        assert_eq!(
            real_index_after, real_index_before,
            "P0-03: real .git/index must remain byte-for-byte intact when temp index build fails"
        );
        assert_eq!(h.run_git(&repo_dir, &["rev-parse", "HEAD"]), c1_oid);
        assert_eq!(
            h.run_git(&repo_dir, &["diff", "--cached", "--name-only"]),
            "keep_staged.txt"
        );
    });
}

#[test]
fn undo_p0_04_independent_ref_revalidation_and_linked_worktree_hard_block() {
    let h = IsolatedUndoHarness::new("turret-undo-p004");
    let repo_dir = h.init_seeded_repo("repo-p004");
    h.run_git(&repo_dir, &["branch", "topic"]);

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

        // 在 main 分支提交一次
        fs::write(repo_dir.join("m1.txt"), "main commit\n").expect("write m1");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["m1.txt".to_string()],
                operation_id: "op-p004-stage".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stage");
        let committed = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: commit on main".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p004-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit");
        let _ = committed;

        // 切走主工作树到 topic，再在独立 linked worktree 检出并推进 main
        h.run_git(&repo_dir, &["checkout", "topic"]);
        let linked_wt = h.root_path().join("linked-main-wt");
        h.run_git(
            &repo_dir,
            &["worktree", "add", &linked_wt.to_string_lossy(), "main"],
        );
        fs::write(linked_wt.join("wt_commit.txt"), "linked advance\n").expect("write wt");
        h.run_git(&linked_wt, &["add", "wt_commit.txt"]);
        h.run_git(&linked_wt, &["commit", "-m", "feat: advance in linked wt"]);
        let linked_main_oid = h.run_git(&linked_wt, &["rev-parse", "HEAD"]);

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview with linked worktree occupation");
        assert!(pv.has_external_changes);
        assert!(pv
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::BranchRefMoved && c.target == "refs/heads/main"));

        let ref_live = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh live");
        let blocked = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p004-blocked".to_string(),
                expected_state_version: ref_live.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P0-04: branch occupied by another linked worktree must be hard-blocked");
        assert_eq!(blocked.code, AppErrorCode::RepoConflict);
        assert_eq!(
            h.run_git(&linked_wt, &["rev-parse", "refs/heads/main"]),
            linked_main_oid,
            "linked worktree branch must remain untouched"
        );
    });
}

#[test]
fn undo_p0_05_worktree_restore_rejects_ancestor_symlink_escape() {
    let h = IsolatedUndoHarness::new("turret-undo-p005");
    let repo_dir = h.init_seeded_repo("repo-p005");
    fs::create_dir_all(repo_dir.join("sub")).expect("mkdir sub");
    fs::write(repo_dir.join("sub").join("victim.txt"), "base\n").expect("write victim");
    h.run_git(&repo_dir, &["add", "sub/victim.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: add sub/victim"]);

    let outside_dir = h.root_path().join("outside-escape-target");
    fs::create_dir_all(&outside_dir).expect("mkdir outside");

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

        fs::write(repo_dir.join("sub").join("victim.txt"), "modified\n").expect("edit victim");
        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["sub/victim.txt".to_string()],
            },
        )
        .await
        .expect("prep");
        let _disc = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["sub/victim.txt".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p005-discard".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard");

        // 在撤销前将祖先目录 sub 替换为指向仓库外部的符号链接
        fs::remove_dir_all(repo_dir.join("sub")).expect("remove sub");
        turret_lib::platform::create_symlink_entry(&outside_dir, &repo_dir.join("sub"), true)
            .expect("create ancestor symlink to outside dir");

        let pv_err = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect_err("P0-05: ancestor symlink escape must be rejected during preview");
        assert_eq!(pv_err.code, AppErrorCode::InvalidInput);
        assert!(
            !outside_dir.join("victim.txt").exists(),
            "outside directory must never be written"
        );
    });
}

#[test]
fn undo_p0_06_file_restore_never_deletes_replacement_directory() {
    let h = IsolatedUndoHarness::new("turret-undo-p006");
    let repo_dir = h.init_seeded_repo("repo-p006");
    fs::write(repo_dir.join("target_file"), "original tracked\n").expect("write target_file");
    h.run_git(&repo_dir, &["add", "target_file"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: add target_file"]);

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

        fs::write(repo_dir.join("target_file"), "edited before discard\n").expect("edit");
        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["target_file".to_string()],
            },
        )
        .await
        .expect("prep");
        let _disc = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["target_file".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p006-disc".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard");

        // 丢弃后用户在原文件位置新建同名目录及内部文件
        fs::remove_file(repo_dir.join("target_file")).expect("remove file");
        fs::create_dir_all(repo_dir.join("target_file")).expect("mkdir target_file");
        fs::write(
            repo_dir.join("target_file").join("precious.txt"),
            "never delete this directory\n",
        )
        .expect("write precious");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview with dir conflict");
        assert!(pv.has_external_changes);

        let ref_live = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh live");
        let exec_err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p006-exec".to_string(),
                expected_state_version: ref_live.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P0-06: file restore must refuse to delete replacement directory");
        assert_eq!(exec_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read_to_string(repo_dir.join("target_file").join("precious.txt"))
                .expect("precious must remain intact"),
            "never delete this directory\n"
        );
    });
}

#[test]
fn undo_p0_08_post_commit_hook_extra_commit_is_detected_and_blocked() {
    let h = IsolatedUndoHarness::new("turret-undo-p008");
    let repo_dir = h.init_seeded_repo("repo-p008");
    let hooks_dir = repo_dir.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
    let post_commit = hooks_dir.join("post-commit");
    fs::write(
        &post_commit,
        "#!/bin/sh\nset -e\nif [ -f .git/p008-hook-ran ]; then exit 0; fi\ntouch .git/p008-hook-ran\nGIT_AUTHOR_NAME='Hook' GIT_AUTHOR_EMAIL='hook@local' GIT_COMMITTER_NAME='Hook' GIT_COMMITTER_EMAIL='hook@local' git commit --allow-empty -m 'hook extra commit B' >/dev/null 2>&1\n",
    )
    .expect("write post-commit hook");
    turret_lib::platform::set_executable_permissions(&post_commit).expect("chmod +x post-commit");
    // 解除 init_empty_repo 的 empty_hooks 覆盖以启用仓库原生 .git/hooks
    h.run_git(&repo_dir, &["config", "--unset", "core.hooksPath"]);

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

        fs::write(repo_dir.join("commit_a.txt"), "payload A\n").expect("write A");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["commit_a.txt".to_string()],
                operation_id: "op-p008-stage".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stage");

        let committed = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: commit A".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p008-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit A with post-commit hook creating B");
        let head_b = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
        assert_eq!(committed.head_oid.as_deref(), Some(head_b.as_str()));
        let msg_b = h.run_git(&repo_dir, &["log", "-1", "--pretty=%s"]);
        assert_eq!(msg_b, "hook extra commit B");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview after post-commit hook");
        assert!(
            pv.has_external_changes,
            "P0-08: extra commit from post-commit hook must be flagged as drift"
        );

        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-p008-undo-blocked".to_string(),
                expected_state_version: committed.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("P0-08: undo must refuse to silently roll back hook commit B + A");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
        assert_eq!(h.run_git(&repo_dir, &["rev-parse", "HEAD"]), head_b);
    });
}

#[test]
fn undo_p0_10_permissions_change_detection_and_exact_mode_restore() {
    let h = IsolatedUndoHarness::new("turret-undo-p010");
    let repo_dir = h.init_seeded_repo("repo-p010");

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

        // 1. 使用跨平台 create_private_file_new 创建 0600 私有未跟踪文件 -> File Discard -> Undo 必须精确恢复原权限位而非放宽为 0644
        let secret_path = repo_dir.join("secret.key");
        {
            let mut f = turret_lib::platform::create_private_file_new(&secret_path)
                .expect("create private 0600 file");
            f.write_all(b"top-secret\n").expect("write secret");
        }
        let orig_mode = turret_lib::platform::permissions_mode_fingerprint(
            &fs::metadata(&secret_path).expect("meta").permissions(),
        );

        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["secret.key".to_string()],
            },
        )
        .await
        .expect("prep");
        let disc = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["secret.key".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p010-disc-secret".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard secret");
        assert!(!secret_path.exists());

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview secret undo");
        let u1 = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-p010-undo-secret".to_string(),
                expected_state_version: disc.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo secret");
        let restored_mode = turret_lib::platform::permissions_mode_fingerprint(
            &fs::metadata(&secret_path).expect("meta restored").permissions(),
        );
        assert_eq!(
            restored_mode, orig_mode,
            "P0-10: undo must preserve exact 0600 permissions without widening to 0644"
        );
        assert_eq!(
            fs::read_to_string(&secret_path).expect("read secret"),
            "top-secret\n"
        );

        // 2. 已跟踪文件 Discard 后若外部修改权限位，预览必须检出权限二改（WorktreeFileModified）
        fs::write(repo_dir.join("README.md"), "mod before perm test\n").expect("edit README");
        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh 2");
        let prep2 = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
            },
        )
        .await
        .expect("prep2");
        let _disc2 = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                expected_targets: prep2.expected_targets,
                operation_id: "op-p010-disc-readme".to_string(),
                expected_state_version: prep2.state_version,
                expected_index_version: prep2.index_version,
            },
        )
        .await
        .expect("discard README");

        // 2. R2-23：跨平台（含 Windows）使用标准库 `Permissions::set_readonly(true)` 制造确定可观测的权限位差异，
        // 先断言平台权限指纹确实发生变化，再验证撤销预览检出权限二改（WorktreeFileModified），最后恢复可写以便清理临时目录
        let readme_path = repo_dir.join("README.md");
        let orig_readme_perms = fs::metadata(&readme_path)
            .expect("read README perms before drift")
            .permissions();
        let before_mode = turret_lib::platform::permissions_mode_fingerprint(&orig_readme_perms);
        let mut drifted_perms = orig_readme_perms.clone();
        drifted_perms.set_readonly(true);
        fs::set_permissions(&readme_path, drifted_perms).expect("set README readonly externally");
        let after_perms = fs::metadata(&readme_path)
            .expect("read README perms after drift")
            .permissions();
        let after_mode = turret_lib::platform::permissions_mode_fingerprint(&after_perms);
        assert_ne!(
            before_mode, after_mode,
            "R2-23: cross-platform readonly toggle must produce an observable permissions_mode_fingerprint change"
        );

        let pv2 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview perm drift");
        // 及时恢复可写权限，防止后续临时目录清理在 Windows 上因只读位失败
        fs::set_permissions(&readme_path, orig_readme_perms).expect("restore README writable");
        assert!(
            pv2.has_external_changes,
            "P0-10 / R2-23: external permission change must be detected"
        );
        assert!(pv2.can_execute);
        assert!(pv2.requires_overwrite_confirmation);
        assert!(pv2.external_changes.iter().any(|c| {
            c.kind == UndoExternalChangeKind::WorktreeFileModified && c.target == "README.md"
        }));
        let _ = u1;
    });
}
