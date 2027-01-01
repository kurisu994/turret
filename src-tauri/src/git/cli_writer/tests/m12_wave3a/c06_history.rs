//! c06 回归测试：History 分离头 Checkout、从历史提交建分支、Revert（成功 / 合并提交 mainline / noCommit / 冲突 continue & abort）、
//! Reset（Soft / Mixed / Hard / 过期 HEAD 或版本拒写零写入）

use super::*;
use crate::ipc::{
    BranchCreateRequest, CheckoutRefRequest, RefSelectionIntent, ResetCommitRequest, ResetMode,
    RevertAbortRequest, RevertCommitRequest, RevertContinueRequest,
};

#[test]
fn c06_history_checkout_detached_and_create_branch_from_commit_oid() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c06-checkout-branch", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("tracked.txt", b"commit 2 content\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: commit 2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        assert_ne!(c1_oid, c2_oid);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-co-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (_handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 通过既有 repo_checkout_ref 传入历史 Commit OID 实现分离头检出
        let co_resp = crate::commands::repo_checkout_ref_in_state(
            &app_state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: c1_oid.clone(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-c06-checkout-oid".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
        )
        .await
        .expect("detached checkout by commit OID should succeed");
        assert_eq!(co_resp.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(co_resp.snapshot.head_branch, None);
        assert_eq!(co_resp.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
        assert_eq!(repo.read_file("tracked.txt"), b"base line\n");

        // 2. 通过既有 repo_branch_create 从历史提交 OID 创建分支（不检出）
        let br_no_co = crate::commands::repo_branch_create_in_state(
            &app_state,
            BranchCreateRequest {
                repo_id: snap0.repo_id.clone(),
                name: "from-c1-stay".to_string(),
                start_point: Some(c1_oid.clone()),
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-c06-branch-c1-stay".to_string(),
                expected_state_version: co_resp.snapshot.state_version,
            },
        )
        .await
        .expect("create branch from commit OID without checkout");
        assert_eq!(
            repo.git_stdout(&["rev-parse", "refs/heads/from-c1-stay"])
                .trim(),
            c1_oid
        );
        assert_eq!(br_no_co.snapshot.head_kind, HeadKind::Detached);

        // 3. 从历史提交 OID 创建分支并立即检出
        let br_co = crate::commands::repo_branch_create_in_state(
            &app_state,
            BranchCreateRequest {
                repo_id: snap0.repo_id.clone(),
                name: "from-c2-switch".to_string(),
                start_point: Some(c2_oid.clone()),
                checkout_after_create: true,
                track_upstream: false,
                operation_id: "op-c06-branch-c2-switch".to_string(),
                expected_state_version: br_no_co.snapshot.state_version,
            },
        )
        .await
        .expect("create and checkout branch from commit OID");
        assert_eq!(br_co.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(br_co.snapshot.head_branch.as_deref(), Some("from-c2-switch"));
        assert_eq!(br_co.snapshot.head_oid.as_deref(), Some(c2_oid.as_str()));
        assert_eq!(repo.read_file("tracked.txt"), b"commit 2 content\n");
    });
}

#[test]
fn c06_revert_commit_clean_merge_mainline_no_commit_and_stale_head() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-c06-revert-clean", true);
        repo.write_file("feature.txt", b"feature v1\n");
        repo.git_ok(&["add", "feature.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add feature file"]);
        let feat_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 构造合并提交（mainline 校验）
        repo.git_ok(&["checkout", "-b", "side"]);
        repo.write_file("side.txt", b"side branch payload\n");
        repo.git_ok(&["add", "side.txt"]);
        repo.git_ok(&["commit", "-m", "feat: side work"]);
        repo.git_ok(&["checkout", "main"]);
        repo.write_file("main_only.txt", b"main branch payload\n");
        repo.git_ok(&["add", "main_only.txt"]);
        repo.git_ok(&["commit", "-m", "feat: main work"]);
        repo.git_ok(&["merge", "--no-ff", "side", "-m", "merge: side into main"]);
        let merge_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-rev-data");
        let app_state = crate::AppState::with_data_dir(data_dir.path());
        app_state
            .repo_manager
            .set_git_env_overrides(repo.isolated_git_envs());

        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 过期 expectedHeadOid 必拒写且零写入
        let stale_err = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: feat_oid.clone(),
                expected_head_oid: feat_oid.clone(), // 与当前 merge_oid 不符
                mainline: None,
                no_commit: false,
                operation_id: "op-c06-rev-stale-head".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect_err("stale expectedHeadOid must fail");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), merge_oid);

        // 2. 合并提交未提供 mainline 必须拒绝（使用前序失败重扫后的最新 state_version）
        let snap_after_stale = handle.latest_snapshot();
        let no_ml_err = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap_after_stale.repo_id.clone(),
                target_commit_oid: merge_oid.clone(),
                expected_head_oid: merge_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-c06-rev-merge-no-ml".to_string(),
                expected_state_version: snap_after_stale.state_version,
            },
        )
        .await
        .expect_err("reverting merge commit without mainline must fail");
        assert_eq!(no_ml_err.code, AppErrorCode::InvalidInput);
        assert!(no_ml_err.message.contains("mainline"));

        // 3. 合并提交指定 mainline=1 成功 Revert（撤销 side.txt，保留 main_only.txt）
        let snap_before_ml1 = handle.latest_snapshot();
        let rev_merge = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap_before_ml1.repo_id.clone(),
                target_commit_oid: merge_oid.clone(),
                expected_head_oid: merge_oid.clone(),
                mainline: Some(1),
                no_commit: false,
                operation_id: "op-c06-rev-merge-ml1".to_string(),
                expected_state_version: snap_before_ml1.state_version,
            },
        )
        .await
        .expect("reverting merge commit with mainline=1 should succeed");
        assert!(!rev_merge.has_conflicts);
        let after_merge_rev_oid = rev_merge
            .created_commit_oid
            .clone()
            .expect("created revert commit oid");
        assert_ne!(after_merge_rev_oid, merge_oid);
        assert!(!repo.path().join("side.txt").exists());
        assert!(repo.path().join("main_only.txt").exists());

        // 4. 普通提交使用 noCommit=true：仅写入暂存区/工作区，不移动 HEAD
        let rev_no_commit = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: feat_oid,
                expected_head_oid: after_merge_rev_oid.clone(),
                mainline: None,
                no_commit: true,
                operation_id: "op-c06-rev-no-commit".to_string(),
                expected_state_version: rev_merge.snapshot.state_version,
            },
        )
        .await
        .expect("revert --no-commit should succeed");
        assert!(!rev_no_commit.has_conflicts);
        assert!(rev_no_commit.created_commit_oid.is_none());
        assert_eq!(
            rev_no_commit.snapshot.head_oid.as_deref(),
            Some(after_merge_rev_oid.as_str())
        );
        assert!(!repo.path().join("feature.txt").exists());
        assert!(rev_no_commit.snapshot.allowed_actions.has_staged_changes);
    });
}

#[test]
fn c06_revert_conflict_supports_continue_and_abort_in_independent_repos() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 构造共享起态辅助函数：c1 写入 line-a，c2 修改为 line-b，c3 修改为 line-c；revert c2 必冲突
        let setup_conflict_repo = |prefix: &str| {
            let repo = TempGitRepo::new(prefix, true);
            repo.write_file("tracked.txt", b"line-a\n");
            repo.git_ok(&["add", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c1"]);
            repo.write_file("tracked.txt", b"line-b\n");
            repo.git_ok(&["add", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c2"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            repo.write_file("tracked.txt", b"line-c\n");
            repo.git_ok(&["add", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "feat: c3"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            (repo, c2_oid, c3_oid)
        };

        // 独立副本 A：冲突 -> 未解决 continue 被拒 -> 解决暂存 -> continue 成功
        {
            let (repo, c2_oid, c3_oid) = setup_conflict_repo("turret-m12-c06-rev-cont");
            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-rev-cont-data");
            let app_state = crate::AppState::with_data_dir(data_dir.path());
            app_state
                .repo_manager
                .set_git_env_overrides(repo.isolated_git_envs());

            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo A");

            // 非 Reverting 状态下调用 continue / abort 必须拒绝
            let not_reverting_err = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap0.repo_id.clone(),
                    operation_id: "op-c06-not-rev".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: None,
                },
            )
            .await
            .expect_err("continue outside Reverting must fail");
            assert_eq!(not_reverting_err.code, AppErrorCode::InvalidInput);

            let snap_before_conflict = handle.latest_snapshot();
            let conflict_resp = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap_before_conflict.repo_id.clone(),
                    target_commit_oid: c2_oid,
                    expected_head_oid: c3_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-c06-rev-conflict-a".to_string(),
                    expected_state_version: snap_before_conflict.state_version,
                },
            )
            .await
            .expect("conflicting revert should return structured conflict response");
            assert!(conflict_resp.has_conflicts);
            assert!(conflict_resp.created_commit_oid.is_none());
            assert_eq!(
                conflict_resp.snapshot.operation_kind,
                RepoOperationKind::Reverting
            );
            assert!(conflict_resp.snapshot.conflict_count > 0);
            assert!(conflict_resp.snapshot.allowed_actions.can_abort_operation);
            assert!(!conflict_resp.snapshot.allowed_actions.can_continue_operation);

            // 未解决冲突时调用 continue 必须报 RepoConflict
            let blocked_cont = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap0.repo_id.clone(),
                    operation_id: "op-c06-rev-cont-blocked".to_string(),
                    expected_state_version: conflict_resp.snapshot.state_version,
                    expected_index_version: None,
                },
            )
            .await
            .expect_err("continue while unresolved conflicts exist must fail");
            assert_eq!(blocked_cont.code, AppErrorCode::RepoConflict);

            // 手动解决冲突并暂存，随后调用 repo_revert_continue 完成反向提交（非交互 GIT_EDITOR=true）
            repo.write_file("tracked.txt", b"resolved-after-revert\n");
            repo.git_ok(&["add", "tracked.txt"]);
            let snap_resolved = handle.refresh_snapshot(None).await.expect("refresh resolved");
            assert_eq!(snap_resolved.operation_kind, RepoOperationKind::Reverting);
            assert_eq!(snap_resolved.conflict_count, 0);
            assert!(snap_resolved.allowed_actions.can_continue_operation);

            let cont_ok = crate::commands::repo_revert_continue_in_state(
                &app_state,
                RevertContinueRequest {
                    repo_id: snap_resolved.repo_id.clone(),
                    operation_id: "op-c06-rev-cont-ok".to_string(),
                    expected_state_version: snap_resolved.state_version,
                    expected_index_version: Some(snap_resolved.index_version),
                },
            )
            .await
            .expect("revert continue should succeed cleanly without spawning editor");
            assert!(!cont_ok.has_conflicts);
            let new_oid = cont_ok.created_commit_oid.expect("revert continue commit oid");
            assert_ne!(new_oid, c3_oid);
            assert_eq!(cont_ok.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(cont_ok.snapshot.conflict_count, 0);
            assert_eq!(repo.read_file("tracked.txt"), b"resolved-after-revert\n");
        }

        // 独立副本 B：冲突 -> abort 彻底恢复清晰状态
        {
            let (repo, c2_oid, c3_oid) = setup_conflict_repo("turret-m12-c06-rev-abort");
            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-rev-abort-data");
            let app_state = crate::AppState::with_data_dir(data_dir.path());
            app_state
                .repo_manager
                .set_git_env_overrides(repo.isolated_git_envs());

            let (_handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo B");

            let conflict_resp = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c2_oid,
                    expected_head_oid: c3_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-c06-rev-conflict-b".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("conflict revert B");
            assert!(conflict_resp.has_conflicts);
            assert_eq!(
                conflict_resp.snapshot.operation_kind,
                RepoOperationKind::Reverting
            );

            let abort_ok = crate::commands::repo_revert_abort_in_state(
                &app_state,
                RevertAbortRequest {
                    repo_id: snap0.repo_id.clone(),
                    operation_id: "op-c06-rev-abort-ok".to_string(),
                    expected_state_version: conflict_resp.snapshot.state_version,
                    expected_index_version: Some(conflict_resp.snapshot.index_version),
                },
            )
            .await
            .expect("revert abort should restore clean state");
            assert!(!abort_ok.has_conflicts);
            assert!(abort_ok.created_commit_oid.is_none());
            assert_eq!(abort_ok.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(abort_ok.snapshot.conflict_count, 0);
            assert_eq!(abort_ok.snapshot.head_oid.as_deref(), Some(c3_oid.as_str()));
            assert_eq!(repo.read_file("tracked.txt"), b"line-c\n");
        }
    });
}

#[test]
fn c06_reset_commit_soft_mixed_hard_and_stale_guards() {
    let rt = build_test_rt();
    rt.block_on(async {
        let setup_two_commits = |prefix: &str| {
            let repo = TempGitRepo::new(prefix, true);
            let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            repo.write_file("tracked.txt", b"commit-2-data\n");
            repo.git_ok(&["add", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "feat: commit 2"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            (repo, c1_oid, c2_oid)
        };

        // 1. Soft Reset：仅移动 HEAD 至 c1，Index 与工作区均保留 c2 内容
        {
            let (repo, c1_oid, c2_oid) = setup_two_commits("turret-m12-c06-reset-soft");
            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-reset-soft-data");
            let app_state = crate::AppState::with_data_dir(data_dir.path());
            app_state
                .repo_manager
                .set_git_env_overrides(repo.isolated_git_envs());
            let (_handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open soft repo");

            let resp = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Soft,
                    expected_head_oid: c2_oid.clone(),
                    operation_id: "op-c06-reset-soft".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
            )
            .await
            .expect("soft reset should succeed");
            assert_eq!(resp.previous_head_oid, c2_oid);
            assert_eq!(resp.new_head_oid, c1_oid);
            assert_eq!(resp.mode, ResetMode::Soft);
            assert_eq!(resp.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
            assert_eq!(repo.read_file("tracked.txt"), b"commit-2-data\n");
            let index_blob = repo.git_stdout(&["cat-file", "-p", ":tracked.txt"]);
            assert_eq!(index_blob, "commit-2-data\n");
            assert!(resp.snapshot.allowed_actions.has_staged_changes);
        }

        // 2. Mixed Reset：同步 HEAD 与 Index 至 c1，保留工作区 c2 内容
        {
            let (repo, c1_oid, c2_oid) = setup_two_commits("turret-m12-c06-reset-mixed");
            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-reset-mixed-data");
            let app_state = crate::AppState::with_data_dir(data_dir.path());
            app_state
                .repo_manager
                .set_git_env_overrides(repo.isolated_git_envs());
            let (_handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open mixed repo");

            let resp = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Mixed,
                    expected_head_oid: c2_oid.clone(),
                    operation_id: "op-c06-reset-mixed".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
            )
            .await
            .expect("mixed reset should succeed");
            assert_eq!(resp.mode, ResetMode::Mixed);
            assert_eq!(resp.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
            assert_eq!(repo.read_file("tracked.txt"), b"commit-2-data\n");
            let index_blob = repo.git_stdout(&["cat-file", "-p", ":tracked.txt"]);
            assert_eq!(index_blob, "base line\n");
            assert!(!resp.snapshot.allowed_actions.has_staged_changes);
        }

        // 3. Hard Reset 与过期 expectedHeadOid / 过期版本拒写零写入验证
        {
            let (repo, c1_oid, c2_oid) = setup_two_commits("turret-m12-c06-reset-hard");
            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-c06-reset-hard-data");
            let app_state = crate::AppState::with_data_dir(data_dir.path());
            app_state
                .repo_manager
                .set_git_env_overrides(repo.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open hard repo");

            // 过期 expectedHeadOid 必拒写且零写入
            let stale_head_err = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Hard,
                    expected_head_oid: c1_oid.clone(), // 错误 HEAD
                    operation_id: "op-c06-reset-stale-head".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
            )
            .await
            .expect_err("stale expectedHeadOid must reject reset");
            assert_eq!(stale_head_err.code, AppErrorCode::StaleState);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);
            assert_eq!(repo.read_file("tracked.txt"), b"commit-2-data\n");

            // 过期版本号必拒写且零写入
            let snap_after_stale_head = handle.latest_snapshot();
            let stale_ver_err = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap_after_stale_head.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Hard,
                    expected_head_oid: c2_oid.clone(),
                    operation_id: "op-c06-reset-stale-ver".to_string(),
                    expected_state_version: snap_after_stale_head.state_version + 99,
                    expected_index_version: snap_after_stale_head.index_version,
                },
            )
            .await
            .expect_err("stale expectedStateVersion must reject reset");
            assert_eq!(stale_ver_err.code, AppErrorCode::StaleState);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);
            assert_eq!(repo.read_file("tracked.txt"), b"commit-2-data\n");

            // 正确参数执行 Hard Reset：同步 HEAD、Index 与工作区至 c1
            let snap_before_hard = handle.latest_snapshot();
            let resp = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap_before_hard.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Hard,
                    expected_head_oid: c2_oid.clone(),
                    operation_id: "op-c06-reset-hard-ok".to_string(),
                    expected_state_version: snap_before_hard.state_version,
                    expected_index_version: snap_before_hard.index_version,
                },
            )
            .await
            .expect("hard reset should succeed");
            assert_eq!(resp.mode, ResetMode::Hard);
            assert_eq!(resp.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c1_oid);
            assert_eq!(repo.read_file("tracked.txt"), b"base line\n");
            let index_blob = repo.git_stdout(&["cat-file", "-p", ":tracked.txt"]);
            assert_eq!(index_blob, "base line\n");
            assert!(resp.snapshot.files.is_empty());
        }
    });
}
