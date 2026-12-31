//! M1.2 Wave 3A 第 3/4 轮回归测试（c06 History Reset / Revert）：
//! - 第 3 轮：W3A-R2-P0-03、P0-04、P0-09、P0-10、P1-05、P1-06、P1-07；
//! - 第 4 轮：W3A-R3-P0-05、P1-16、P0-11、P1-03、P1-04、P1-05、P1-08、P1-09。
//!
//! 所有回归屏障均设于真实漏洞窗口并严守 D0 隔离与零新增平台 `#[cfg]` 约束！

use super::*;
use crate::env_fix::{set_next_post_spawn_fault_for_test, ProcessRunnerPostSpawnFault};
use crate::git::reader::WorktreeTargetFingerprint;
use crate::ipc::{
    ResetCommitRequest, ResetMode, RevertAbortRequest, RevertCommitRequest, RevertContinueRequest,
};
use std::io::Write;
use std::process::Stdio;
use std::sync::Mutex as StdMutex;

#[test]
fn r3_c06_p0_03_real_window_barriers_for_reset_revert_continue_and_abort() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c06-p003", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("tracked.txt", b"line-v1\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: v1"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("tracked.txt", b"line-v2\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: v2"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c06-p003-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1. Reset 真实漏洞窗口：在目标提交校验窗口（during_target_verify）切换到同 OID 的新分支 `other`，
        //    严禁重新采集新分支为基线！Soft / Mixed Reset 必须被拒绝，`other` 与 `main` 均原封不动！
        let rp1 = repo.path().to_path_buf();
        let env1 = repo.env_state.clone();
        let envs1 = repo.isolated_git_envs();
        let reset_err = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Soft,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-r3-p003-reset-real-window".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            ResetTestHooks {
                during_target_verify: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env1,
                        &rp1,
                        &["checkout", "-b", "other"],
                        &envs1,
                    )
                    .output()
                    .expect("external checkout -b other during target verify");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Reset MUST NOT rebase onto externally switched branch during target verify");
        assert_eq!(reset_err.code, AppErrorCode::StaleState);
        assert_eq!(repo.git_stdout(&["rev-parse", "refs/heads/other"]).trim(), c3_oid);
        assert_eq!(repo.git_stdout(&["rev-parse", "refs/heads/main"]).trim(), c3_oid);

        // 切回 main，测 2. Revert 真实漏洞窗口（原第 400->410 行）：
        // 干净检查通过后、受保护路径检查前，外部进程暂存 `notes.txt` -> 严禁把变化后的 Index 记为基线！
        repo.git_ok(&["checkout", "main"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let rp2 = repo.path().to_path_buf();
        let env2 = repo.env_state.clone();
        let envs2 = repo.isolated_git_envs();
        let revert_err = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c3_oid.clone(),
                mainline: None,
                no_commit: true,
                operation_id: "op-r3-p003-revert-real-window".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
            RevertTestHooks {
                after_clean_check_before_protected: Some(Box::new(move || {
                    fs::write(rp2.join("notes.txt"), b"unconfirmed staged note\n")
                        .expect("write notes.txt");
                    let out = build_isolated_test_git_cmd(
                        &env2,
                        &rp2,
                        &["add", "notes.txt"],
                        &envs2,
                    )
                    .output()
                    .expect("external git add notes.txt in real window");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Revert MUST NOT accept Index staged after clean check");
        assert_eq!(revert_err.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.git_stdout(&["cat-file", "-p", ":notes.txt"]),
            "unconfirmed staged note\n"
        );
        repo.git_ok(&["reset", "HEAD", "--", "notes.txt"]);
        fs::remove_file(repo.path().join("notes.txt")).expect("clean notes.txt");

        // 3. Revert Continue / Abort 绑定原 sequencer 身份：外部替换 REVERT_HEAD -> 均必须拦截！
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let conflict = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap2.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c3_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-r3-p003-make-conflict".to_string(),
                expected_state_version: snap2.state_version,
            },
        )
        .await
        .expect("conflict revert");
        assert!(conflict.has_conflicts);

        // 3a. Abort 前外部将 REVERT_HEAD 篡改为另一提交 c1 -> Abort 必须被 sequencer 终检拦截！
        let git_dir_for_abort = handle.git_dir().to_path_buf();
        let c1_for_tamper = c1_oid.clone();
        let abort_err = revert_abort_with_hooks(
            &handle,
            &token,
            RevertAbortRequest {
                repo_id: conflict.snapshot.repo_id.clone(),
                operation_id: "op-r3-p003-abort-seq-tamper".to_string(),
                expected_state_version: conflict.snapshot.state_version,
                expected_index_version: Some(conflict.snapshot.index_version),
            },
            None,
            RevertTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(
                        git_dir_for_abort.join("REVERT_HEAD"),
                        format!("{c1_for_tamper}\n"),
                    )
                    .expect("tamper REVERT_HEAD");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Revert Abort MUST reject changed REVERT_HEAD sequencer identity");
        assert_eq!(abort_err.code, AppErrorCode::StaleState);

        // 恢复原 REVERT_HEAD 并解决冲突，再测 Continue 时外部篡改 REVERT_HEAD -> 同样拦截！
        fs::write(handle.git_dir().join("REVERT_HEAD"), format!("{c2_oid}\n"))
            .expect("restore REVERT_HEAD");
        repo.write_file("tracked.txt", b"resolved\n");
        repo.git_ok(&["add", "tracked.txt"]);
        let snap_res = handle.refresh_snapshot(None).await.expect("refresh resolved");
        let git_dir_for_cont = handle.git_dir().to_path_buf();
        let c1_for_cont = c1_oid;
        let cont_err = revert_continue_with_hooks(
            &handle,
            &token,
            RevertContinueRequest {
                repo_id: snap_res.repo_id.clone(),
                operation_id: "op-r3-p003-cont-seq-tamper".to_string(),
                expected_state_version: snap_res.state_version,
                expected_index_version: Some(snap_res.index_version),
            },
            None,
            RevertTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(
                        git_dir_for_cont.join("REVERT_HEAD"),
                        format!("{c1_for_cont}\n"),
                    )
                    .expect("tamper REVERT_HEAD before continue");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Revert Continue MUST reject changed REVERT_HEAD sequencer identity");
        assert_eq!(cont_err.code, AppErrorCode::StaleState);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c06_p0_04_hard_reset_protects_unchanged_tracked_target_added_crlf_and_unverifiable_fp() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 0. 断言不可验证指纹一律拒绝（绝不接受 IoError==IoError 或缺失 content_digest）
        assert!(!reader::is_worktree_fingerprint_verifiable(
            &WorktreeTargetFingerprint::IoError,
            false
        ));
        assert!(!reader::is_worktree_fingerprint_verifiable(
            &WorktreeTargetFingerprint::Escaped,
            false
        ));
        assert!(!reader::is_worktree_fingerprint_verifiable(
            &WorktreeTargetFingerprint::Regular {
                len: 10,
                modified_nanos: Some(1),
                executable: false,
                identity: None,
                content_digest: None,
                xattrs_digest: None,
            },
            false
        ));
        assert!(!reader::is_worktree_fingerprint_verifiable(
            &WorktreeTargetFingerprint::Symlink {
                identity: None,
                target_bytes: None,
                xattrs_digest: None,
            },
            false
        ));

        let repo = TempGitRepo::new("turret-m12-r3-c06-p004", true);
        repo.write_file("only_in_c1.txt", b"restored when resetting to c1\n");
        repo.git_ok(&["add", "only_in_c1.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c1 with only_in_c1"]);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // c2 删除 only_in_c1.txt，但 README.md 在 c1 与 c2 之间完全相同！
        repo.git_ok(&["rm", "only_in_c1.txt"]);
        repo.write_file("tracked.txt", b"c2 tracked\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2 remove only_in_c1"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c06-p004-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1. 树间完全未变化的 tracked 文件 `README.md` 在最后屏障被编辑 -> Hard Reset 必须拦截保护！
        let rp1 = repo.path().to_path_buf();
        let err_unchanged = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r3-p004-unchanged-tracked".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(rp1.join("README.md"), b"# Edited at last barrier\n")
                        .expect("edit README.md");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Hard Reset MUST protect unchanged tracked file edited at last barrier");
        assert_eq!(err_unchanged.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("README.md"), b"# Edited at last barrier\n");
        repo.git_ok(&["checkout", "HEAD", "--", "README.md"]);

        // 2. 目标新增文件 `only_in_c1.txt` 在最后屏障前被外部新建同名未跟踪文件 -> Hard Reset 必须拦截保护！
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let rp2 = repo.path().to_path_buf();
        let err_added = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r3-p004-target-added".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(
                        rp2.join("only_in_c1.txt"),
                        b"precious new untracked colliding with target\n",
                    )
                    .expect("create only_in_c1.txt");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Hard Reset MUST protect untracked file created at target-added path");
        assert_eq!(err_added.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file("only_in_c1.txt"),
            b"precious new untracked colliding with target\n"
        );
        fs::remove_file(repo.path().join("only_in_c1.txt")).expect("clean only_in_c1.txt");

        // 3. `core.autocrlf=false` 且无 `.gitattributes` 文本属性时，把 LF 改成 CRLF 必须被识别为真实修改并拒写！
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        repo.write_file("tracked.txt", b"c2 tracked\r\n");
        let err_crlf = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap2.repo_id.clone(),
                target_commit_oid: c1_oid,
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid,
                operation_id: "op-r3-p004-crlf-no-attr".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST reject CRLF modification when core.autocrlf=false & no text attr");
        assert_eq!(err_crlf.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("tracked.txt"), b"c2 tracked\r\n");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c06_p0_09_hard_reset_blocks_gitlink_type_transitions_protecting_submodule_ignored_files() {
    let rt = build_test_rt();
    rt.block_on(async {
        let sub_repo = TempGitRepo::new("turret-m12-r3-c06-p009-sub", true);
        sub_repo.write_file(".gitignore", b"local.ign\n");
        sub_repo.write_file("sub.txt", b"sub base\n");
        sub_repo.git_ok(&["add", ".gitignore", "sub.txt"]);
        sub_repo.git_ok(&["commit", "-m", "feat: sub init"]);

        let parent = TempGitRepo::new("turret-m12-r3-c06-p009-parent", true);
        // 目标 A：`libs/sub` 是普通文件
        parent.write_file("libs/sub", b"plain file occupying libs/sub\n");
        parent.git_ok(&["add", "libs/sub"]);
        parent.git_ok(&["commit", "-m", "feat: plain file at libs/sub"]);
        let target_plain_file = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 目标 B：`libs/sub` 是普通目录树 `libs/sub/in_tree.txt`
        parent.git_ok(&["rm", "libs/sub"]);
        parent.write_file("libs/sub/in_tree.txt", b"plain dir file\n");
        parent.git_ok(&["add", "libs/sub/in_tree.txt"]);
        parent.git_ok(&["commit", "-m", "feat: plain dir at libs/sub"]);
        let target_plain_dir = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 目标 C：父目录 `libs` 变成普通文件
        parent.git_ok(&["rm", "-r", "libs"]);
        parent.write_file("libs", b"parent replaced by plain file\n");
        parent.git_ok(&["add", "libs"]);
        parent.git_ok(&["commit", "-m", "feat: plain file at libs"]);
        let target_parent_file = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // 当前 HEAD：将 `libs/sub` 添加为已初始化子模块，并在子模块内部放入被忽略的本地文件 `local.ign`！
        parent.git_ok(&["rm", "libs"]);
        let sub_url = sub_repo.path().to_string_lossy().into_owned();
        parent.git_ok(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_url,
            "libs/sub",
        ]);
        parent.git_ok(&["commit", "-m", "feat: add initialized submodule"]);
        let current_head = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let ignored_in_sub = parent.path().join("libs").join("sub").join("local.ign");
        fs::write(&ignored_in_sub, b"precious submodule ignored secret\n")
            .expect("write submodule local.ign");

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c06-p009-d0");
        let app_state = d0.create_app_state(parent.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(parent.path(), None)
            .await
            .expect("open parent");

        for (label, target_oid) in [
            ("gitlink-to-file", target_plain_file),
            ("gitlink-to-dir", target_plain_dir),
            ("parent-to-file", target_parent_file),
        ] {
            let snap = handle.refresh_snapshot(None).await.expect("refresh");
            let err = crate::commands::repo_reset_commit_in_state(
                &app_state,
                ResetCommitRequest {
                    repo_id: snap.repo_id.clone(),
                    target_commit_oid: target_oid,
                    mode: ResetMode::Hard,
                    expected_head_oid: current_head.clone(),
                    operation_id: format!("op-r3-p009-{label}"),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect_err(&format!("Hard Reset {label} MUST be blocked"));
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err.details.as_ref().expect("details")["reason"],
                "hard_reset_gitlink_type_transition_blocked"
            );
            assert_eq!(
                fs::read(&ignored_in_sub).expect("submodule local.ign must survive"),
                b"precious submodule ignored secret\n"
            );
        }

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c06_p0_10_p1_05_06_07_physical_repo_swap_corrupt_conflict_rescan_fail_and_fallback_oid() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c06-p010", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("corrupt.txt", b"line-a\n");
        repo.git_ok(&["add", "corrupt.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add corrupt.txt"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("corrupt.txt", b"line-b\n");
        repo.git_ok(&["add", "corrupt.txt"]);
        repo.git_ok(&["commit", "-m", "feat: modify corrupt.txt"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c06-p010-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1. W3A-R2-P0-10：同路径、同 HEAD、同 Index 的物理仓库目录互换 -> Soft Reset 必须被物理 FileIdentity 拦截！
        let swap_staging = ExclusiveTempDir::new_or_panic("turret-m12-r3-c06-swap-clone");
        let clone_copy = swap_staging.path().join("cloned-copy");
        let repo_src_str = repo.path().to_string_lossy().into_owned();
        let copy_dst_str = clone_copy.to_string_lossy().into_owned();
        let clone_out = build_isolated_test_git_cmd(
            &repo.env_state,
            swap_staging.path(),
            &["clone", "--no-hardlinks", "--template=", &repo_src_str, &copy_dst_str],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("clone identical copy");
        assert!(clone_out.status.success());

        let orig_path = repo.path().to_path_buf();
        let displaced_orig = swap_staging.path().join("displaced-orig");
        let displaced_for_hook = displaced_orig.clone();
        let copy_for_hook = clone_copy.clone();
        let orig_for_hook = orig_path.clone();

        let swap_err = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Soft,
                expected_head_oid: c3_oid.clone(),
                operation_id: "op-r3-p010-physical-swap".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    // 移走原物理目录并在完全相同的路径放入具有相同 HEAD & Index 的物理副本！
                    fs::rename(&orig_for_hook, &displaced_for_hook).expect("move orig away");
                    fs::rename(&copy_for_hook, &orig_for_hook).expect("place copy at same path");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Soft Reset MUST be blocked when physical repo at same path is swapped");
        assert_eq!(swap_err.code, AppErrorCode::StaleState);
        // 断言替换副本的 HEAD 未被 Reset，然后还原原仓目录
        let copy_head = build_isolated_test_git_cmd(
            &repo.env_state,
            &orig_path,
            &["rev-parse", "HEAD"],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("read swapped copy HEAD");
        assert_eq!(
            String::from_utf8_lossy(&copy_head.stdout).trim(),
            c3_oid,
            "swapped physical repo MUST NOT be modified"
        );
        fs::rename(&orig_path, &clone_copy).expect("move copy back");
        fs::rename(&displaced_orig, &orig_path).expect("restore original repo");

        // 2. W3A-R2-P1-05：冲突文件名为 `corrupt.txt` 时，Revert 必须返回结构化冲突 Ok 而非致命错误！
        let snap1 = handle.recover_snapshot(None).await.expect("recover snapshot");
        let rev_corrupt = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c3_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-r3-p105-revert-corrupt-name".to_string(),
                expected_state_version: snap1.state_version,
            },
        )
        .await
        .expect("Revert conflict on corrupt.txt MUST return Ok(has_conflicts=true)");
        assert!(rev_corrupt.has_conflicts);
        assert!(rev_corrupt.created_commit_oid.is_none());
        assert_eq!(rev_corrupt.snapshot.operation_kind, RepoOperationKind::Reverting);
        repo.git_ok(&["revert", "--abort"]);

        // 3. W3A-R2-P1-06：Revert 冲突 + 真实强制重扫失败 -> writeSucceeded 必须为 false、partialWrite 为 true，且绝不把旧快照 HEAD 放进 currentHeadOid！
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let displaced_for_rescan = swap_staging.path().join("displaced-rescan");
        let d_hook = displaced_for_rescan.clone();
        let o_hook = orig_path.clone();
        let conflict_rescan_err = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap2.repo_id.clone(),
                target_commit_oid: c2_oid,
                expected_head_oid: c3_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-r3-p106-rev-conflict-rescan-fail".to_string(),
                expected_state_version: snap2.state_version,
            },
            None,
            RevertTestHooks {
                post_rescan: Some(Box::new(move || {
                    fs::rename(&o_hook, &d_hook).expect("move repo to fail rescan");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("conflict revert with rescan failure must return enriched partial error");
        fs::rename(&displaced_for_rescan, &orig_path).expect("restore repo");

        let cr_details = conflict_rescan_err.details.as_ref().expect("details");
        assert_eq!(cr_details["writeSucceeded"], false);
        assert_eq!(cr_details["partialWrite"], true);
        assert_eq!(cr_details["writeOutcomeStatus"], "partial_with_conflicts");
        assert_eq!(cr_details["lastKnownSnapshotHeadOid"], c3_oid);
        assert!(
            cr_details["knownOutcome"].get("currentHeadOid").is_none(),
            "MUST NOT report stale fallback snapshot HEAD as currentHeadOid"
        );
        repo.git_ok(&["revert", "--abort"]);

        // 4. W3A-R2-P1-07：回退提交 OID 必须经过写后重扫权威结果一致复核（不一致时绝不声明为已确认 createdCommitOid）
        let snap3 = handle.recover_snapshot(None).await.expect("recover 3");
        // 通过自定义 `post-commit` + 抑制摘要场景验证：在真实 revert 后若写后重扫 HEAD 发生漂移且摘要未解析，
        // `finalize_revert_response_after_rescan`（以及真实 revert 链路）绝不把漂移前的回退 OID 冒充已确认！
        // 构造干净单行提交 c4 供 revert
        repo.write_file("clean_rev.txt", b"clean revert target\n");
        repo.git_ok(&["add", "clean_rev.txt"]);
        repo.git_ok(&["commit", "-m", "feat: clean revert target"]);
        let c4_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        let snap4 = handle.refresh_snapshot(None).await.expect("refresh 4");

        // 注入静默回退路径测试：如果 `after_exec_before_post_probe` 外部把 HEAD 重置回 c4 且无摘要匹配，
        // 即使命令返回 0，也不能错把旧 HEAD 或未复核回退值当成新提交 OID！
        let rp4 = repo.path().to_path_buf();
        let env4 = repo.env_state.clone();
        let envs4 = repo.isolated_git_envs();
        let c4_for_hook = c4_oid.clone();
        let rev_after_drift = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap4.repo_id.clone(),
                target_commit_oid: c4_oid.clone(),
                expected_head_oid: c4_oid.clone(),
                mainline: None,
                no_commit: false,
                operation_id: "op-r3-p107-fallback-verify".to_string(),
                expected_state_version: snap4.state_version,
            },
            None,
            RevertTestHooks {
                after_exec_before_post_probe: Some(Box::new(move || {
                    // 在命令退出后、重扫前把 HEAD 推进一个额外空提交，验证基于摘要的 OID 精确指向 Revert 提交而非新 HEAD
                    let out = build_isolated_test_git_cmd(
                        &env4,
                        &rp4,
                        &["commit", "--allow-empty", "--no-verify", "-m", "external followup"],
                        &envs4,
                    )
                    .output()
                    .expect("external followup commit");
                    assert!(out.status.success());
                    let _ = c4_for_hook;
                })),
                ..Default::default()
            },
        )
        .await
        .expect("revert with post-exec external commit should succeed");
        let confirmed_oid = rev_after_drift
            .created_commit_oid
            .expect("summary-verified revert commit oid");
        assert_ne!(
            Some(confirmed_oid.as_str()),
            rev_after_drift.snapshot.head_oid.as_deref(),
            "summary-verified oid must distinguish revert commit from external followup HEAD"
        );
        let rev_subject = repo.git_stdout(&["log", "-n", "1", "--format=%s", &confirmed_oid]);
        assert!(rev_subject.contains("Revert"));

        // 直接验证回退 OID 与写后权威快照不一致时绝不声明为已确认 created_commit_oid（W3A-R2-P1-07 根因精确断言）
        let fake_fb_oid = c1_oid;
        let snapshot_now = handle.latest_snapshot();
        assert_ne!(snapshot_now.head_oid.as_deref(), Some(fake_fb_oid.as_str()));
        let (resp_unconfirmed, _) =
            crate::git::cli_writer::history_revert::finalize_revert_response_for_test(
                "op-r3-p107-unconfirmed".to_string(),
                None,
                Some(fake_fb_oid),
                snapshot_now.clone(),
            )
            .expect("unconfirmed fallback must return Ok with None oid");
        assert!(
            resp_unconfirmed.created_commit_oid.is_none(),
            "unmatched fallback_head_oid MUST NOT be claimed as confirmed created_commit_oid"
        );
        assert!(resp_unconfirmed
            .diagnostic_output
            .as_deref()
            .is_some_and(|d| d.contains("身份未确认")));

        let matching_head = snapshot_now.head_oid.clone().expect("head");
        let (resp_confirmed, _) =
            crate::git::cli_writer::history_revert::finalize_revert_response_for_test(
                "op-r3-p107-confirmed".to_string(),
                None,
                Some(matching_head.clone()),
                snapshot_now,
            )
            .expect("matched fallback must confirm");
        assert_eq!(resp_confirmed.created_commit_oid, Some(matching_head));

        let _ = snap3;
        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c06_p0_05_hard_reset_new_gitlink_collision_and_clean_empty_dir_allow() {
    let rt = build_test_rt();
    rt.block_on(async {
        let sub_repo = TempGitRepo::new("turret-m12-r4-c06-p005-sub", true);
        sub_repo.write_file("sub.txt", b"sub payload\n");
        sub_repo.git_ok(&["add", "sub.txt"]);
        sub_repo.git_ok(&["commit", "-m", "feat: sub init"]);

        let parent = TempGitRepo::new("turret-m12-r4-c06-p005-parent", true);
        let sub_url = sub_repo.path().to_string_lossy().into_owned();
        parent.git_ok(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_url,
            "vendor/mod_a",
        ]);
        parent.git_ok(&["commit", "-m", "feat: add gitlink vendor/mod_a"]);
        let c1_with_gitlink = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // c2 移除 gitlink vendor/mod_a 及父目录 vendor，使 Reset 到 c1 成为“新增 160000 gitlink”场景
        parent.git_ok(&["rm", "-f", "vendor/mod_a"]);
        let vendor_dir = parent.path().join("vendor");
        if vendor_dir.exists() {
            fs::remove_dir_all(&vendor_dir).expect("clean residual vendor dir");
        }
        parent.git_ok(&["commit", "-m", "feat: remove gitlink vendor/mod_a"]);
        let c2_no_gitlink = parent.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p005-d0");
        let app_state = d0.create_app_state(parent.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(parent.path(), None)
            .await
            .expect("open parent repo");
        let token = handle.session_token();

        // 1. 预检前存在普通文件占用目标新增 gitlink 路径 `vendor/mod_a` -> 必须拦截保护
        parent.write_file("vendor/mod_a", b"plain file blocking new gitlink\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let err_file = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-new-gitlink-file".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST reject new gitlink colliding with plain file");
        assert_eq!(err_file.code, AppErrorCode::RepoConflict);
        assert_eq!(
            parent.read_file("vendor/mod_a"),
            b"plain file blocking new gitlink\n"
        );
        fs::remove_file(parent.path().join("vendor").join("mod_a")).expect("rm plain file");

        // 2. 预检前存在符号链接占用 `vendor/mod_a` -> 必须拦截保护
        let link_target = parent.path().join("tracked.txt");
        let link_path = parent.path().join("vendor").join("mod_a");
        let _sym_guard = create_test_file_symlink(&link_target, &link_path);
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let err_sym = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap2.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-new-gitlink-symlink".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST reject new gitlink colliding with symlink");
        assert_eq!(err_sym.code, AppErrorCode::RepoConflict);
        assert!(fs::symlink_metadata(&link_path)
            .expect("symlink survives")
            .file_type()
            .is_symlink());
        remove_test_link_entry(&link_path);
        fs::remove_dir_all(&vendor_dir).expect("rm vendor dir");

        // 3. 预检前存在祖先普通文件 `vendor` -> 必须拦截保护
        parent.write_file("vendor", b"ancestor plain file\n");
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh 3");
        let err_anc = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap3.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-new-gitlink-anc-file".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
        )
        .await
        .expect_err("Hard Reset MUST reject new gitlink when ancestor is plain file");
        assert_eq!(err_anc.code, AppErrorCode::RepoConflict);
        assert_eq!(parent.read_file("vendor"), b"ancestor plain file\n");
        fs::remove_file(parent.path().join("vendor")).expect("rm ancestor file");

        // 4a. 临写前 `before_spawn` 晚到注入普通文件 `vendor/mod_a` -> 冻结存在性必须拦截
        let snap4a = handle.refresh_snapshot(None).await.expect("refresh 4a");
        let rp4a = parent.path().to_path_buf();
        let err_late_leaf = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap4a.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-late-leaf".to_string(),
                expected_state_version: snap4a.state_version,
                expected_index_version: snap4a.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::create_dir_all(rp4a.join("vendor")).expect("mkdir vendor");
                    fs::write(rp4a.join("vendor").join("mod_a"), b"late leaf file\n")
                        .expect("write late leaf");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn late file at new gitlink path MUST be blocked");
        assert_eq!(err_late_leaf.code, AppErrorCode::RepoConflict);
        assert_eq!(parent.read_file("vendor/mod_a"), b"late leaf file\n");
        fs::remove_dir_all(&vendor_dir).expect("clean vendor 4a");

        // 4b. 临写前 `before_spawn` 晚到注入祖先普通文件 `vendor` -> 冻结 Missing 祖先必须拦截（零 ENOTDIR 误报）
        let snap4b = handle.refresh_snapshot(None).await.expect("refresh 4b");
        let rp4b = parent.path().to_path_buf();
        let err_late_anc = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap4b.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-late-anc".to_string(),
                expected_state_version: snap4b.state_version,
                expected_index_version: snap4b.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(rp4b.join("vendor"), b"late ancestor file\n")
                        .expect("write late ancestor");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn late ancestor file MUST be blocked with RepoConflict");
        assert_eq!(err_late_anc.code, AppErrorCode::RepoConflict);
        assert_eq!(parent.read_file("vendor"), b"late ancestor file\n");
        fs::remove_file(parent.path().join("vendor")).expect("clean vendor 4b");

        // 4c. 临写前 `before_spawn` 晚到注入符号链接 `vendor/mod_a` -> 冻结存在性必须拦截
        let snap4c = handle.refresh_snapshot(None).await.expect("refresh 4c");
        let rp4c = parent.path().to_path_buf();
        let err_late_sym = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap4c.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-late-sym".to_string(),
                expected_state_version: snap4c.state_version,
                expected_index_version: snap4c.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::create_dir_all(rp4c.join("vendor")).expect("mkdir vendor 4c");
                    let _ = create_test_file_symlink(
                        &rp4c.join("tracked.txt"),
                        &rp4c.join("vendor").join("mod_a"),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn late symlink at new gitlink path MUST be blocked");
        assert_eq!(err_late_sym.code, AppErrorCode::RepoConflict);
        let late_sym_path = parent.path().join("vendor").join("mod_a");
        assert!(fs::symlink_metadata(&late_sym_path)
            .expect("late symlink survives")
            .file_type()
            .is_symlink());
        remove_test_link_entry(&late_sym_path);
        fs::remove_dir_all(&vendor_dir).expect("clean vendor 4c");

        // 5. 预检前 `vendor/mod_a` 为非空未跟踪目录 -> 拦截保护；清理为空目录后在 before_spawn 塞文件 -> 拦截；真正干净空目录 -> 合法放行！
        parent.write_file("vendor/mod_a/keep.txt", b"untracked inside dir\n");
        let snap5 = handle.refresh_snapshot(None).await.expect("refresh 5");
        let err_nonempty = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap5.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-nonempty-dir".to_string(),
                expected_state_version: snap5.state_version,
                expected_index_version: snap5.index_version,
            },
        )
        .await
        .expect_err("non-empty untracked dir at new gitlink path MUST be rejected");
        assert_eq!(err_nonempty.code, AppErrorCode::RepoConflict);
        assert_eq!(
            parent.read_file("vendor/mod_a/keep.txt"),
            b"untracked inside dir\n"
        );

        // 删除 keep.txt 留下干净空目录 `vendor/mod_a`：先测 before_spawn 塞入晚到文件被拦截
        fs::remove_file(parent.path().join("vendor").join("mod_a").join("keep.txt"))
            .expect("rm keep.txt");
        let snap6 = handle.refresh_snapshot(None).await.expect("refresh 6");
        let rp6 = parent.path().to_path_buf();
        let err_empty_dirtied = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap6.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink.clone(),
                operation_id: "op-r4-p005-empty-dir-dirtied".to_string(),
                expected_state_version: snap6.state_version,
                expected_index_version: snap6.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(
                        rp6.join("vendor").join("mod_a").join("late.txt"),
                        b"sneaked into empty dir\n",
                    )
                    .expect("write late.txt");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("empty gitlink dir dirtied before spawn MUST be blocked");
        assert_eq!(err_empty_dirtied.code, AppErrorCode::StaleState);
        assert_eq!(
            parent.read_file("vendor/mod_a/late.txt"),
            b"sneaked into empty dir\n"
        );
        fs::remove_file(parent.path().join("vendor").join("mod_a").join("late.txt"))
            .expect("rm late.txt");

        // 真正干净的空目录 `vendor/mod_a` 必须合法放行成功！
        let snap7 = handle.refresh_snapshot(None).await.expect("refresh 7");
        let ok_resp = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap7.repo_id.clone(),
                target_commit_oid: c1_with_gitlink.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_no_gitlink,
                operation_id: "op-r4-p005-clean-empty-dir-ok".to_string(),
                expected_state_version: snap7.state_version,
                expected_index_version: snap7.index_version,
            },
        )
        .await
        .expect("Hard Reset with new gitlink onto clean empty dir MUST succeed");
        assert_eq!(ok_resp.new_head_oid, c1_with_gitlink);
        assert_eq!(
            parent.git_stdout(&["rev-parse", "HEAD"]).trim(),
            c1_with_gitlink
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c06_p1_16_hard_reset_tracked_type_transitions_allow_clean_and_block_dirty() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c06-p116", true);
        repo.git_ok(&["config", "--local", "core.symlinks", "true"]);
        repo.write_file(".gitignore", b"*.ign\n");
        repo.git_ok(&["add", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "chore: add gitignore"]);

        // c_file：`node` 为普通 tracked 文件
        repo.write_file("node", b"plain tracked file\n");
        repo.git_ok(&["add", "node"]);
        repo.git_ok(&["commit", "-m", "feat: node as regular file"]);
        let c_file = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // c_sym：`node` 为 tracked 符号链接（指向 tracked.txt）
        repo.git_ok(&["rm", "node"]);
        let sym_path = repo.path().join("node");
        let _sym = create_test_file_symlink(Path::new("tracked.txt"), &sym_path);
        repo.git_ok(&["add", "node"]);
        repo.git_ok(&["commit", "-m", "feat: node as symlink"]);
        let c_sym = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        // c_dir：`node` 为 tracked 目录树 `node/sub/inner.txt`
        repo.git_ok(&["rm", "node"]);
        repo.write_file("node/sub/inner.txt", b"tracked inside dir\n");
        repo.git_ok(&["add", "node/sub/inner.txt"]);
        repo.git_ok(&["commit", "-m", "feat: node as directory"]);
        let c_dir = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p116-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1a. 含未跟踪文件的目录 `node/` → 普通文件 `node`：必须严格拒绝！
        repo.write_file("node/extra_untracked.txt", b"keep untracked\n");
        let snap1a = handle.refresh_snapshot(None).await.expect("refresh 1a");
        let err_untracked = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap1a.repo_id.clone(),
                target_commit_oid: c_file.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_dir.clone(),
                operation_id: "op-r4-p116-dir-with-untracked".to_string(),
                expected_state_version: snap1a.state_version,
                expected_index_version: snap1a.index_version,
            },
        )
        .await
        .expect_err("dir -> file MUST reject directory containing untracked file");
        assert_eq!(err_untracked.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file("node/extra_untracked.txt"), b"keep untracked\n");
        fs::remove_file(repo.path().join("node").join("extra_untracked.txt"))
            .expect("rm extra_untracked.txt");

        // 1b. 含被忽略文件的目录 `node/` → 普通文件 `node`：必须严格拒绝！
        repo.write_file("node/sub/secret.ign", b"keep ignored\n");
        let snap1b = handle.refresh_snapshot(None).await.expect("refresh 1b");
        let err_ignored = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap1b.repo_id.clone(),
                target_commit_oid: c_file.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_dir.clone(),
                operation_id: "op-r4-p116-dir-with-ignored".to_string(),
                expected_state_version: snap1b.state_version,
                expected_index_version: snap1b.index_version,
            },
        )
        .await
        .expect_err("dir -> file MUST reject directory containing ignored file");
        assert_eq!(err_ignored.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file("node/sub/secret.ign"), b"keep ignored\n");
        fs::remove_file(repo.path().join("node").join("sub").join("secret.ign"))
            .expect("rm secret.ign");

        // 1c. 干净目录在 `before_spawn` 晚到混入未跟踪文件 -> 零 await 递归复核必须拦截！
        let snap1c = handle.refresh_snapshot(None).await.expect("refresh 1c");
        let rp1c = repo.path().to_path_buf();
        let err_late = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap1c.repo_id.clone(),
                target_commit_oid: c_file.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_dir.clone(),
                operation_id: "op-r4-p116-dir-late-untracked".to_string(),
                expected_state_version: snap1c.state_version,
                expected_index_version: snap1c.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(rp1c.join("node").join("late.txt"), b"late file\n")
                        .expect("write late.txt");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("before_spawn late file inside replaceable tracked dir MUST be blocked");
        assert_eq!(err_late.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("node/late.txt"), b"late file\n");
        fs::remove_file(repo.path().join("node").join("late.txt")).expect("rm late.txt");

        // 1d. 纯净 tracked 目录 `node/` → 普通文件 `node`：必须放行成功！
        let snap1d = handle.refresh_snapshot(None).await.expect("refresh 1d");
        let ok_dir_to_file = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: snap1d.repo_id.clone(),
                target_commit_oid: c_file.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_dir.clone(),
                operation_id: "op-r4-p116-dir-to-file-ok".to_string(),
                expected_state_version: snap1d.state_version,
                expected_index_version: snap1d.index_version,
            },
        )
        .await
        .expect("clean tracked dir -> regular file MUST succeed");
        assert_eq!(ok_dir_to_file.new_head_oid, c_file);
        assert!(fs::symlink_metadata(repo.path().join("node"))
            .expect("node meta")
            .is_file());
        assert_eq!(repo.read_file("node"), b"plain tracked file\n");

        // 2. 合法普通文件 `node` → tracked 目录 `node/sub/inner.txt`：必须放行成功（零 ENOTDIR 误报）！
        let ok_file_to_dir = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: ok_dir_to_file.snapshot.repo_id.clone(),
                target_commit_oid: c_dir.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_file,
                operation_id: "op-r4-p116-file-to-dir-ok".to_string(),
                expected_state_version: ok_dir_to_file.snapshot.state_version,
                expected_index_version: ok_dir_to_file.snapshot.index_version,
            },
        )
        .await
        .expect("regular file -> tracked dir MUST succeed without ENOTDIR");
        assert_eq!(ok_file_to_dir.new_head_oid, c_dir);
        assert_eq!(repo.read_file("node/sub/inner.txt"), b"tracked inside dir\n");

        // 3. 合法符号链接 `node` → tracked 目录 `node/sub/inner.txt`：先 Hard Reset 到 c_sym，再 Hard Reset 到 c_dir（零 Escaped 误拒）！
        let ok_to_sym = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: ok_file_to_dir.snapshot.repo_id.clone(),
                target_commit_oid: c_sym.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_dir.clone(),
                operation_id: "op-r4-p116-dir-to-sym-ok".to_string(),
                expected_state_version: ok_file_to_dir.snapshot.state_version,
                expected_index_version: ok_file_to_dir.snapshot.index_version,
            },
        )
        .await
        .expect("clean tracked dir -> symlink MUST succeed");
        assert!(fs::symlink_metadata(repo.path().join("node"))
            .expect("node symlink meta")
            .file_type()
            .is_symlink());

        let ok_sym_to_dir = crate::commands::repo_reset_commit_in_state(
            &app_state,
            ResetCommitRequest {
                repo_id: ok_to_sym.snapshot.repo_id.clone(),
                target_commit_oid: c_dir.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c_sym,
                operation_id: "op-r4-p116-sym-to-dir-ok".to_string(),
                expected_state_version: ok_to_sym.snapshot.state_version,
                expected_index_version: ok_to_sym.snapshot.index_version,
            },
        )
        .await
        .expect("symlink -> tracked dir MUST succeed without Escaped false reject");
        assert_eq!(ok_sym_to_dir.new_head_oid, c_dir);
        assert!(fs::symlink_metadata(repo.path().join("node"))
            .expect("node dir meta")
            .is_dir());
        assert_eq!(repo.read_file("node/sub/inner.txt"), b"tracked inside dir\n");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c06_p0_11_revert_blocks_ignored_file_late_spawn_ignored_and_dir_rename_ignored() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 场景 A & B：Revert 恢复已删除的 ignored 文件（已有 ignored 文件 + 预检无 ignored 但 before_spawn 晚到）
        {
            let repo = TempGitRepo::new("turret-m12-r4-c06-p011-basic", true);
            repo.write_file(".gitignore", b"*.ign\n");
            repo.write_file("secret.ign", b"tracked old secret\n");
            repo.git_ok(&["add", "-f", ".gitignore", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c1 tracked secret.ign"]);

            repo.git_ok(&["rm", "secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c2 remove secret.ign"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p011-d0-a");
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, _) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo A");
            let token = handle.session_token();

            // A. 工作区已有本地 ignored 文件 `secret.ign` -> Revert c2 必须拦截且零改动
            repo.write_file("secret.ign", b"precious local ignored secret\n");
            let snap_a = handle.refresh_snapshot(None).await.expect("refresh A");
            let err_a = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap_a.repo_id.clone(),
                    target_commit_oid: c2_oid.clone(),
                    expected_head_oid: c2_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p011-existing-ignored".to_string(),
                    expected_state_version: snap_a.state_version,
                },
            )
            .await
            .expect_err("Revert MUST block overwriting existing ignored file");
            assert_eq!(err_a.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err_a.details.as_ref().expect("details")["reason"],
                "revert_would_overwrite_untracked_or_ignored"
            );
            assert_eq!(
                repo.read_file("secret.ign"),
                b"precious local ignored secret\n"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

            // B. 预检时工作区无任何 ignored/untracked 文件（protected 为空），但在 before_spawn 晚到写入 `secret.ign` -> 必须拦截！
            fs::remove_file(repo.path().join("secret.ign")).expect("rm secret.ign");
            let snap_b = handle.refresh_snapshot(None).await.expect("refresh B");
            let rp_b = repo.path().to_path_buf();
            let err_b = revert_commit_with_hooks(
                &handle,
                &token,
                RevertCommitRequest {
                    repo_id: snap_b.repo_id.clone(),
                    target_commit_oid: c2_oid.clone(),
                    expected_head_oid: c2_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p011-late-ignored".to_string(),
                    expected_state_version: snap_b.state_version,
                },
                None,
                RevertTestHooks {
                    before_spawn: Some(Box::new(move || {
                        fs::write(rp_b.join("secret.ign"), b"late ignored right before spawn\n")
                            .expect("write late secret.ign");
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("Revert MUST freeze paths even when protected was empty and block late ignored");
            assert_eq!(err_b.code, AppErrorCode::RepoConflict);
            assert_eq!(
                err_b.details.as_ref().expect("details")["reason"],
                "protected_worktree_path_drifted_before_spawn"
            );
            assert_eq!(
                repo.read_file("secret.ign"),
                b"late ignored right before spawn\n"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c2_oid);

            d0.assert_decoy_untouched();
        }

        // 场景 C：directory rename 派生落点覆盖 ignored 文件（old_dir/ -> new_dir/，撤销 c2 恢复 old_dir/secret.ign 实际落点为 new_dir/secret.ign）
        {
            let repo = TempGitRepo::new("turret-m12-r4-c06-p011-dir-rename", true);
            repo.write_file(".gitignore", b"*.ign\n");
            repo.write_file("old_dir/a.txt", b"file a content\n");
            repo.write_file("old_dir/b.txt", b"file b content\n");
            repo.write_file("old_dir/secret.ign", b"old tracked ignored\n");
            repo.git_ok(&[
                "add",
                "-f",
                ".gitignore",
                "old_dir/a.txt",
                "old_dir/b.txt",
                "old_dir/secret.ign",
            ]);
            repo.git_ok(&["commit", "-m", "feat: c1 old_dir files"]);

            repo.git_ok(&["rm", "old_dir/secret.ign"]);
            repo.git_ok(&["commit", "-m", "feat: c2 remove old_dir/secret.ign"]);
            let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            fs::create_dir_all(repo.path().join("new_dir")).expect("mkdir new_dir");
            repo.git_ok(&["mv", "old_dir/a.txt", "new_dir/a.txt"]);
            repo.git_ok(&["mv", "old_dir/b.txt", "new_dir/b.txt"]);
            if repo.path().join("old_dir").exists() {
                fs::remove_dir_all(repo.path().join("old_dir")).expect("rm empty old_dir");
            }
            repo.git_ok(&["commit", "-m", "refactor: c3 rename old_dir to new_dir"]);
            let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p011-d0-c");
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, _) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo C");
            let token = handle.session_token();

            // C1：已有本地 ignored 文件位于目录改名派生落点 `new_dir/secret.ign` -> 必须拦截！
            repo.write_file("new_dir/secret.ign", b"local ignored at renamed dest\n");
            let snap_c1 = handle.refresh_snapshot(None).await.expect("refresh C1");
            let err_c1 = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap_c1.repo_id.clone(),
                    target_commit_oid: c2_oid.clone(),
                    expected_head_oid: c3_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p011-dir-rename-existing".to_string(),
                    expected_state_version: snap_c1.state_version,
                },
            )
            .await
            .expect_err("Revert MUST detect directory-rename derived ignored collision");
            assert_eq!(err_c1.code, AppErrorCode::RepoConflict);
            let c1_details = err_c1.details.as_ref().expect("details");
            assert_eq!(
                c1_details["reason"],
                "revert_would_overwrite_untracked_or_ignored"
            );
            assert!(
                c1_details["conflictingPaths"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v == "new_dir/secret.ign")),
                "directory-rename derived ignored path MUST be reported in conflictingPaths: {c1_details:?}"
            );
            assert_eq!(
                repo.read_file("new_dir/secret.ign"),
                b"local ignored at renamed dest\n"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);

            // C2：删掉后在 before_spawn 晚到写入 `new_dir/secret.ign` -> 同样被派生落点冻结拦截！
            fs::remove_file(repo.path().join("new_dir").join("secret.ign"))
                .expect("rm new_dir/secret.ign");
            let snap_c2 = handle.refresh_snapshot(None).await.expect("refresh C2");
            let rp_c2 = repo.path().to_path_buf();
            let err_c2 = revert_commit_with_hooks(
                &handle,
                &token,
                RevertCommitRequest {
                    repo_id: snap_c2.repo_id.clone(),
                    target_commit_oid: c2_oid,
                    expected_head_oid: c3_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p011-dir-rename-late".to_string(),
                    expected_state_version: snap_c2.state_version,
                },
                None,
                RevertTestHooks {
                    before_spawn: Some(Box::new(move || {
                        fs::write(
                            rp_c2.join("new_dir").join("secret.ign"),
                            b"late ignored at renamed dest\n",
                        )
                        .expect("write late renamed ignored");
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("Revert MUST block late ignored file at directory-rename derived path");
            assert_eq!(err_c2.code, AppErrorCode::RepoConflict);
            let c2_details = err_c2.details.as_ref().expect("details");
            assert_eq!(
                c2_details["reason"],
                "protected_worktree_path_drifted_before_spawn"
            );
            assert_eq!(c2_details["driftedPath"], "new_dir/secret.ign");
            assert_eq!(
                repo.read_file("new_dir/secret.ign"),
                b"late ignored at renamed dest\n"
            );
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c3_oid);

            d0.assert_decoy_untouched();
        }
    });
}

#[test]
fn r4_c06_p1_03_revert_conflict_with_lock_keyword_subject_not_misclassified_as_external_lock() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c06-p103", true);
        repo.write_file("index.lock", b"line-1\n");
        repo.git_ok(&["add", "index.lock"]);
        repo.git_ok(&["commit", "-m", "feat: add worktree file named index.lock"]);

        repo.write_file("index.lock", b"line-2\n");
        repo.git_ok(&["add", "index.lock"]);
        repo.git_ok(&[
            "commit",
            "-m",
            "fix: could not lock index.lock and unable to create '.git/index.lock': File exists",
        ]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("index.lock", b"line-3\n");
        repo.git_ok(&["add", "index.lock"]);
        repo.git_ok(&["commit", "-m", "feat: update index.lock to line-3"]);
        let c3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p103-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (_handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let resp = crate::commands::repo_revert_commit_in_state(
            &app_state,
            RevertCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c2_oid,
                expected_head_oid: c3_oid,
                mainline: None,
                no_commit: false,
                operation_id: "op-r4-p103-lock-subject-conflict".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("real conflict with lock keywords in subject/filename MUST return Ok(has_conflicts=true), NOT ExternalLock");
        assert!(resp.has_conflicts);
        assert!(resp.created_commit_oid.is_none());
        assert_eq!(resp.snapshot.operation_kind, RepoOperationKind::Reverting);
        assert!(resp.snapshot.conflict_count > 0);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c06_p1_04_revert_continue_post_probe_failure_defers_to_rescan_or_unknown() {
    let rt = build_test_rt();
    rt.block_on(async {
        let setup_resolved_reverting_repo = |prefix: &str| {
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

        // 子场景 A：Revert Continue 写后探针失败，但权威重扫成功且检测到冲突 -> 返回 Ok(has_conflicts=true) 且带探针诊断
        {
            let (repo, c2_oid, c3_oid) =
                setup_resolved_reverting_repo("turret-m12-r4-c06-p104-a");
            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p104-d0-a");
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo A");
            let token = handle.session_token();

            let conf = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c2_oid,
                    expected_head_oid: c3_oid,
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p104-a-conflict".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("create conflict A");
            assert!(conf.has_conflicts);

            repo.write_file("tracked.txt", b"resolved-line\n");
            repo.git_ok(&["add", "tracked.txt"]);
            let blob_oid = repo
                .git_stdout(&["rev-parse", ":tracked.txt"])
                .trim()
                .to_string();
            let snap_res = handle.refresh_snapshot(None).await.expect("refresh resolved A");

            let staging = ExclusiveTempDir::new_or_panic("turret-m12-r4-c06-p104-stage-a");
            let displaced = staging.path().join("displaced-a");
            let orig_for_exec = repo.path().to_path_buf();
            let disp_for_exec = displaced.clone();
            let orig_for_restore = repo.path().to_path_buf();
            let disp_for_restore = displaced.clone();
            let env_for_restore = repo.env_state.clone();
            let envs_for_restore = repo.isolated_git_envs();

            let resp = revert_continue_with_hooks(
                &handle,
                &token,
                RevertContinueRequest {
                    repo_id: snap_res.repo_id.clone(),
                    operation_id: "op-r4-p104-a-continue".to_string(),
                    expected_state_version: snap_res.state_version,
                    expected_index_version: Some(snap_res.index_version),
                },
                None,
                RevertTestHooks {
                    after_exec_before_post_probe: Some(Box::new(move || {
                        fs::rename(&orig_for_exec, &disp_for_exec)
                            .expect("displace repo to fail post probe");
                    })),
                    after_oid_resolve_before_rescan: Some(Box::new(move || {
                        // 移回原位保持相同物理节点 FileIdentity，并向 Index 注入真实未合并冲突条目交由权威重扫裁定
                        fs::rename(&disp_for_restore, &orig_for_restore)
                            .expect("restore repo before authoritative rescan");
                        let mut cmd = build_isolated_test_git_cmd(
                            &env_for_restore,
                            &orig_for_restore,
                            &["update-index", "--index-info"],
                            &envs_for_restore,
                        );
                        cmd.stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped());
                        let mut child = cmd.spawn().expect("spawn git update-index");
                        let payload = format!(
                            "0 0000000000000000000000000000000000000000\ttracked.txt\n100644 {blob_oid} 2\ttracked.txt\n100644 {blob_oid} 3\ttracked.txt\n"
                        );
                        if let Some(mut stdin) = child.stdin.take() {
                            stdin
                                .write_all(payload.as_bytes())
                                .expect("write index-info");
                        }
                        let out = child.wait_with_output().expect("wait update-index");
                        assert!(
                            out.status.success(),
                            "inject unmerged index entry failed: {}",
                            String::from_utf8_lossy(&out.stderr)
                        );
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect("post probe failure with authoritative conflict rescan MUST return Ok(has_conflicts=true)");
            assert!(resp.has_conflicts);
            assert!(resp.created_commit_oid.is_none());
            assert!(resp.snapshot.conflict_count > 0);
            assert!(resp
                .diagnostic_output
                .as_deref()
                .is_some_and(|d| d.contains("探针")));

            d0.assert_decoy_untouched();
        }

        // 子场景 B：Revert Continue 写后探针失败且权威重扫也失败 -> 返回 OutcomeUnknown 且 hasConflicts == null
        {
            let (repo, c2_oid, c3_oid) =
                setup_resolved_reverting_repo("turret-m12-r4-c06-p104-b");
            let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p104-d0-b");
            let app_state = d0.create_app_state(repo.isolated_git_envs());
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo B");
            let token = handle.session_token();

            let conf = crate::commands::repo_revert_commit_in_state(
                &app_state,
                RevertCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c2_oid,
                    expected_head_oid: c3_oid,
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p104-b-conflict".to_string(),
                    expected_state_version: snap0.state_version,
                },
            )
            .await
            .expect("create conflict B");
            assert!(conf.has_conflicts);

            repo.write_file("tracked.txt", b"resolved-line-b\n");
            repo.git_ok(&["add", "tracked.txt"]);
            let snap_res = handle.refresh_snapshot(None).await.expect("refresh resolved B");

            let staging = ExclusiveTempDir::new_or_panic("turret-m12-r4-c06-p104-stage-b");
            let displaced = staging.path().join("displaced-b");
            let orig_path = repo.path().to_path_buf();
            let orig_for_hook = orig_path.clone();
            let disp_for_hook = displaced.clone();

            let err = revert_continue_with_hooks(
                &handle,
                &token,
                RevertContinueRequest {
                    repo_id: snap_res.repo_id.clone(),
                    operation_id: "op-r4-p104-b-continue".to_string(),
                    expected_state_version: snap_res.state_version,
                    expected_index_version: Some(snap_res.index_version),
                },
                None,
                RevertTestHooks {
                    after_exec_before_post_probe: Some(Box::new(move || {
                        fs::rename(&orig_for_hook, &disp_for_hook)
                            .expect("displace repo to fail both probe and rescan");
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("probe failure + rescan failure MUST return OutcomeUnknown error");
            fs::rename(&displaced, &orig_path).expect("restore repo B");

            let details = err.details.as_ref().expect("details");
            assert_eq!(details["writeOutcomeStatus"], "outcome_unknown");
            assert_eq!(details["writeSucceeded"], false);
            assert_eq!(details["writeOutcomeUncertain"], true);
            assert!(details["knownOutcome"]["hasConflicts"].is_null());
            assert_eq!(details["knownOutcome"]["conflictState"], "unknown");
            assert!(details["postProbeError"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));

            d0.assert_decoy_untouched();
        }
    });
}

#[test]
fn r4_c06_p1_05_session_closed_before_delivery_returns_stale_state_with_known_outcome() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c06-p105", true);
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("tracked.txt", b"commit-2\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: commit 2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p105-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());

        // 1. Reset 写后交付前关仓 -> 返回 StaleState + knownOutcome，绝不交付过期快照
        {
            let (handle, snap0) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo for reset");
            let token = handle.session_token();
            let mgr_close = app_state.repo_manager.clone();
            let rid_close = snap0.repo_id.clone();

            let err = reset_commit_with_hooks(
                &handle,
                &token,
                ResetCommitRequest {
                    repo_id: snap0.repo_id.clone(),
                    target_commit_oid: c1_oid.clone(),
                    mode: ResetMode::Soft,
                    expected_head_oid: c2_oid.clone(),
                    operation_id: "op-r4-p105-reset-close".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
                ResetTestHooks {
                    post_rescan: Some(Box::new(move || {
                        assert!(mgr_close.close_repo(&rid_close));
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("Reset with session closed before delivery MUST return StaleState");
            assert_eq!(err.code, AppErrorCode::StaleState);
            let details = err.details.as_ref().expect("details");
            assert_eq!(details["reason"], "session_closed_after_write_completed");
            assert_eq!(details["sessionClosed"], true);
            assert_eq!(details["writeCompleted"], true);
            assert_eq!(details["autoRetryAllowed"], false);
            assert_eq!(details["completedAction"], "reset_commit");
            assert_eq!(details["knownOutcome"]["previousHeadOid"], c2_oid);
            assert_eq!(details["knownOutcome"]["newHeadOid"], c1_oid);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), c1_oid);
        }

        // 2. Revert 写后交付前关仓 -> 返回 StaleState + knownOutcome，绝不交付过期快照
        {
            repo.git_ok(&["reset", "--hard", &c2_oid]);
            let (handle, snap1) = app_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("reopen repo for revert");
            let token = handle.session_token();
            let mgr_close = app_state.repo_manager.clone();
            let rid_close = snap1.repo_id.clone();

            let err = revert_commit_with_hooks(
                &handle,
                &token,
                RevertCommitRequest {
                    repo_id: snap1.repo_id.clone(),
                    target_commit_oid: c2_oid.clone(),
                    expected_head_oid: c2_oid.clone(),
                    mainline: None,
                    no_commit: false,
                    operation_id: "op-r4-p105-revert-close".to_string(),
                    expected_state_version: snap1.state_version,
                },
                None,
                RevertTestHooks {
                    post_rescan: Some(Box::new(move || {
                        assert!(mgr_close.close_repo(&rid_close));
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("Revert with session closed before delivery MUST return StaleState");
            assert_eq!(err.code, AppErrorCode::StaleState);
            let details = err.details.as_ref().expect("details");
            assert_eq!(details["reason"], "session_closed_after_write_completed");
            assert_eq!(details["sessionClosed"], true);
            assert_eq!(details["writeCompleted"], true);
            assert_eq!(details["autoRetryAllowed"], false);
            assert_eq!(details["completedAction"], "revert_commit");
            assert_eq!(details["knownOutcome"]["hasConflicts"], false);
            assert!(details["knownOutcome"]["createdCommitOid"]
                .as_str()
                .is_some());
        }

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c06_p1_08_post_spawn_fault_preserves_uncertain_metadata_for_reset_and_revert() {
    struct PostSpawnFaultResetGuard(std::path::PathBuf);
    impl Drop for PostSpawnFaultResetGuard {
        fn drop(&mut self) {
            set_next_post_spawn_fault_for_test(&self.0, None);
        }
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c06-p108", true);
        let _fault_guard = PostSpawnFaultResetGuard(repo.path().to_path_buf());
        let c1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write_file("tracked.txt", b"c2 content\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: c2"]);
        let c2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p108-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1. Reset 注入 ExitUnconfirmed -> 保留 processSpawned / writeOutcomeUncertain / autoRetryAllowed=false
        let rp_reset = repo.path().to_path_buf();
        let reset_err = reset_commit_with_hooks(
            &handle,
            &token,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Soft,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-r4-p108-reset-exit-unconfirmed".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            ResetTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp_reset,
                        Some(ProcessRunnerPostSpawnFault::ExitUnconfirmed(
                            "simulated exit unconfirmed after reset spawn".to_string(),
                        )),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("injected ExitUnconfirmed during reset MUST return error");
        assert!(!reset_err.retryable);
        let r_details = reset_err.details.as_ref().expect("reset details");
        assert_eq!(r_details["processSpawned"], true);
        assert_eq!(r_details["writeStarted"], true);
        assert_eq!(r_details["writeOutcomeUncertain"], true);
        assert_eq!(r_details["autoRetryAllowed"], false);
        assert_eq!(r_details["completedAction"], "reset_commit");

        // 还原仓至干净 c2 后测试 2. Revert 注入 PipeReadFailed
        repo.git_ok(&["reset", "--hard", &c2_oid]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let rp_rev = repo.path().to_path_buf();
        let rev_err = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap1.repo_id.clone(),
                target_commit_oid: c2_oid.clone(),
                expected_head_oid: c2_oid,
                mainline: None,
                no_commit: false,
                operation_id: "op-r4-p108-revert-pipe-fail".to_string(),
                expected_state_version: snap1.state_version,
            },
            None,
            RevertTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp_rev,
                        Some(ProcessRunnerPostSpawnFault::PipeReadFailed(
                            "simulated pipe read failure after revert spawn".to_string(),
                        )),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("injected PipeReadFailed during revert MUST return error");
        assert!(!rev_err.retryable);
        let v_details = rev_err.details.as_ref().expect("revert details");
        assert_eq!(v_details["processSpawned"], true);
        assert_eq!(v_details["writeStarted"], true);
        assert_eq!(v_details["writeOutcomeUncertain"], true);
        assert_eq!(v_details["autoRetryAllowed"], false);
        assert_eq!(v_details["completedAction"], "revert_commit");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c06_p1_09_revert_real_fallback_oid_e2e_confirmed_drifted_and_rescan_failed() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c06-p109", true);
        repo.write_file("f1.txt", b"f1\n");
        repo.git_ok(&["add", "f1.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add f1"]);
        let f1_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("f2.txt", b"f2\n");
        repo.git_ok(&["add", "f2.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add f2"]);
        let f2_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        repo.write_file("f3.txt", b"f3\n");
        repo.git_ok(&["add", "f3.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add f3"]);
        let f3_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c06-p109-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // (a) 真实 revert_commit + suppress_commit_summary_stdout=true 且无漂移 -> fallback 复核一致确认 created_commit_oid == Some(R)
        let resp_a = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: f3_oid.clone(),
                expected_head_oid: f3_oid,
                mainline: None,
                no_commit: false,
                operation_id: "op-r4-p109-a-confirmed".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
            RevertTestHooks {
                suppress_commit_summary_stdout: true,
                ..Default::default()
            },
        )
        .await
        .expect("fallback revert without drift MUST confirm created_commit_oid");
        let r_a = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        assert_eq!(resp_a.created_commit_oid.as_deref(), Some(r_a.as_str()));
        assert_eq!(resp_a.snapshot.head_oid.as_deref(), Some(r_a.as_str()));
        assert!(repo
            .git_stdout(&["log", "-n", "1", "--format=%s", &r_a])
            .contains("Revert"));

        // (b) 真实 revert_commit + suppress_commit_summary_stdout=true + after_oid_resolve_before_rescan 外部提交推进 HEAD 至 E ->
        //     created_commit_oid == None、snapshot.head_oid == Some(E) 且带未确认提示！
        let external_e_slot: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
        let e_slot_hook = Arc::clone(&external_e_slot);
        let rp_b = repo.path().to_path_buf();
        let env_b = repo.env_state.clone();
        let envs_b = repo.isolated_git_envs();

        let resp_b = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: resp_a.snapshot.repo_id.clone(),
                target_commit_oid: f2_oid,
                expected_head_oid: r_a,
                mainline: None,
                no_commit: false,
                operation_id: "op-r4-p109-b-drifted".to_string(),
                expected_state_version: resp_a.snapshot.state_version,
            },
            None,
            RevertTestHooks {
                suppress_commit_summary_stdout: true,
                after_oid_resolve_before_rescan: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env_b,
                        &rp_b,
                        &["commit", "--allow-empty", "--no-verify", "-m", "external E"],
                        &envs_b,
                    )
                    .output()
                    .expect("external commit E");
                    assert!(out.status.success());
                    let head_out = build_isolated_test_git_cmd(
                        &env_b,
                        &rp_b,
                        &["rev-parse", "HEAD"],
                        &envs_b,
                    )
                    .output()
                    .expect("read external E");
                    assert!(head_out.status.success());
                    let e_oid = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
                    *e_slot_hook.lock().expect("lock E") = Some(e_oid);
                })),
                ..Default::default()
            },
        )
        .await
        .expect("fallback revert with external drift MUST return Ok with unconfirmed None oid");
        let e_oid = external_e_slot
            .lock()
            .expect("read E")
            .clone()
            .expect("external commit E oid");
        assert!(resp_b.created_commit_oid.is_none());
        assert_eq!(resp_b.snapshot.head_oid.as_deref(), Some(e_oid.as_str()));
        assert!(resp_b
            .diagnostic_output
            .as_deref()
            .is_some_and(|d| d.contains("身份未确认")));

        // (c) 真实 revert_commit + suppress_commit_summary_stdout=true + post_rescan 重扫失败 ->
        //     断言 commitIdentityConfirmed == false 且 unconfirmedFallbackHeadOid == R！
        let staging = ExclusiveTempDir::new_or_panic("turret-m12-r4-c06-p109-stage");
        let displaced = staging.path().join("displaced-c");
        let orig_path = repo.path().to_path_buf();
        let orig_for_hook = orig_path.clone();
        let disp_for_hook = displaced.clone();
        let r_c_slot: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
        let r_c_hook = Arc::clone(&r_c_slot);
        let env_c = repo.env_state.clone();
        let envs_c = repo.isolated_git_envs();

        let err_c = revert_commit_with_hooks(
            &handle,
            &token,
            RevertCommitRequest {
                repo_id: resp_b.snapshot.repo_id.clone(),
                target_commit_oid: f1_oid,
                expected_head_oid: e_oid,
                mainline: None,
                no_commit: false,
                operation_id: "op-r4-p109-c-rescan-fail".to_string(),
                expected_state_version: resp_b.snapshot.state_version,
            },
            None,
            RevertTestHooks {
                suppress_commit_summary_stdout: true,
                post_rescan: Some(Box::new(move || {
                    let head_out = build_isolated_test_git_cmd(
                        &env_c,
                        &orig_for_hook,
                        &["rev-parse", "HEAD"],
                        &envs_c,
                    )
                    .output()
                    .expect("read R_c");
                    assert!(head_out.status.success());
                    *r_c_hook.lock().expect("lock R_c") =
                        Some(String::from_utf8_lossy(&head_out.stdout).trim().to_string());
                    fs::rename(&orig_for_hook, &disp_for_hook)
                        .expect("displace repo to fail rescan");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("fallback revert with rescan failure MUST return enriched error");
        fs::rename(&displaced, &orig_path).expect("restore repo C");

        let r_c = r_c_slot
            .lock()
            .expect("read R_c")
            .clone()
            .expect("captured R_c oid");
        let details_c = err_c.details.as_ref().expect("details C");
        assert_eq!(details_c["writeOutcomeStatus"], "succeeded");
        assert_eq!(details_c["knownOutcome"]["commitIdentityConfirmed"], false);
        assert!(details_c["knownOutcome"]["createdCommitOid"].is_null());
        assert_eq!(details_c["knownOutcome"]["unconfirmedFallbackHeadOid"], r_c);

        d0.assert_decoy_untouched();
    });
}
