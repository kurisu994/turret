//! M2 Wave 1A 第 4 轮终审端到端回归集成测试（覆盖 R3-05, R3-06, R3-08, R3-09, R3-10, R3-11, R3-12, R3-13, R3-14, R3-15, R3-16, R3-19）

use super::*;
use turret_lib::commands::repo_close_in_state;

#[test]
fn undo_r3_05_merge_post_merge_hook_recreated_deleted_file_and_extra_staged_on_dirty_path_blocked() {
    // 路径一：合并删除了被跟踪文件 gone.txt，post-merge Hook 重建为未跟踪文件 -> 必须阻断自动撤销记录，绝不静默覆盖
    {
        let h = IsolatedUndoHarness::new("turret-r305-path1");
        let repo_dir = h.init_seeded_repo("repo");
        fs::write(repo_dir.join("gone.txt"), "orig-tracked\n").expect("write gone");
        h.run_git(&repo_dir, &["add", "gone.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "add gone.txt"]);

        h.run_git(&repo_dir, &["checkout", "-b", "rm-branch"]);
        h.run_git(&repo_dir, &["rm", "gone.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "remove gone.txt"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        // 安装真实 post-merge Hook：在 FF 合并删掉 gone.txt 后立即将其重建为未跟踪文件
        let hooks_dir = repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
        let post_merge = hooks_dir.join("post-merge");
        fs::write(
            &post_merge,
            "#!/bin/sh\nset -e\nprintf 'hook-recreated-untracked\\n' > gone.txt\n",
        )
        .expect("write post-merge");
        turret_lib::platform::set_executable_permissions(&post_merge).expect("chmod +x");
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

            let _ = repo_merge_branch_in_state(
                &h.state,
                MergeBranchRequest {
                    repo_id: snap0.repo_id.clone(),
                    source_ref: "refs/heads/rm-branch".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r305-p1-merge".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("merge succeeds");

            assert_eq!(
                fs::read_to_string(repo_dir.join("gone.txt")).expect("hook file exists"),
                "hook-recreated-untracked\n"
            );
            let st = repo_get_undo_state_in_state(
                &h.state,
                UndoStateRequest {
                    repo_id: snap0.repo_id.clone(),
                },
            )
            .await
            .expect("undo state");
            assert!(
                !st.can_undo && st.last_skipped_reason.is_some(),
                "R3-05 path1: hook-recreated deleted file must skip undo record, got: {st:?}"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }

    // 路径二：原本仅工作区未暂存修改的 dirty.txt 被 post-merge Hook 额外暂存为 B 再写工作区 C -> 必须阻断撤销记录
    {
        let h = IsolatedUndoHarness::new("turret-r305-path2");
        let repo_dir = h.init_seeded_repo("repo");
        fs::write(repo_dir.join("dirty.txt"), "base-dirty\n").expect("write dirty");
        h.run_git(&repo_dir, &["add", "dirty.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "add dirty.txt"]);

        h.run_git(&repo_dir, &["checkout", "-b", "feat-other"]);
        fs::write(repo_dir.join("other.txt"), "other-v1\n").expect("write other");
        h.run_git(&repo_dir, &["add", "other.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "add other.txt"]);
        h.run_git(&repo_dir, &["checkout", "main"]);

        // 写前 dirty.txt 仅工作区未暂存修改（Index 干净）
        fs::write(repo_dir.join("dirty.txt"), "unstaged-edit-A\n").expect("edit dirty");

        // post-merge Hook 把 dirty.txt 额外暂存为 B 再将工作区改为 C
        let hooks_dir = repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
        let post_merge = hooks_dir.join("post-merge");
        fs::write(
            &post_merge,
            "#!/bin/sh\nset -e\nprintf 'hook-staged-B\\n' > dirty.txt\ngit add dirty.txt\nprintf 'worktree-C\\n' > dirty.txt\n",
        )
        .expect("write post-merge");
        turret_lib::platform::set_executable_permissions(&post_merge).expect("chmod +x");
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

            let _ = repo_merge_branch_in_state(
                &h.state,
                MergeBranchRequest {
                    repo_id: snap0.repo_id.clone(),
                    source_ref: "refs/heads/feat-other".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r305-p2-merge".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("merge succeeds");

            assert_eq!(h.run_git(&repo_dir, &["show", ":dirty.txt"]), "hook-staged-B");
            let st = repo_get_undo_state_in_state(
                &h.state,
                UndoStateRequest {
                    repo_id: snap0.repo_id.clone(),
                },
            )
            .await
            .expect("undo state");
            assert!(
                !st.can_undo && st.last_skipped_reason.is_some(),
                "R3-05 path2: extra staging by post-merge hook on pre-dirty path must skip undo record, got: {st:?}"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }
}

#[test]
fn undo_r3_06_forward_checkout_detects_post_checkout_hook_extra_staging() {
    let h = IsolatedUndoHarness::new("turret-r306-hook-stage");
    let repo_dir = h.init_seeded_repo("repo");
    fs::write(repo_dir.join("x.txt"), "same-v1\n").expect("write x");
    h.run_git(&repo_dir, &["add", "x.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "c1"]);

    h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
    fs::write(repo_dir.join("topic.txt"), "topic\n").expect("write topic");
    h.run_git(&repo_dir, &["add", "topic.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "topic commit"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 安装真实 post-checkout Hook：暂存 x.txt 为 B 再继续写工作区为 C 并返回退出码 0
    let hooks_dir = repo_dir.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
    let post_co = hooks_dir.join("post-checkout");
    fs::write(
        &post_co,
        "#!/bin/sh\nset -e\nprintf 'hook-staged-B\\n' > x.txt\ngit add x.txt\nprintf 'worktree-C\\n' > x.txt\n",
    )
    .expect("write post-checkout");
    turret_lib::platform::set_executable_permissions(&post_co).expect("chmod +x");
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

        let _ = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r306-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("forward checkout succeeds");

        assert_eq!(h.run_git(&repo_dir, &["show", ":x.txt"]), "hook-staged-B");
        assert_eq!(
            fs::read_to_string(repo_dir.join("x.txt")).expect("read C"),
            "worktree-C\n"
        );

        let st = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state");
        assert!(
            !st.can_undo && st.last_skipped_reason.is_some(),
            "R3-06: post-checkout hook extra staging must NOT be absorbed into undo baseline: {st:?}"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_08_hard_reset_undo_preserves_executable_and_symlink_ita_entry_modes() {
    let h = IsolatedUndoHarness::new("turret-r308-ita-modes");
    let repo_dir = h.init_seeded_repo("repo");
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    fs::write(repo_dir.join("a.txt"), "c2\n").expect("write c2");
    h.run_git(&repo_dir, &["add", "a.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "c2"]);
    let c2_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    // 创建 100755 可执行 ITA 文件和 120000 符号链接 ITA 文件，并均执行 `git add -N`
    let script_path = repo_dir.join("run_ita.sh");
    fs::write(&script_path, "#!/bin/sh\necho hi\n").expect("write script");
    turret_lib::platform::set_executable_permissions(&script_path).expect("chmod +x");
    let link_path = repo_dir.join("sym_ita.lnk");
    turret_lib::platform::create_symlink_entry(Path::new("README.md"), &link_path, false)
        .expect("create symlink");
    h.run_git(
        &repo_dir,
        &[
            "-c",
            "core.filemode=true",
            "-c",
            "core.symlinks=true",
            "add",
            "-N",
            "run_ita.sh",
            "sym_ita.lnk",
        ],
    );
    let ls_before = h.run_git(&repo_dir, &["ls-files", "--stage", "--debug"]);
    assert!(
        ls_before.contains("100755") && ls_before.contains("120000"),
        "expected 100755 & 120000 ITA entries before reset: {ls_before}"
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

        let reset = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r308-reset".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("hard reset");
        assert!(!script_path.exists() && fs::symlink_metadata(&link_path).is_err());

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(pv.can_execute && !pv.has_external_changes);

        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r308-undo".to_string(),
                expected_state_version: reset.snapshot.state_version,
                expected_index_version: Some(reset.snapshot.index_version),
            },
        )
        .await
        .expect("R3-08: undo hard reset with 100755 & 120000 ITA entries must succeed");

        let ls_after = h.run_git(&repo_dir, &["ls-files", "--stage", "--debug"]);
        assert!(
            ls_after.contains("100755") && ls_after.contains("run_ita.sh"),
            "R3-08: 100755 ITA mode must be preserved: {ls_after}"
        );
        assert!(
            ls_after.contains("120000") && ls_after.contains("sym_ita.lnk"),
            "R3-08: 120000 symlink ITA mode must be preserved: {ls_after}"
        );
        assert_eq!(
            fs::read_to_string(&script_path).expect("read restored script"),
            "#!/bin/sh\necho hi\n"
        );
        assert_eq!(
            fs::read_link(&link_path).expect("read restored symlink"),
            Path::new("README.md")
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_09_checkout_succeeded_with_post_checkout_hook_failure_invalidates_stale_undo_stack() {
    let h = IsolatedUndoHarness::new("turret-r309-hook-fail");
    let repo_dir = h.init_seeded_repo("repo");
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

        // 1. 先做一次正常提交，使撤销栈顶存在一条可撤销记录
        fs::write(repo_dir.join("note.txt"), "before-checkout\n").expect("write note");
        let r1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["note.txt".to_string()],
                operation_id: "op-r309-stage".to_string(),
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
                subject: "feat: before hook fail checkout".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-r309-commit".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("commit");
        let st_before = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state before");
        assert!(st_before.can_undo && st_before.stack_depth == 1);

        // 2. 安装会失败（exit 1）的 post-checkout Hook，然后执行切分支
        let hooks_dir = repo_dir.join(".git").join("hooks");
        fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
        let post_co = hooks_dir.join("post-checkout");
        fs::write(&post_co, "#!/bin/sh\necho hook-boom >&2\nexit 1\n").expect("write hook");
        turret_lib::platform::set_executable_permissions(&post_co).expect("chmod +x");
        h.run_git(&repo_dir, &["config", "--unset", "core.hooksPath"]);

        let err = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "refs/heads/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-r309-co".to_string(),
                expected_state_version: c1.state_version,
            },
        )
        .await
        .expect_err("checkout with failing post-checkout hook must return HookFailed");
        assert_eq!(err.code, AppErrorCode::HookFailed);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("writeSucceeded"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(h.run_git(&repo_dir, &["branch", "--show-current"]), "topic");

        // 3. R3-09 关键断言：旧撤销栈顶必须已失效清理（绝不残留早于本次切换的旧提交撤销记录）
        let st_after = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after");
        assert!(
            !st_after.can_undo && st_after.stack_depth == 0 && st_after.last_skipped_reason.is_some(),
            "R3-09: stale undo stack must be cleared when checkout succeeded with hook failure: {st_after:?}"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_10_drop_stash_bounded_snapshot_degrades_gracefully_under_tiny_budget() {
    let h = IsolatedUndoHarness::new("turret-r310-stash-bounded");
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

        for i in 0..3 {
            fs::write(repo_dir.join("README.md"), format!("stash-body-{i}\n")).expect("edit");
            let s = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let _ = repo_stash_save_in_state(
                &h.state,
                StashSaveRequest {
                    repo_id: snap0.repo_id.clone(),
                    message: Some(format!("long-stash-message-padding-{i}-xxxxxxxx")),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-r310-save-{i}"),
                    expected_state_version: s.state_version,
                    expected_index_version: s.index_version,
                },
            )
            .await
            .expect("save stash");
        }

        // 将撤销栈单条预算调至远小于 logs/refs/stash，验证正向 Drop Stash 仍走有界流式哈希保护且不失败
        let handle = h
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");
        handle.undo_stack().set_config(UndoStackConfig {
            max_entries_per_repo: 10,
            max_file_bytes: 32,
            max_entry_total_bytes: 32,
            max_repo_total_bytes: 64,
        });

        let list = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        let s_pre = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let _ = repo_stash_drop_in_state(
            &h.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: list.stashes[1].stash_oid.clone(),
                operation_id: "op-r310-drop".to_string(),
                expected_state_version: s_pre.state_version,
                expected_index_version: s_pre.index_version,
            },
        )
        .await
        .expect("R3-10: bounded stash snapshot must not fail forward drop");

        let list_after = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list after");
        assert_eq!(list_after.stashes.len(), 2);
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_11_filter_isolation_blocks_clean_during_probes_rescan_and_checks_target_tree_gitattributes()
{
    // 1. 验证本地撤销预览、重验、执行与公共重扫全程绝不触发外部 clean 过滤器
    {
        let h = IsolatedUndoHarness::new("turret-r311-clean-iso");
        let repo_dir = h.init_seeded_repo("repo");
        let clean_marker = h.root_path().join("clean_ran.marker");

        fs::write(repo_dir.join(".gitattributes"), "*.cleanme filter=cleanspy\n")
            .expect("write attrs");
        fs::write(repo_dir.join("doc.cleanme"), "hello-clean\n").expect("write cleanme");
        h.run_git(&repo_dir, &["add", ".gitattributes", "doc.cleanme"]);
        h.run_git(&repo_dir, &["commit", "-m", "add cleanme"]);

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

            // 做一次普通 Commit 形成可撤销记录
            fs::write(repo_dir.join("plain.txt"), "v1\n").expect("write plain");
            let r1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let st1 = repo_stage_paths_in_state(
                &h.state,
                StagePathsRequest {
                    repo_id: snap0.repo_id.clone(),
                    paths: vec!["plain.txt".to_string()],
                    operation_id: "op-r311-stage".to_string(),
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
                    subject: "feat: commit before clean spy".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-r311-commit".to_string(),
                    expected_state_version: st1.state_version,
                    expected_index_version: st1.index_version,
                },
            )
            .await
            .expect("commit");

            // 配置外部 clean 过滤器脚本并重写 doc.cleanme 使 stat 缓存失效（迫使未隔离的 git status 触发 clean）
            let clean_script = h.root_path().join("spy-clean.sh");
            fs::write(
                &clean_script,
                format!("#!/bin/sh\necho clean > '{}'\ncat\n", clean_marker.display()),
            )
            .expect("write clean script");
            turret_lib::platform::set_executable_permissions(&clean_script).expect("chmod +x");
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "filter.cleanspy.clean",
                    &format!("'{}'", clean_script.display()),
                ],
            );
            fs::write(repo_dir.join("doc.cleanme"), "hello-clean-dirty-stat\n")
                .expect("touch doc.cleanme");

            let pv = repo_preview_undo_in_state(
                &h.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview under clean filter");
            assert!(pv.can_execute);
            assert!(
                !clean_marker.exists(),
                "R3-11: undo preview must NEVER invoke external clean filter"
            );

            let _ = repo_execute_undo_in_state(
                &h.state,
                ExecuteUndoRequest {
                    repo_id: snap0.repo_id.clone(),
                    entry_id: pv.entry_id,
                    revalidation_token: pv.revalidation_token,
                    allow_overwrite_external_changes: false,
                    operation_id: "op-r311-undo".to_string(),
                    expected_state_version: c1.state_version,
                    expected_index_version: Some(c1.index_version),
                },
            )
            .await
            .expect("execute undo under clean filter");
            assert!(
                !clean_marker.exists(),
                "R3-11: undo execute + post-write rescan must NEVER invoke external clean filter"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }

    // 2. 验证目标树存在 `.gitattributes`（但当前树已删除 `.gitattributes`）时，`check-attr` 仍检出目标树过滤器冲突并提前硬阻断
    {
        let h = IsolatedUndoHarness::new("turret-r311-target-attrs");
        let repo_dir = h.init_seeded_repo("repo");
        let smudge_marker = h.root_path().join("target_smudge.marker");

        // main（目标回退树）：包含 .gitattributes 声明 asset.bin filter=targetspy
        fs::write(repo_dir.join(".gitattributes"), "asset.bin filter=targetspy\n")
            .expect("write target attrs");
        fs::write(repo_dir.join("asset.bin"), "oid-v1\n").expect("write asset v1");
        h.run_git(&repo_dir, &["add", ".gitattributes", "asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "main with gitattributes"]);

        // topic 分支：删除 .gitattributes 并修改 asset.bin
        h.run_git(&repo_dir, &["checkout", "-b", "topic-no-attrs"]);
        h.run_git(&repo_dir, &["rm", ".gitattributes"]);
        fs::write(repo_dir.join("asset.bin"), "oid-v2\n").expect("write asset v2");
        h.run_git(&repo_dir, &["add", "asset.bin"]);
        h.run_git(&repo_dir, &["commit", "-m", "topic drops gitattributes"]);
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

            // 切到 topic-no-attrs（此时工作区已无 .gitattributes）
            let _ = repo_checkout_ref_in_state(
                &h.state,
                CheckoutRefRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_ref: "refs/heads/topic-no-attrs".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    expected_target_oid: None,
                    operation_id: "op-r311-co".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("checkout topic-no-attrs");
            assert!(!repo_dir.join(".gitattributes").exists());

            // 此时启用外部 smudge 过滤器
            let spy_script = h.root_path().join("spy-target-smudge.sh");
            fs::write(
                &spy_script,
                format!("#!/bin/sh\necho smudge > '{}'\ncat\n", smudge_marker.display()),
            )
            .expect("write smudge script");
            turret_lib::platform::set_executable_permissions(&spy_script).expect("chmod +x");
            h.run_git(
                &repo_dir,
                &[
                    "config",
                    "--local",
                    "filter.targetspy.smudge",
                    &format!("'{}'", spy_script.display()),
                ],
            );

            let pv = repo_preview_undo_in_state(
                &h.state,
                UndoPreviewRequest {
                    repo_id: snap0.repo_id.clone(),
                    expected_entry_id: None,
                },
            )
            .await
            .expect("preview target-tree attrs check");
            assert!(
                !pv.can_execute && pv.blocking_reason.is_some(),
                "R3-11: target commit tree .gitattributes filter conflict must block undo: {pv:?}"
            );
            assert!(
                !smudge_marker.exists(),
                "R3-11: smudge filter must never execute during target-tree attr check"
            );
            let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
        });
    }
}

#[test]
fn undo_r3_12_directory_restore_adding_only_missing_child_reports_overwrote_false() {
    let h = IsolatedUndoHarness::new("turret-r312-dir-overwrote");
    let repo_dir = h.init_seeded_repo("repo");

    let bundle = repo_dir.join("bundle");
    fs::create_dir_all(&bundle).expect("mkdir bundle");
    fs::write(bundle.join("a.txt"), "orig-a\n").expect("write a");
    let orig_perms = fs::metadata(&bundle).expect("bundle meta").permissions();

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

        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["bundle".to_string()],
            },
        )
        .await
        .expect("prepare discard dir");
        let _ = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["bundle".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-r312-discard".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard bundle dir");
        assert!(!bundle.exists());

        // 外部仅新建 bundle/private.txt（与 bundle/a.txt 无冲突，且保持同目录权限）
        fs::create_dir_all(&bundle).expect("recreate bundle");
        fs::set_permissions(&bundle, orig_perms).expect("match dir perms");
        fs::write(bundle.join("private.txt"), "user-private\n").expect("write private");
        // 外部写盘后显式刷新权威快照，避免沿用旧版本号与后台 RepoWatcher 刷新竞态触发 StaleState
        let snap_after_ext = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh snapshot after external write");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(pv.can_execute && pv.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-r312-undo".to_string(),
                expected_state_version: snap_after_ext.state_version,
                expected_index_version: Some(snap_after_ext.index_version),
            },
        )
        .await
        .expect("undo bundle restore");

        assert_eq!(
            fs::read_to_string(bundle.join("a.txt")).expect("restored a"),
            "orig-a\n"
        );
        assert_eq!(
            fs::read_to_string(bundle.join("private.txt")).expect("preserved private"),
            "user-private\n"
        );
        assert!(
            !undone.overwrote_external_changes,
            "R3-12: adding only missing bundle/a.txt while preserving bundle/private.txt must report overwroteExternalChanges=false"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_13_checkout_undo_restores_staged_then_edited_overlapping_file() {
    let h = IsolatedUndoHarness::new("turret-r313-staged-edited");
    let repo_dir = h.init_seeded_repo("repo");

    // main=v1, topic=v2
    fs::write(repo_dir.join("overlap.txt"), "v1\n").expect("write v1");
    h.run_git(&repo_dir, &["add", "overlap.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "main v1"]);
    h.run_git(&repo_dir, &["checkout", "-b", "topic"]);
    fs::write(repo_dir.join("overlap.txt"), "v2\n").expect("write v2");
    h.run_git(&repo_dir, &["add", "overlap.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "topic v2"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 在 main 上先暂存 v2，再继续在工作区编辑为 v3（Index=v2 == topic, Worktree=v3）
    fs::write(repo_dir.join("overlap.txt"), "v2\n").expect("stage v2");
    h.run_git(&repo_dir, &["add", "overlap.txt"]);
    fs::write(repo_dir.join("overlap.txt"), "v3-unsaved-edit\n").expect("edit v3");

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
                operation_id: "op-r313-co".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("forward switch to topic preserves v3");
        assert_eq!(co.snapshot.head_branch.as_deref(), Some("topic"));
        assert_eq!(
            fs::read_to_string(repo_dir.join("overlap.txt")).expect("read v3 after co"),
            "v3-unsaved-edit\n"
        );

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview undo");
        assert!(pv.can_execute && !pv.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r313-undo".to_string(),
                expected_state_version: co.snapshot.state_version,
                expected_index_version: Some(co.snapshot.index_version),
            },
        )
        .await
        .expect("R3-13: undo checkout with staged v2 + worktree v3 must succeed");

        assert_eq!(undone.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(
            h.run_git(&repo_dir, &["show", ":overlap.txt"]),
            "v2",
            "R3-13: Index must be restored to v2"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("overlap.txt")).expect("read restored v3"),
            "v3-unsaved-edit\n",
            "R3-13: Worktree must be restored to v3"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_14_branch_config_preview_redacts_punctuated_url_credentials_and_description() {
    let h = IsolatedUndoHarness::new("turret-r314-redact");
    let repo_dir = h.init_seeded_repo("repo");
    h.run_git(&repo_dir, &["branch", "punct-br"]);
    // 密码中包含 `,` / `)` / `]` 等标点：URL 检测器判定含凭据，通用文本脱敏若遇标点边界可能漏脱
    let punctuated_url = "https://alice:pa,ss)wd]999@git.example.com/team/repo.git";
    let secret_desc = "internal release token=xyz,secret-desc-val";
    h.run_git(
        &repo_dir,
        &["config", "--local", "branch.punct-br.remote", punctuated_url],
    );
    h.run_git(
        &repo_dir,
        &["config", "--local", "branch.punct-br.description", secret_desc],
    );
    let target_oid = h.run_git(&repo_dir, &["rev-parse", "refs/heads/punct-br"]);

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
                name: "punct-br".to_string(),
                force: false,
                expected_oid: Some(target_oid),
                operation_id: "op-r314-del".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("delete punct-br");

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
        for forbidden in ["pa,ss", "wd]999", "alice:", "secret-desc-val", "token=xyz"] {
            assert!(
                !pv_json.contains(forbidden),
                "R3-14: preview JSON must never leak '{forbidden}': {pv_json}"
            );
        }

        // 执行撤销后原始配置值 100% 完整恢复
        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r314-undo".to_string(),
                expected_state_version: del.snapshot.state_version,
                expected_index_version: Some(del.snapshot.index_version),
            },
        )
        .await
        .expect("undo restores original config");
        assert_eq!(
            h.run_git(&repo_dir, &["config", "--local", "--get", "branch.punct-br.remote"]),
            punctuated_url
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.punct-br.description"]
            ),
            secret_desc
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_15_delete_branch_undo_handles_valueless_boolean_branch_config_entry() {
    let h = IsolatedUndoHarness::new("turret-r315-valueless-bool");
    let repo_dir = h.init_seeded_repo("repo");
    h.run_git(&repo_dir, &["branch", "bool-br"]);

    // 写入 Git 合法的无值布尔项 `[branch "bool-br"]\n\trebase\n`
    let cfg_path = repo_dir.join(".git").join("config");
    let mut cfg_text = fs::read_to_string(&cfg_path).expect("read config");
    cfg_text.push_str("\n[branch \"bool-br\"]\n\trebase\n\tremote = origin\n");
    fs::write(&cfg_path, cfg_text).expect("write valueless bool config");

    let target_oid = h.run_git(&repo_dir, &["rev-parse", "refs/heads/bool-br"]);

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
                name: "bool-br".to_string(),
                force: false,
                expected_oid: Some(target_oid.clone()),
                operation_id: "op-r315-del".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("delete bool-br");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview");
        assert!(pv.can_execute && !pv.has_external_changes);

        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r315-undo".to_string(),
                expected_state_version: del.snapshot.state_version,
                expected_index_version: Some(del.snapshot.index_version),
            },
        )
        .await
        .expect("R3-15: delete branch undo with valueless boolean config must succeed");

        assert_eq!(
            h.run_git(&repo_dir, &["rev-parse", "refs/heads/bool-br"]),
            target_oid
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--bool", "--get", "branch.bool-br.rebase"]
            ),
            "true"
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.bool-br.remote"]
            ),
            "origin"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_16_consecutive_drop_stash_then_consecutive_undo_both_succeed() {
    let h = IsolatedUndoHarness::new("turret-r316-consec-stash");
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

        // 创建 3 条 Stash：[C, B, A]
        for (i, label) in [(1, "stash-A"), (2, "stash-B"), (3, "stash-C")] {
            fs::write(repo_dir.join("README.md"), format!("val-{i}\n")).expect("edit");
            let s = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
                .await
                .expect("refresh");
            let _ = repo_stash_save_in_state(
                &h.state,
                StashSaveRequest {
                    repo_id: snap0.repo_id.clone(),
                    message: Some(label.to_string()),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-r316-save-{i}"),
                    expected_state_version: s.state_version,
                    expected_index_version: s.index_version,
                },
            )
            .await
            .expect("save stash");
        }

        let list0 = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list0");
        assert_eq!(list0.stashes.len(), 3);
        let oid_c = list0.stashes[0].stash_oid.clone();
        let oid_b = list0.stashes[1].stash_oid.clone();
        let oid_a = list0.stashes[2].stash_oid.clone();

        // 1. 删除中间项 B -> 剩余 [C, A]
        let s1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("s1");
        let drop_b = repo_stash_drop_in_state(
            &h.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: oid_b.clone(),
                operation_id: "op-r316-drop-b".to_string(),
                expected_state_version: s1.state_version,
                expected_index_version: s1.index_version,
            },
        )
        .await
        .expect("drop B");

        // 2. 删除栈顶 C -> 剩余 [A]
        let list1 = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list1");
        assert_eq!(list1.stashes.len(), 2);
        let drop_c = repo_stash_drop_in_state(
            &h.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: oid_c.clone(),
                operation_id: "op-r316-drop-c".to_string(),
                expected_state_version: drop_b.snapshot.state_version,
                expected_index_version: drop_b.snapshot.index_version,
            },
        )
        .await
        .expect("drop C");

        // 3. 第一次 Undo（撤销删除栈顶 C）-> 恢复 [C, A]
        let pv1 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("pv1");
        assert!(pv1.can_execute && !pv1.has_external_changes);
        let u1 = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv1.entry_id,
                revalidation_token: pv1.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r316-undo-1".to_string(),
                expected_state_version: drop_c.snapshot.state_version,
                expected_index_version: Some(drop_c.snapshot.index_version),
            },
        )
        .await
        .expect("first undo restores C");
        assert_eq!(u1.remaining_undo_count, 1);

        // 4. 第二次 Undo（撤销删除中间项 B）-> 绝不能被 Turret 自己上一步恢复 C 写入的 reflog 阻断！
        let pv2 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("pv2");
        assert!(
            pv2.can_execute && !pv2.has_external_changes,
            "R3-16: second consecutive stash undo must NOT be blocked by first undo's reflog metadata: {pv2:?}"
        );
        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv2.entry_id,
                revalidation_token: pv2.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r316-undo-2".to_string(),
                expected_state_version: u1.snapshot.state_version,
                expected_index_version: Some(u1.snapshot.index_version),
            },
        )
        .await
        .expect("R3-16: second consecutive stash undo must succeed");

        let list_final = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list final");
        let final_oids: Vec<&str> = list_final
            .stashes
            .iter()
            .map(|s| s.stash_oid.as_str())
            .collect();
        assert_eq!(final_oids, vec![oid_c.as_str(), oid_b.as_str(), oid_a.as_str()]);
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}

#[test]
fn undo_r3_19_merge_undo_handles_case_only_rename_on_case_insensitive_volume() {
    let h = IsolatedUndoHarness::new("turret-r319-case-rename");
    let repo_dir = h.init_seeded_repo("repo");

    fs::write(repo_dir.join("Foo.txt"), "case-content-v1\n").expect("write Foo.txt");
    h.run_git(&repo_dir, &["add", "Foo.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "add Foo.txt"]);
    let pre_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    h.run_git(&repo_dir, &["checkout", "-b", "rename-case"]);
    h.run_git(&repo_dir, &["mv", "Foo.txt", "foo.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "rename Foo.txt to foo.txt"]);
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

        let merged = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "refs/heads/rename-case".to_string(),
                no_fast_forward: false,
                operation_id: "op-r319-merge".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("merge case-only rename");

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview merge case rename undo");
        assert!(
            pv.can_execute && !pv.has_external_changes,
            "R3-19: case-only rename merge undo must be executable cleanly: {pv:?}"
        );

        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-r319-undo".to_string(),
                expected_state_version: merged.snapshot.state_version,
                expected_index_version: Some(merged.snapshot.index_version),
            },
        )
        .await
        .expect("R3-19: merge undo with case-only rename must NOT fail mid-way with StaleState");

        assert_eq!(h.run_git(&repo_dir, &["rev-parse", "HEAD"]), pre_oid);
        assert_eq!(
            fs::read_to_string(repo_dir.join("Foo.txt")).expect("Foo.txt restored"),
            "case-content-v1\n"
        );
        // 核验目录条目实际大小写名称确为 Foo.txt
        let entry_names: Vec<String> = fs::read_dir(&repo_dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entry_names.iter().any(|n| n == "Foo.txt"),
            "R3-19: restored filename casing must be Foo.txt, got entries: {entry_names:?}"
        );
        let _ = repo_close_in_state(&h.state, snap0.repo_id).await;
    });
}
