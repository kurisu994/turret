//! M2 Wave 1A 第 3 轮收敛端到端回归测试（覆盖 R2-05, R2-09, R2-10, R2-11, R2-12, R2-15, R2-16, R2-17, R2-18, R2-20, R2-21, R2-25, R2-26）

use super::*;
use turret_lib::commands::repo_close_in_state;
use turret_lib::ipc::UNDO_REVALIDATION_TOKEN_PREFIX;

#[test]
fn undo_r2_05_hard_reset_file_dir_conversion_preserves_extra_private_file_and_ancestor_blocker() {
    let h = IsolatedUndoHarness::new("turret-r205-file-dir");
    let repo_dir = h.init_seeded_repo("repo");

    // 提交 1：已有 `node/inner`（目录）且无 `d/f`
    fs::create_dir_all(repo_dir.join("node")).expect("mkdir node");
    fs::write(repo_dir.join("node").join("inner"), "inner-v1\n").expect("write inner");
    h.run_git(&repo_dir, &["add", "node/inner"]);
    h.run_git(&repo_dir, &["commit", "-m", "c1: node dir"]);
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    // 提交 2：删除 `node/inner`，改为普通文件 `node`，并新增 `d/f`
    h.run_git(&repo_dir, &["rm", "node/inner"]);
    let _ = fs::remove_dir(repo_dir.join("node"));
    fs::write(repo_dir.join("node"), "file-node-v2\n").expect("write file node");
    fs::create_dir_all(repo_dir.join("d")).expect("mkdir d");
    fs::write(repo_dir.join("d").join("f"), "nested-df-v2\n").expect("write d/f");
    h.run_git(&repo_dir, &["add", "node", "d/f"]);
    h.run_git(&repo_dir, &["commit", "-m", "c2: node file + d/f"]);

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

        // 执行 Hard Reset 到 c1：磁盘变为 `node/inner`，且 `d/f` 消失
        let _reset_resp = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Hard,
                expected_head_oid: snap0.head_oid.clone().expect("head oid"),
                operation_id: "op-r205-reset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("hard reset to c1");

        // 场景 A：用户在 `node/` 内新建范围外文件 `node/private` -> 预览必须硬阻断且绝不删 `node/private`！
        fs::write(repo_dir.join("node").join("private"), "keep-me-private\n")
            .expect("write node/private");
        let ref_a = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh snapshot after writing node/private");
        let pv_a = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview with node/private");
        assert!(
            !pv_a.can_execute && pv_a.blocking_reason.is_some(),
            "R2-05: node/private must hard-block undo, got {pv_a:?}"
        );
        assert!(
            !pv_a.requires_overwrite_confirmation,
            "R2-26: hard-blocked preview must not claim confirmable overwrite"
        );
        let err_a = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_a.entry_id,
                revalidation_token: pv_a.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r205-exec-a".to_string(),
                expected_state_version: ref_a.state_version,
                expected_index_version: Some(ref_a.index_version),
            },
        )
        .await
        .expect_err("R2-05: execute must reject even with allow_overwrite=true");
        assert_eq!(err_a.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read_to_string(repo_dir.join("node").join("private")).expect("read private"),
            "keep-me-private\n"
        );

        // 移除 `node/private`，改为场景 B：在原 `d/f` 的祖先位置新建普通文件 `d` -> 预览必须识别 `d` 并硬阻断！
        fs::remove_file(repo_dir.join("node").join("private")).expect("rm private");
        fs::write(repo_dir.join("d"), "user-regular-file-d\n").expect("write regular file d");
        let ref_b = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh snapshot after writing d");

        let pv_b = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview with ancestor blocker d");
        assert!(
            !pv_b.can_execute && pv_b.blocking_reason.is_some(),
            "R2-05: regular ancestor file d must hard-block restoring d/f, got {pv_b:?}"
        );
        assert!(
            pv_b.external_changes.iter().any(|c| {
                c.kind == UndoExternalChangeKind::WorktreeFileCreated && c.target == "d"
            }),
            "R2-05: ancestor blocker file d must be reported in external_changes"
        );
        let err_b = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_b.entry_id,
                revalidation_token: pv_b.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r205-exec-b".to_string(),
                expected_state_version: ref_b.state_version,
                expected_index_version: Some(ref_b.index_version),
            },
        )
        .await
        .expect_err("R2-05: execute must not delete user regular file d");
        assert_eq!(err_b.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read_to_string(repo_dir.join("d")).expect("read d"),
            "user-regular-file-d\n"
        );
    });
}

#[test]
fn undo_r2_09_post_commit_hook_modifying_index_only_is_detected_and_not_silently_discarded() {
    let h = IsolatedUndoHarness::new("turret-r209-hook-idx");
    let repo_dir = h.init_seeded_repo("repo");

    // 安装真实 post-commit Hook：不推进 HEAD，仅把版本 B 暂存进 Index 后再将工作区改写为版本 C
    let hooks_dir = repo_dir.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
    let post_commit = hooks_dir.join("post-commit");
    fs::write(
        &post_commit,
        "#!/bin/sh\nset -e\nprintf 'hook-staged-B\\n' > hook_gen.txt\ngit add hook_gen.txt\nprintf 'worktree-C\\n' > hook_gen.txt\n",
    )
    .expect("write post-commit");
    turret_lib::platform::set_executable_permissions(&post_commit).expect("chmod +x");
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

        fs::write(repo_dir.join("a.txt"), "commit-A\n").expect("write a.txt");
        let r1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                operation_id: "op-r209-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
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
                operation_id: "op-r209-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit A");

        // Hook 已经将 hook_gen.txt 的版本 B 写入 Index、版本 C 写入工作区，且 HEAD 未移动
        assert_eq!(
            h.run_git(&repo_dir, &["show", ":hook_gen.txt"]),
            "hook-staged-B"
        );

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview commit undo");
        assert!(
            pv.has_external_changes && pv.requires_overwrite_confirmation,
            "R2-09: post-commit hook index modification must be flagged as external change, got {pv:?}"
        );
        assert!(pv
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::IndexModified));

        // 未确认覆盖执行必须拒绝，绝不静默丢弃版本 B！
        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r209-undo-deny".to_string(),
                expected_state_version: committed.state_version,
                expected_index_version: Some(committed.index_version),
            },
        )
        .await
        .expect_err("R2-09: must refuse silent discard of hook-staged version B");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            h.run_git(&repo_dir, &["show", ":hook_gen.txt"]),
            "hook-staged-B"
        );
    });
}

#[test]
fn undo_r2_10_merge_post_merge_hook_extra_commit_and_added_file_edit_are_blocked() {
    let h = IsolatedUndoHarness::new("turret-r210-post-merge");
    let rt = build_rt();

    // 子场景 A：FF 合并后 post-merge Hook 追加额外提交 B -> 阻断记录入栈，不把 B 纳入撤销范围
    let repo_a = h.init_seeded_repo("repo-a");
    h.run_git(&repo_a, &["checkout", "-b", "feat"]);
    fs::write(repo_a.join("feat.txt"), "from-feat\n").expect("write feat");
    h.run_git(&repo_a, &["add", "feat.txt"]);
    h.run_git(&repo_a, &["commit", "-m", "feat A"]);
    h.run_git(&repo_a, &["checkout", "main"]);

    let hooks_a = repo_a.join(".git").join("hooks");
    fs::create_dir_all(&hooks_a).expect("mkdir hooks");
    let pm_a = hooks_a.join("post-merge");
    fs::write(
        &pm_a,
        "#!/bin/sh\nset -e\nGIT_AUTHOR_NAME='Hook' GIT_AUTHOR_EMAIL='hook@local' GIT_COMMITTER_NAME='Hook' GIT_COMMITTER_EMAIL='hook@local' git commit --allow-empty -m 'post-merge extra B' >/dev/null 2>&1\n",
    )
    .expect("write post-merge A");
    turret_lib::platform::set_executable_permissions(&pm_a).expect("chmod +x A");
    h.run_git(&repo_a, &["config", "--unset", "core.hooksPath"]);

    // 子场景 B：合并新增文件 added.txt 后 post-merge Hook 修改了 added.txt 内容 -> 阻断入栈以保护二改！
    let repo_b = h.init_seeded_repo("repo-b");
    h.run_git(&repo_b, &["checkout", "-b", "feat"]);
    fs::write(repo_b.join("added.txt"), "from-feat\n").expect("write added");
    h.run_git(&repo_b, &["add", "added.txt"]);
    h.run_git(&repo_b, &["commit", "-m", "add added.txt"]);
    h.run_git(&repo_b, &["checkout", "main"]);

    let hooks_b = repo_b.join(".git").join("hooks");
    fs::create_dir_all(&hooks_b).expect("mkdir hooks");
    let pm_b = hooks_b.join("post-merge");
    fs::write(
        &pm_b,
        "#!/bin/sh\nset -e\nprintf 'hook-rewrote-added\\n' > added.txt\n",
    )
    .expect("write post-merge B");
    turret_lib::platform::set_executable_permissions(&pm_b).expect("chmod +x B");
    h.run_git(&repo_b, &["config", "--unset", "core.hooksPath"]);

    rt.block_on(async {
        let sa = repo_open_in_state(&h.state, repo_a.to_string_lossy().into_owned(), None, None)
            .await
            .expect("open A");
        let _ = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: sa.repo_id.clone(),
                source_ref: "feat".to_string(),
                no_fast_forward: false,
                operation_id: "op-r210-merge-a".to_string(),
                expected_state_version: sa.state_version,
            },
        )
        .await
        .expect("merge A");
        let st_a = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: sa.repo_id.clone(),
            },
        )
        .await
        .expect("state A");
        assert!(
            !st_a.can_undo && st_a.last_skipped_reason.is_some(),
            "R2-10: post-merge extra commit must block undo record creation: {st_a:?}"
        );

        let sb = repo_open_in_state(&h.state, repo_b.to_string_lossy().into_owned(), None, None)
            .await
            .expect("open B");
        let _ = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: sb.repo_id.clone(),
                source_ref: "feat".to_string(),
                no_fast_forward: false,
                operation_id: "op-r210-merge-b".to_string(),
                expected_state_version: sb.state_version,
            },
        )
        .await
        .expect("merge B");
        let st_b = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: sb.repo_id.clone(),
            },
        )
        .await
        .expect("state B");
        assert!(
            !st_b.can_undo && st_b.last_skipped_reason.is_some(),
            "R2-10: post-merge modification to added file must block undo record creation: {st_b:?}"
        );
        assert_eq!(
            fs::read_to_string(repo_b.join("added.txt")).expect("read added.txt"),
            "hook-rewrote-added\n"
        );
    });
}

#[test]
fn undo_r2_11_hard_reset_restores_deleted_intent_to_add_file_cleanly() {
    let h = IsolatedUndoHarness::new("turret-r211-ita-hard");
    let repo_dir = h.init_seeded_repo("repo");
    fs::write(repo_dir.join("README.md"), "v2\n").expect("edit README");
    h.run_git(&repo_dir, &["add", "README.md"]);
    h.run_git(&repo_dir, &["commit", "-m", "c2"]);
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD~1"]);

    // 创建 ITA 文件（git add -N），Hard Reset 会删除该工作区文件并清掉 ITA 条目
    fs::write(repo_dir.join("ita_new.txt"), "precious-ita-content\n").expect("write ita");
    h.run_git(&repo_dir, &["add", "-N", "ita_new.txt"]);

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

        let reset = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Hard,
                expected_head_oid: snap0.head_oid.clone().expect("head oid"),
                operation_id: "op-r211-reset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("hard reset");
        assert!(
            !repo_dir.join("ita_new.txt").exists(),
            "hard reset removed ita_new.txt"
        );

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview hard reset undo");
        assert!(pv.can_execute && !pv.has_external_changes);

        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r211-undo".to_string(),
                expected_state_version: reset.snapshot.state_version,
                expected_index_version: Some(reset.snapshot.index_version),
            },
        )
        .await
        .expect("R2-11: undo hard reset must cleanly restore deleted ITA file & flag");

        assert_eq!(
            fs::read_to_string(repo_dir.join("ita_new.txt")).expect("read restored ita"),
            "precious-ita-content\n"
        );
        let ls_debug = h.run_git(&repo_dir, &["ls-files", "--stage", "--debug", "ita_new.txt"]);
        let flags_hex = ls_debug
            .split("flags:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("parse flags hex from ls-files --debug");
        let flags_val = u32::from_str_radix(flags_hex, 16).expect("parse hex flags");
        assert_ne!(
            flags_val & 0x2000_0000,
            0,
            "R2-11: restored index must retain CE_INTENT_TO_ADD (0x20000000), got: {ls_debug}"
        );
    });
}

#[test]
fn undo_r2_12_delete_branch_undo_fails_when_config_lock_blocks_remove_section() {
    let h = IsolatedUndoHarness::new("turret-r212-cfg-lock");
    let repo_dir = h.init_seeded_repo("repo");
    h.run_git(&repo_dir, &["branch", "ephemeral"]);
    let target_oid = h.run_git(&repo_dir, &["rev-parse", "refs/heads/ephemeral"]);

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

        let del = repo_branch_delete_in_state(
            &h.state,
            BranchDeleteRequest {
                repo_id: snap0.repo_id.clone(),
                name: "ephemeral".to_string(),
                force: false,
                expected_oid: Some(target_oid),
                operation_id: "op-r212-del".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("delete branch");

        // 删除后外部新增分支配置，并放置外部 .git/config.lock
        h.run_git(
            &repo_dir,
            &["config", "--local", "branch.ephemeral.description", "ext"],
        );
        let cfg_lock = repo_dir.join(".git").join("config.lock");
        fs::write(&cfg_lock, b"external-lock").expect("create config.lock");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(pv.has_external_changes && pv.can_execute);

        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id.clone(),
                revalidation_token: pv.revalidation_token.clone(),
                allow_overwrite_external_changes: true,
                operation_id: "op-r212-undo-lock".to_string(),
                expected_state_version: del.snapshot.state_version,
                expected_index_version: Some(del.snapshot.index_version),
            },
        )
        .await
        .expect_err("R2-12: config.lock must block undo instead of silently succeeding");
        assert_eq!(err.code, AppErrorCode::ExternalLock);
        assert!(cfg_lock.exists(), "must never delete external config.lock");

        // 撤销栈顶保留；移除外部锁后可正常撤销且外部配置被彻底清理
        fs::remove_file(&cfg_lock).expect("remove test config.lock");
        let snap_after = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r212-undo-ok".to_string(),
                expected_state_version: snap_after.state_version,
                expected_index_version: Some(snap_after.index_version),
            },
        )
        .await
        .expect("undo succeeds after config.lock removed");
        let cfg_list = h.run_git(&repo_dir, &["config", "--local", "--list"]);
        assert!(!cfg_list.contains("branch.ephemeral.description"));
    });
}

#[test]
fn undo_r2_15_local_undo_blocks_and_never_runs_external_smudge_filter() {
    let h = IsolatedUndoHarness::new("turret-r215-filter");
    let repo_dir = h.init_seeded_repo("repo");
    let marker = h.root_path().join("smudge_executed.marker");

    // 1. 构造带有受控 .gitattributes 的分支切换：filtered.dat 命中外部过滤器 filter=spy
    fs::write(repo_dir.join(".gitattributes"), "filtered.dat filter=spy\n")
        .expect("write gitattributes");
    fs::write(repo_dir.join("filtered.dat"), "v1-data\n").expect("write filtered v1");
    fs::write(repo_dir.join("plain.txt"), "plain-v1\n").expect("write plain v1");
    h.run_git(&repo_dir, &["add", ".gitattributes", "filtered.dat", "plain.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "c1"]);

    h.run_git(&repo_dir, &["checkout", "-b", "topic-filtered"]);
    fs::write(repo_dir.join("filtered.dat"), "v2-data\n").expect("write filtered v2");
    h.run_git(&repo_dir, &["add", "filtered.dat"]);
    h.run_git(&repo_dir, &["commit", "-m", "c2 filtered"]);

    h.run_git(&repo_dir, &["checkout", "-b", "topic-plain", "main"]);
    fs::write(repo_dir.join("plain.txt"), "plain-v2\n").expect("write plain v2");
    h.run_git(&repo_dir, &["add", "plain.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "c2 plain"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 配置外部 smudge 过滤器：一旦被执行就会创建 marker 文件
    let spy_script = h.root_path().join("spy-smudge.sh");
    fs::write(
        &spy_script,
        format!("#!/bin/sh\necho ran > '{}'\ncat\n", marker.display()),
    )
    .expect("write spy script");
    turret_lib::platform::set_executable_permissions(&spy_script).expect("chmod +x spy");
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "filter.spy.smudge",
            &format!("'{}'", spy_script.display()),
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

        // 切到 topic-plain（仅影响 plain.txt，未命中 filter=spy）-> 撤销必须放行且绝不触发 smudge 过滤器！
        let co_plain = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic-plain".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r215-co-plain".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("checkout topic-plain");
        let _ = fs::remove_file(&marker);

        let pv_plain = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview plain undo");
        assert!(pv_plain.can_execute);
        let u_plain = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_plain.entry_id,
                revalidation_token: pv_plain.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r215-undo-plain".to_string(),
                expected_state_version: co_plain.snapshot.state_version,
                expected_index_version: Some(co_plain.snapshot.index_version),
            },
        )
        .await
        .expect("undo plain checkout succeeds offline");
        assert!(
            !marker.exists(),
            "R2-15: external smudge filter must NEVER execute during local undo"
        );

        // 切到 topic-filtered（影响 filtered.dat，命中 filter=spy）-> 预览必须硬阻断且零外部执行！
        let co_filt = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic-filtered".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r215-co-filt".to_string(),
                expected_state_version: u_plain.snapshot.state_version,
            },
        )
        .await
        .expect("checkout topic-filtered");
        let _ = fs::remove_file(&marker);

        let pv_filt = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview filtered undo");
        assert!(
            !pv_filt.can_execute && pv_filt.blocking_reason.is_some(),
            "R2-15: affected path matching active smudge filter must be hard-blocked, got {pv_filt:?}"
        );
        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_filt.entry_id,
                revalidation_token: pv_filt.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r215-undo-filt".to_string(),
                expected_state_version: co_filt.snapshot.state_version,
                expected_index_version: Some(co_filt.snapshot.index_version),
            },
        )
        .await
        .expect_err("R2-15: filtered checkout undo must be blocked");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
        assert!(!marker.exists(), "R2-15: blocked undo must not invoke filter");
    });
}

#[test]
fn undo_r2_16_checkout_undo_from_unborn_blocks_when_unborn_branch_created_later() {
    let h = IsolatedUndoHarness::new("turret-r216-unborn");
    let repo_dir = h.init_empty_repo("repo");
    // 先创建一个已有提交的 topic 分支，但让 HEAD 停留在未出生分支 `main`
    h.run_git(&repo_dir, &["checkout", "--orphan", "topic"]);
    fs::write(repo_dir.join("topic.txt"), "from-topic\n").expect("write topic");
    h.run_git(&repo_dir, &["add", "topic.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "topic init"]);
    h.run_git(&repo_dir, &["checkout", "--orphan", "main"]);
    h.run_git(&repo_dir, &["rm", "-rf", "."]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open unborn repo");
        assert_eq!(snap0.head_kind, HeadKind::Unborn);

        let co = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r216-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("checkout topic from unborn main");

        // 切走后外部创建了原本未出生的 `main` 分支
        h.run_git(&repo_dir, &["branch", "main", "topic"]);

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview unborn undo");
        assert!(
            !pv.can_execute && pv.blocking_reason.is_some(),
            "R2-16: externally created original unborn branch must hard-block undo, got {pv:?}"
        );
        assert!(pv
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::BranchRefMoved && c.target == "refs/heads/main"));

        let err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r216-undo".to_string(),
                expected_state_version: co.snapshot.state_version,
                expected_index_version: Some(co.snapshot.index_version),
            },
        )
        .await
        .expect_err("R2-16: must refuse silently pointing HEAD to externally created main");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            h.run_git(&repo_dir, &["symbolic-ref", "--short", "HEAD"]),
            "topic"
        );
        assert!(repo_dir.join("topic.txt").exists());
    });
}

#[test]
fn undo_r2_17_overwrote_external_changes_is_false_when_target_already_in_desired_state() {
    let h = IsolatedUndoHarness::new("turret-r217-overwrote");
    let repo_dir = h.init_seeded_repo("repo");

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

        // 删除已跟踪文件 README.md -> Discard 将其恢复 -> 外部再次删除 README.md（与撤销目标 Missing 一致）
        fs::remove_file(repo_dir.join("README.md")).expect("delete README");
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
        .expect("prep discard");
        let disc = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-r217-disc".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard deleted README");
        assert!(repo_dir.join("README.md").exists());

        fs::remove_file(repo_dir.join("README.md")).expect("externally delete README again");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(pv.has_external_changes && pv.can_execute);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r217-undo".to_string(),
                expected_state_version: disc.snapshot.state_version,
                expected_index_version: Some(disc.snapshot.index_version),
            },
        )
        .await
        .expect("undo discard");
        assert!(
            !undone.overwrote_external_changes,
            "R2-17: target README.md was already Missing (desired state), overwroteExternalChanges must be false"
        );
    });
}

#[test]
fn undo_r2_18_checkout_undo_restores_staged_file_matching_target_branch_tree() {
    let h = IsolatedUndoHarness::new("turret-r218-staged-co");
    let repo_dir = h.init_seeded_repo("repo");

    // main: f = v1; topic: f = v2
    fs::write(repo_dir.join("f.txt"), "v1\n").expect("write v1");
    h.run_git(&repo_dir, &["add", "f.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "main f=v1"]);

    h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
    fs::write(repo_dir.join("f.txt"), "v2\n").expect("write v2");
    h.run_git(&repo_dir, &["add", "f.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "topic f=v2"]);

    h.run_git(&repo_dir, &["checkout", "main"]);
    // 切换前把 f.txt 改成 v2 并暂存（Index=v2, Worktree=v2，与 topic:f=v2 内容重合！）
    fs::write(repo_dir.join("f.txt"), "v2\n").expect("stage v2 on main");
    h.run_git(&repo_dir, &["add", "f.txt"]);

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

        let co = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r218-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("checkout topic");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview undo checkout");
        assert!(pv.can_execute && !pv.has_external_changes);

        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r218-undo".to_string(),
                expected_state_version: co.snapshot.state_version,
                expected_index_version: Some(co.snapshot.index_version),
            },
        )
        .await
        .expect("undo checkout to main");

        assert_eq!(
            h.run_git(&repo_dir, &["symbolic-ref", "--short", "HEAD"]),
            "main"
        );
        assert_eq!(
            h.run_git(&repo_dir, &["show", ":f.txt"]),
            "v2",
            "R2-18: staged f.txt must be v2"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("f.txt")).expect("read worktree f.txt"),
            "v2\n",
            "R2-18: worktree f.txt must also remain v2 without reverse unstaged diff"
        );
        assert_eq!(
            h.run_git(&repo_dir, &["diff", "--", "f.txt"]),
            "",
            "R2-18: worktree must match restored index"
        );
    });
}

#[test]
fn undo_r2_20_delete_branch_preview_redacts_credentials_and_custom_config_values() {
    let h = IsolatedUndoHarness::new("turret-r220-redact");
    let repo_dir = h.init_seeded_repo("repo");
    h.run_git(&repo_dir, &["branch", "secret-br"]);
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "branch.secret-br.remote",
            "https://alice:s3cr3tPass@git.example.com/team/repo.git",
        ],
    );
    h.run_git(
        &repo_dir,
        &["config", "--local", "branch.secret-br.apitoken", "tok_live_999999"],
    );
    h.run_git(
        &repo_dir,
        &[
            "config",
            "--local",
            "branch.secret-br.description",
            "mirror https://bob:descPass777@host/x",
        ],
    );
    let target_oid = h.run_git(&repo_dir, &["rev-parse", "refs/heads/secret-br"]);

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

        let del = repo_branch_delete_in_state(
            &h.state,
            BranchDeleteRequest {
                repo_id: snap0.repo_id.clone(),
                name: "secret-br".to_string(),
                force: false,
                expected_oid: Some(target_oid),
                operation_id: "op-r220-del".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("delete branch");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        let pv_json = serde_json::to_string(&pv).expect("serialize preview");
        assert!(
            !pv_json.contains("s3cr3tPass")
                && !pv_json.contains("tok_live_999999")
                && !pv_json.contains("descPass777"),
            "R2-20: preview IPC payload must never leak credentials or custom secret config values: {pv_json}"
        );

        // 撤销执行后，本地仓库原始配置仍 100% 无损恢复
        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r220-undo".to_string(),
                expected_state_version: del.snapshot.state_version,
                expected_index_version: Some(del.snapshot.index_version),
            },
        )
        .await
        .expect("undo delete branch");
        assert_eq!(
            h.run_git(&repo_dir, &["config", "--local", "--get", "branch.secret-br.apitoken"]),
            "tok_live_999999"
        );
    });
}

#[test]
fn undo_r2_21_undo_budget_exceeded_never_blocks_normal_forward_git_writes() {
    let h = IsolatedUndoHarness::new("turret-r221-budget");
    let repo_dir = h.init_seeded_repo("repo");
    // R3-21：先写入真实空 blob 到对象库，再通过 `git update-index --index-info` 写入 1,400 个长路径共享该空 blob，
    // 确保真实 `git ls-files --stage --debug -z` 输出远超 256 KiB 预算下限，真正命中 `undo_index_stdout_limit_exceeded` 分支！
    let empty_seed = repo_dir.join(".empty-seed-blob");
    fs::write(&empty_seed, b"").expect("write empty seed");
    let empty_blob = h.run_git(&repo_dir, &["hash-object", "-w", ".empty-seed-blob"]);
    fs::remove_file(&empty_seed).expect("remove empty seed");
    let mut index_info = String::new();
    for i in 0..1400 {
        index_info.push_str(&format!(
            "100644 {empty_blob}\tbudget_stdout_overflow_dir_{i:04}/padding_segment_alpha_beta_gamma_delta_epsilon_{i:04}.txt\n"
        ));
    }
    let runner = ProcessRunner::new(EnvFixState::new());
    let mut cmd = runner.build_git_std_command(
        None,
        &[
            std::ffi::OsStr::new("update-index"),
            std::ffi::OsStr::new("--index-info"),
        ],
        Some(&repo_dir),
        turret_lib::platform::AuthMode::BackgroundNonInteractive,
        turret_lib::platform::PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("HOME", &h.git_home)
        .env("USERPROFILE", &h.git_home)
        .env("GIT_CONFIG_GLOBAL", &h.global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("spawn update-index");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin.write_all(index_info.as_bytes()).expect("write index info");
    }
    let out = child.wait_with_output().expect("wait update-index");
    assert!(
        out.status.success(),
        "update-index --index-info failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    h.run_git(&repo_dir, &["commit", "-m", "large index exceeding 256KiB stdout"]);
    let base_commit_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    h.run_git(&repo_dir, &["branch", "other"]);

    // 确认 `ls-files --stage --debug -z` 原始输出确实大于 256 KiB（262144 字节）
    let raw_ls_len = h
        .run_git(&repo_dir, &["ls-files", "--stage", "--debug"])
        .len();
    assert!(
        raw_ls_len > 256 * 1024,
        "R3-21: fixture must truly exceed 256 KiB ls-files --stage --debug floor, got {raw_ls_len} bytes"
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

        // 设置小单条预算（`index_stdout_budget_for_handle` 钳位至 256 KiB，仍小于上面的 raw_ls_len！）
        let handle = h
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        handle.undo_stack().set_config(UndoStackConfig {
            max_entries_per_repo: 10,
            max_file_bytes: 32,
            max_entry_total_bytes: 64,
            max_repo_total_bytes: 128,
        });

        // 1. 正向 Commit 必须正常成功，且明确命中 `undo_index_stdout_limit_exceeded` 跳过分支
        fs::write(repo_dir.join("README.md"), "updated-under-stdout-overflow\n").expect("edit");
        let r1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                operation_id: "op-r221-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
            },
        )
        .await
        .expect("stage");
        let c1 = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: commit under index stdout overflow".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r221-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("R3-21: index stdout overflow must NOT block forward commit");

        let undo_state_commit = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after commit");
        assert!(!undo_state_commit.can_undo);
        assert!(
            undo_state_commit
                .last_skipped_reason
                .as_deref()
                .is_some_and(|r| r.contains("暂存区（Index）清单输出超过内存预算上限")),
            "R3-21: commit skip reason must hit raw index stdout limit branch, got: {:?}",
            undo_state_commit.last_skipped_reason
        );

        // 2. 正向 Soft Reset 必须正常成功，同样命中 `undo_index_stdout_limit_exceeded` 跳过分支
        let head_after_c1 = c1.head_oid.clone().expect("head oid after c1");
        let reset_soft = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: base_commit_oid,
                mode: ResetMode::Soft,
                expected_head_oid: head_after_c1,
                operation_id: "op-r221-reset-soft".to_string(),
                expected_state_version: c1.state_version,
                expected_index_version: c1.index_version,
            },
        )
        .await
        .expect("R3-21: index stdout overflow must NOT block forward soft reset");
        let undo_state_reset = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after soft reset");
        assert!(!undo_state_reset.can_undo);
        assert!(
            undo_state_reset
                .last_skipped_reason
                .as_deref()
                .is_some_and(|r| r.contains("暂存区（Index）清单输出超过内存预算上限")),
            "R3-21: soft reset skip reason must hit raw index stdout limit branch, got: {:?}",
            undo_state_reset.last_skipped_reason
        );

        // 3. 正向 Checkout 分支必须正常成功，同样命中 `undo_index_stdout_limit_exceeded` 跳过分支
        let co = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/other".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r221-co".to_string(),
                expected_state_version: reset_soft.snapshot.state_version,
            },
        )
        .await
        .expect("R3-21: index stdout overflow must NOT block forward checkout");
        assert_eq!(co.snapshot.head_branch.as_deref(), Some("other"));
        let undo_state_co = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after checkout");
        assert!(!undo_state_co.can_undo);
        assert!(
            undo_state_co
                .last_skipped_reason
                .as_deref()
                .is_some_and(|r| r.contains("暂存区（Index）清单输出超过内存预算上限")),
            "R3-21: checkout skip reason must hit raw index stdout limit branch, got: {:?}",
            undo_state_co.last_skipped_reason
        );
    });
}

#[test]
fn undo_r2_25_and_r2_26_early_errors_include_operation_id_and_preview_distinguishes_block_vs_overwrite()
{
    let h = IsolatedUndoHarness::new("turret-r225-r226");
    let repo_dir = h.init_seeded_repo("repo");
    let valid_token = format!("{UNDO_REVALIDATION_TOKEN_PREFIX}{}", "a".repeat(64));

    let rt = build_rt();
    rt.block_on(async {
        // 1. R2-25：未注册仓库的 InvalidInput 必须带上已知 operationId，且版本保持 None
        let err_unreg = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: "repo-not-registered".to_string(),
                entry_id: "undo-any".to_string(),
                revalidation_token: valid_token.clone(),
                allow_overwrite_external_changes: false,
                operation_id: "op-r225-unreg".to_string(),
                expected_state_version: 1,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("unregistered repo must fail");
        assert_eq!(err_unreg.code, AppErrorCode::InvalidInput);
        assert_eq!(err_unreg.operation_id.as_deref(), Some("op-r225-unreg"));
        assert_eq!(err_unreg.latest_state_version, None);

        // 2. R2-25：参数校验失败时也带上已知非空 operationId
        let err_bad_tok = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: "repo-not-registered".to_string(),
                entry_id: "undo-any".to_string(),
                revalidation_token: "bad-token".to_string(),
                allow_overwrite_external_changes: false,
                operation_id: "op-r225-bad-tok".to_string(),
                expected_state_version: 1,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("invalid token must fail");
        assert_eq!(err_bad_tok.code, AppErrorCode::InvalidInput);
        assert_eq!(err_bad_tok.operation_id.as_deref(), Some("op-r225-bad-tok"));

        // 3. R2-26：对比干净态 / 可确认外部二改态 / 活动合并强制阻断态三种预览字段语义
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        fs::write(repo_dir.join("README.md"), "c2\n").expect("edit");
        let r1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                operation_id: "op-r226-stage".to_string(),
                expected_state_version: r1.state_version,
                expected_index_version: r1.index_version,
            },
        )
        .await
        .expect("stage");
        let _ = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: r226".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r226-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit");

        // (a) 干净可执行态
        let pv_clean = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview clean");
        assert!(pv_clean.can_execute);
        assert!(!pv_clean.has_external_changes);
        assert!(!pv_clean.requires_overwrite_confirmation);
        assert_eq!(pv_clean.blocking_reason, None);

        // (b) 可确认外部二改态（外部暂存改动）
        fs::write(repo_dir.join("ext.txt"), "ext\n").expect("write ext");
        h.run_git(&repo_dir, &["add", "ext.txt"]);
        let pv_ext = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview ext");
        assert!(pv_ext.can_execute);
        assert!(pv_ext.has_external_changes);
        assert!(pv_ext.requires_overwrite_confirmation);
        assert_eq!(pv_ext.blocking_reason, None);

        // (c) 强制阻断态（写入活动 MERGE_HEAD 标记）
        let head_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
        fs::write(
            repo_dir.join(".git").join("MERGE_HEAD"),
            format!("{head_oid}\n"),
        )
        .expect("write MERGE_HEAD");
        let pv_blocked = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview blocked");
        assert!(!pv_blocked.can_execute);
        assert!(pv_blocked.has_external_changes);
        assert!(!pv_blocked.requires_overwrite_confirmation);
        assert!(pv_blocked.blocking_reason.is_some());

        let _ = repo_close_in_state(&h.state, snap0.repo_id.clone()).await;
    });
}
