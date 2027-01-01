//! c06 深度安全加固回归测试：
//! 覆盖 W3A-P0-03、W3A-P0-04、W3A-P0-05、W3A-P0-06、W3A-P1-07、W3A-P1-09 与 W3A-P2-02（Detached Reset、D0 诱饵与双向烟雾 IPC）

use super::*;
use crate::ipc::{
    CheckoutRefRequest, RefSelectionIntent, ResetCommitRequest, ResetMode, RevertCommitRequest,
};

#[test]
fn c06_p0_03_nocommit_revert_rejects_dirty_index_and_worktree_preserving_staged_bytes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c06-p003", true);
        repo.write_file("tracked.txt", b"v1\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: v1"]);
        let v1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("tracked.txt", b"v2\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: v2"]);
        let v2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c06-p003-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 已有独立暂存新文件 notes.txt，尝试执行 noCommit=true Revert -> 必须拒绝保护暂存内容
        repo.write_file("notes.txt", b"important staged note\n");
        repo.git_ok(&["add", "notes.txt"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let before_truth =
            readonly_git_truth_probe(&repo.env_state, repo.path(), &repo.isolated_git_envs());

        let dirty_idx_err = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: v1_oid.clone(),
                expected_head_oid: v2_oid.clone(),
                mainline: None,
                no_commit: true,
                operation_id: "op-p003-dirty-idx".to_string(),
                expected_state_version: snap1.state_version,
            },
        )
        .await
        .expect_err("noCommit revert MUST reject dirty index to prevent Abort data loss");
        assert_eq!(dirty_idx_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            dirty_idx_err.details.as_ref().expect("details")["reason"],
            "dirty_index_blocks_revert"
        );
        let after_truth =
            readonly_git_truth_probe(&repo.env_state, repo.path(), &repo.isolated_git_envs());
        assert_eq!(before_truth, after_truth, "dirty index & worktree must be untouched");
        assert_eq!(repo.read_file("notes.txt"), b"important staged note\n");

        // 2. 撤暂存后仅留已跟踪未暂存修改 -> 同样必须拒绝发起 Revert
        repo.git_ok(&["reset", "HEAD", "--", "notes.txt"]);
        fs::remove_file(repo.path().join("notes.txt")).expect("remove notes.txt");
        repo.write_file("tracked.txt", b"local unstaged edit\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let dirty_wt_err = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap2.repo_id.clone(),
                target_commit_oid: v1_oid,
                expected_head_oid: v2_oid,
                mainline: None,
                no_commit: true,
                operation_id: "op-p003-dirty-wt".to_string(),
                expected_state_version: snap2.state_version,
            },
        )
        .await
        .expect_err("revert MUST reject dirty tracked worktree");
        assert_eq!(dirty_wt_err.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file("tracked.txt"), b"local unstaged edit\n");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c06_p0_04_hard_reset_protects_post_confirm_same_len_edits_missing_cache_and_untracked_ignored() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c06-p004", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file(".gitignore", b"secret.ign\n");
        repo.write_file("tracked.txt", b"commit-2-aaaa\n");
        repo.write_file("future_u.txt", b"tracked in c2\n");
        repo.write_file("secret.ign", b"tracked in c2 before rm\n");
        repo.git_ok(&["add", "-f", ".gitignore", "tracked.txt", "future_u.txt", "secret.ign"]);
        repo.git_ok(&["commit", "-m", "feat: c2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // c3 删除 future_u.txt 与 secret.ign
        repo.git_ok(&["rm", "future_u.txt", "secret.ign"]);
        repo.git_ok(&["commit", "-m", "feat: c3 remove files"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c06-p004-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap_clean) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 干净快照确认 Hard Reset 后，外部编辑器立刻用**完全相同长度**覆写 tracked.txt（watcher 未刷新、HEAD/Index/版本均未变）
        repo.write_file("tracked.txt", b"edited-2-ZZZZ\n");
        let post_edit_err = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_clean.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-p004-same-len-edit".to_string(),
                expected_state_version: snap_clean.state_version,
                expected_index_version: snap_clean.index_version,
            },
        )
        .await
        .expect_err("hard reset MUST catch post-confirm same-length worktree edit");
        assert_eq!(post_edit_err.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file("tracked.txt"),
            b"edited-2-ZZZZ\n",
            "newly saved worktree edit MUST NOT be overwritten"
        );
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);

        // 2. 确认前已有修改的 tracked.txt，刷新快照后外部再改内容 -> 必须拦截；清空指纹缓存模拟超上限大仓 -> 必须 fail-closed 拒绝
        let snap_dirty = handle.refresh_snapshot(None).await.expect("refresh dirty");
        repo.write_file("tracked.txt", b"edited-3-YYYY\n");
        let dirty_drifted_err = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_dirty.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-p004-dirty-drifted".to_string(),
                expected_state_version: snap_dirty.state_version,
                expected_index_version: snap_dirty.index_version,
            },
        )
        .await
        .expect_err("hard reset must reject dirty file modified again after confirm");
        assert_eq!(dirty_drifted_err.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("tracked.txt"), b"edited-3-YYYY\n");

        let snap_dirty2 = handle.refresh_snapshot(None).await.expect("refresh dirty 2");
        handle.clear_published_worktree_targets_for_test();
        let unverified_err = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_dirty2.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-p004-unverifiable".to_string(),
                expected_state_version: snap_dirty2.state_version,
                expected_index_version: snap_dirty2.index_version,
            },
        )
        .await
        .expect_err("hard reset must fail-closed when worktree baseline fingerprint is unavailable");
        assert_eq!(unverified_err.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("tracked.txt"), b"edited-3-YYYY\n");

        // 3. 目标提交 c2 包含当前由未跟踪文件 `future_u.txt` 或被忽略文件 `secret.ign` 占据的路径 -> 必须拒写保护！
        repo.git_ok(&["checkout", "HEAD", "--", "tracked.txt"]);
        repo.write_file("future_u.txt", b"precious untracked file\n");
        let snap_u = handle.refresh_snapshot(None).await.expect("refresh u");
        let untracked_err = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_u.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-p004-untracked-collision".to_string(),
                expected_state_version: snap_u.state_version,
                expected_index_version: snap_u.index_version,
            },
        )
        .await
        .expect_err("hard reset must protect untracked file colliding with target tree");
        assert_eq!(untracked_err.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file("future_u.txt"), b"precious untracked file\n");

        fs::remove_file(repo.path().join("future_u.txt")).expect("remove future_u.txt");
        repo.write_file("secret.ign", b"precious ignored file\n");
        let snap_i = handle.refresh_snapshot(None).await.expect("refresh i");
        let ignored_err = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap_i.repo_id.clone(),
                target_commit_oid: c2_oid,
                mode: ResetMode::Hard,
                expected_head_oid: c3_oid,
                operation_id: "op-p004-ignored-collision".to_string(),
                expected_state_version: snap_i.state_version,
                expected_index_version: snap_i.index_version,
            },
        )
        .await
        .expect_err("hard reset must protect ignored file colliding with target tree");
        assert_eq!(ignored_err.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file("secret.ign"), b"precious ignored file\n");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c06_p0_05_pre_spawn_barrier_blocks_same_oid_branch_switch_and_external_stage() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c06-p005", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("tracked.txt", b"commit 2\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c06-p005-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. Reset 临写前窗口内，外部进程切换到指向**完全相同 OID**的另一分支 `other` -> pre_spawn_check 必须拦截，绝不重置错误分支！
        let repo_p = repo.path().to_path_buf();
        let env_h = repo.env_state.clone();
        let envs_h = repo.isolated_git_envs();
        let token = handle.session_token();
        let reset_err = reset_commit_with_before_spawn_hook(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-p005-reset-branch-drift".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(Box::new(move || {
                let out = build_isolated_test_git_cmd(
                    &env_h,
                    &repo_p,
                    &["checkout", "-b", "other"],
                    &envs_h,
                )
                .output()
                .expect("external checkout -b other");
                assert!(out.status.success());
            })),
        )
        .await
        .expect_err("pre_spawn_check must block Reset when branch switched to same OID");
        assert_eq!(reset_err.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.git_stdout(&["rev-parse", "refs/heads/other"]).trim(),
            c2_oid,
            "branch 'other' MUST NOT be reset"
        );
        assert_eq!(
            repo.git_stdout(&["rev-parse", "refs/heads/main"]).trim(),
            c2_oid,
            "branch 'main' MUST remain at c2"
        );

        // 2. Revert 临写前窗口内，外部进程暂存新文件 -> pre_spawn_check 必须拦截，暂存内容完整保留！
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let repo_p2 = repo.path().to_path_buf();
        let env_h2 = repo.env_state.clone();
        let envs_h2 = repo.isolated_git_envs();
        let rev_err = revert_commit_with_before_spawn_hook(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c2_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-p005-rev-stage-drift".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
            Some(Box::new(move || {
                fs::write(repo_p2.join("late_staged.txt"), b"staged in race window\n")
                    .expect("write late_staged.txt");
                let out = build_isolated_test_git_cmd(
                    &env_h2,
                    &repo_p2,
                    &["add", "late_staged.txt"],
                    &envs_h2,
                )
                .output()
                .expect("external git add");
                assert!(out.status.success());
            })),
        )
        .await
        .expect_err("pre_spawn_check must block Revert when index changed right before spawn");
        assert_eq!(rev_err.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.git_stdout(&["cat-file", "-p", ":late_staged.txt"]),
            "staged in race window\n"
        );
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c06_p0_06_hard_reset_never_recurses_into_submodules_when_submodule_recurse_enabled() {
    let rt = build_test_rt();
    rt.block_on(async {
        let sub_repo = TempGitRepo::new("turret-m12-c06-sub", true);
        sub_repo.write_file("sub.txt", b"sub v1\n");
        sub_repo.git_ok(&["add", "sub.txt"]);
        sub_repo.git_ok(&["commit", "-m", "feat: sub v1"]);
        let sub_v1 = sub_repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let parent = TempGitRepo::new("turret-m12-c06-parent", true);
        let sub_url = sub_repo.path().to_string_lossy().into_owned();
        parent.git_ok(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_url,
            "libs/sub",
        ]);
        parent.git_ok(&["commit", "-m", "feat: add submodule at v1"]);
        let parent_c1 = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 推进子模块到 v2 并在父仓提交 gitlink 更新
        let sub_in_parent = parent.path().join("libs").join("sub");
        fs::write(sub_in_parent.join("sub.txt"), b"sub v2\n").expect("write sub v2");
        let run_in_sub = |args: &[&str]| {
            let out = build_isolated_test_git_cmd(
                &parent.env_state,
                &sub_in_parent,
                args,
                &parent.isolated_git_envs(),
            )
            .output()
            .expect("git in submodule");
            assert!(
                out.status.success(),
                "git {args:?} in submodule failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run_in_sub(&["add", "sub.txt"]);
        run_in_sub(&["commit", "-m", "feat: sub v2"]);
        let sub_v2 = run_in_sub(&["rev-parse", "HEAD"]);
        assert_ne!(sub_v1, sub_v2);

        parent.git_ok(&["add", "libs/sub"]);
        parent.git_ok(&["commit", "-m", "feat: bump submodule to v2"]);
        let parent_c2 = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 启用 submodule.recurse=true，并在子模块工作区留下未提交本地修改！
        parent.git_ok(&["config", "--local", "submodule.recurse", "true"]);
        fs::write(sub_in_parent.join("sub.txt"), b"sub dirty uncommitted work\n")
            .expect("write sub dirty");
        let sub_stage_before = run_in_sub(&["ls-files", "--stage"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c06-p006-d0");
        let app_state = d0.create_app_state(parent.isolated_git_envs());
        let (_handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(parent.path(), None)
            .await
            .expect("open parent repo");

        let resp = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: parent_c1.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: parent_c2,
                operation_id: "op-p006-hard-reset-no-sub-recurse".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("parent hard reset should succeed without recursing into submodule");

        assert_eq!(resp.new_head_oid, parent_c1);
        assert_eq!(parent.git_stdout(&["rev-parse", "HEAD"]).trim(), parent_c1);
        // 子模块 HEAD、Index 和未提交本地工作区字节必须 100% 保持不变！
        assert_eq!(
            run_in_sub(&["rev-parse", "HEAD"]),
            sub_v2,
            "submodule HEAD MUST NOT be reset by parent Hard Reset"
        );
        assert_eq!(run_in_sub(&["ls-files", "--stage"]), sub_stage_before);
        assert_eq!(
            fs::read(sub_in_parent.join("sub.txt")).expect("read sub.txt"),
            b"sub dirty uncommitted work\n",
            "submodule uncommitted edits MUST remain intact"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn c06_p1_07_09_revert_hook_error_vs_conflict_post_commit_oid_detached_reset_and_smoke() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c06-p1-hooks", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("feat.txt", b"feat v1\n");
        repo.git_ok(&["add", "feat.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add feat.txt"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-c06-p1-hooks-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. W3A-P1-07：prepare-commit-msg Hook 拒绝 Revert 时，绝不可包装成 has_conflicts=true，必须返回 HookFailed！
        let hooks_dir = handle.common_dir().join("hooks");
        fs::create_dir_all(&hooks_dir).expect("create hooks dir");
        let prepare_msg_hook = hooks_dir.join("prepare-commit-msg");
        fs::write(
            &prepare_msg_hook,
            "#!/bin/sh\necho \"prepare-commit-msg hook denied revert\" >&2\nexit 1\n",
        )
        .expect("write prepare-commit-msg hook");
        platform::set_executable_permissions(&prepare_msg_hook).expect("chmod prepare-commit-msg");

        let hook_err = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c2_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-p107-rev-hook-fail".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect_err("prepare-commit-msg hook rejection during revert MUST return HookFailed error");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);
        fs::remove_file(&prepare_msg_hook).expect("remove prepare-commit-msg hook");
        if handle.git_dir().join("REVERT_HEAD").exists() {
            repo.git_ok(&["revert", "--abort"]);
        } else {
            repo.git_ok(&["reset", "--hard", "HEAD"]);
        }

        // 2. W3A-P1-09：post-commit Hook 额外创建跟进提交移动 HEAD 时，createdCommitOid 仍必须精确指向 Revert 提交而非 Hook 提交！
        let post_commit_hook = handle.common_dir().join("hooks").join("post-commit");
        fs::write(
            &post_commit_hook,
            "#!/bin/sh\nif [ -n \"$TURRET_REV_HOOK_MOVED\" ]; then exit 0; fi\nTURRET_REV_HOOK_MOVED=1 git commit --allow-empty --no-verify -m \"post-commit followup\" >/dev/null 2>&1\n",
        )
        .expect("write post-commit hook");
        platform::set_executable_permissions(&post_commit_hook).expect("chmod post-commit");

        let snap_before_rev = handle.refresh_snapshot(None).await.expect("refresh before rev");
        let rev_ok = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap_before_rev.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c2_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-p109-rev-post-commit".to_string(),
                expected_state_version: snap_before_rev.state_version,
            },
        )
        .await
        .expect("revert with post-commit hook should succeed");
        fs::remove_file(&post_commit_hook).expect("remove post-commit hook");

        let created_rev_oid = rev_ok
            .created_commit_oid
            .clone()
            .expect("created revert commit oid");
        let latest_head_oid = rev_ok.snapshot.head_oid.clone().expect("latest head oid");
        assert_ne!(
            created_rev_oid, latest_head_oid,
            "createdCommitOid must point to the revert commit, NOT the followup post-commit hook commit"
        );
        let created_subject = repo.git_stdout(&["log", "-n", "1", "--format=%s", &created_rev_oid]);
        let head_subject = repo.git_stdout(&["log", "-n", "1", "--format=%s", &latest_head_oid]);
        assert!(created_subject.contains("Revert"));
        assert_eq!(head_subject.trim(), "post-commit followup");

        // 3. W3A-P2-02：Detached HEAD 下执行 Reset（Soft / Mixed / Hard）且绝不误移动 main 分支！
        let main_oid_before = repo
            .git_stdout(&["rev-parse", "refs/heads/main"])
            .trim()
            .to_string();
        let co_resp = crate::commands::repo_checkout_ref_in_state(
            &app_state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: c2_oid.clone(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-detached-co".to_string(),
                expected_state_version: rev_ok.snapshot.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect("detached checkout");
        assert_eq!(co_resp.snapshot.head_kind, HeadKind::Detached);

        let detached_reset = crate::desktop::dispatch_ipc_smoke_in_state(
            &app_state,
            "repo_reset_commit",
            serde_json::json!({
                "request": {
                    "repoId": snap0.repo_id,
                    "targetCommitOid": c1_oid,
                    "mode": "Hard",
                    "expectedHeadOid": c2_oid,
                    "operationId": "op-smoke-detached-reset",
                    "expectedStateVersion": co_resp.snapshot.state_version,
                    "expectedIndexVersion": co_resp.snapshot.index_version,
                }
            }),
            Some(d0.active_dir.clone()),
        )
        .await
        .expect("smoke detached hard reset");
        assert_eq!(detached_reset["newHeadOid"], c1_oid);
        assert_eq!(detached_reset["snapshot"]["headKind"], "Detached");
        assert_eq!(
            repo.git_stdout(&["rev-parse", "refs/heads/main"]).trim(),
            main_oid_before,
            "Detached Hard Reset MUST NOT move refs/heads/main"
        );

        d0.assert_decoy_untouched();
    });
}
