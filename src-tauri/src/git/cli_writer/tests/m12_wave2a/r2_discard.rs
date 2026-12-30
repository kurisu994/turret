//! Wave 2A 第 2 轮文件 Discard 定向回归测试（P0-02 / P0-03 / P0-04 / P0-05 / P0-07 / P1-04 / P1-05 / P1-09 / P2-02）

use super::*;
use crate::git::cli_writer::{
    discard_files_for_session_with_trash_target, discard_files_with_hooks,
    probe_discard_expected_target_sync, DiscardTestHooks,
};

#[test]
fn m12_r2_p0_02_file_discard_rejects_git_add_intent_to_add() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p002-ita-file", true);
        let ita_file = "ita_unique.txt";
        repo.write_file(ita_file, b"only worktree copy\n");
        repo.git_ok(&["add", "-N", ita_file]);

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-p002-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p002-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let ita_expected = probe_expected_targets(handle.worktree_root(), &[ita_file]);
        let err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![ita_file.to_string()],
                expected_targets: ita_expected,
                operation_id: "op-p002-ita-file".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("ITA file discard must be rejected to protect unique worktree copy");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert!(err.message.contains("intent-to-add"));
        assert_eq!(
            repo.read_file(ita_file),
            b"only worktree copy\n",
            "unique ITA file must stay intact"
        );
    });
}

#[test]
fn m12_r2_p0_03_tracked_restore_rejects_non_directory_blocking_ancestor_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p003-blocker", true);
        repo.write_file("dir/a.txt", b"tracked inside dir\n");
        repo.git_ok(&["add", "dir/a.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add dir/a.txt"]);

        // 删除目录 dir/ 并创建同名未跟踪普通文件 `dir` 阻挡祖先路径
        fs::remove_dir_all(repo.path().join("dir")).expect("remove dir");
        repo.write_file("dir", b"precious untracked blocking file\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-p003-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p003-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let err = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["dir/a.txt".to_string()],
                expected_targets: vec![DiscardExpectedTarget {
                    repo_path: "dir/a.txt".to_string(),
                    kind: DiscardTargetKind::Missing,
                    content_sha256: None,
                    byte_len: None,
                    identity_token: None,
                    directory_entries: None,
                    preparation_token: "prep-0123456789abcdef0123456789abcdef-1-1".to_string(),
                }],
                operation_id: "op-p003-blocked".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("restore across non-directory blocking ancestor must be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("dir"),
            b"precious untracked blocking file\n",
            "blocking untracked file `dir` must never be deleted"
        );
    });
}

#[test]
fn m12_r2_p0_04_file_discard_rejects_external_edit_after_confirm_and_preserves_new_content() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p004-post-confirm", true);
        let target = "edited.txt";
        repo.write_file(target, b"committed base\n");
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: seed p004"]);
        repo.write_file(target, b"version-1-confirm\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-p004-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p004-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 显式绑定确认时的内容指纹、类型与身份锚点
        let confirmed_target =
            probe_discard_expected_target_sync(handle.worktree_root(), target)
                .expect("probe confirmed target");

        // 用户确认后，外部 IDE 再次保存了同长度的新内容（watcher 尚未刷新 stateVersion）
        repo.write_file(target, b"version-2-NEWEDIT\n");

        let err_explicit = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![target.to_string()],
                expected_targets: vec![confirmed_target],
                operation_id: "op-p004-explicit".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("post-confirm external save must be rejected with explicit expectedTargets");
        assert_eq!(err_explicit.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(target),
            b"version-2-NEWEDIT\n",
            "new IDE save must remain intact"
        );

        // 2. 即使伪造了最新磁盘内容作为 expectedTargets，只要相对已发布快照发生漂移，后端仍强制拒绝
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        repo.write_file(target, b"version-3-IDE-SAV\n");
        let forged_live_target =
            probe_discard_expected_target_sync(handle.worktree_root(), target)
                .expect("probe forged live target");
        let err_baseline = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec![target.to_string()],
                expected_targets: vec![forged_live_target],
                operation_id: "op-p004-baseline".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("post-publish external save must be rejected against published snapshot baseline");
        assert_eq!(err_baseline.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(target),
            b"version-3-IDE-SAV\n",
            "new IDE save must remain intact"
        );
    });
}

#[test]
fn m12_r2_p0_05_discard_rejects_ancestor_replaced_with_outside_symlink_before_trash() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p005-ancestor-swap", true);
        repo.write_file("nested/victim.txt", b"in-repo untracked\n");

        let outside_dir = ExclusiveTempDir::new_or_panic("turret-m12-p005-outside");
        let outside_victim = outside_dir.path().join("victim.txt");
        fs::write(&outside_victim, b"OUTSIDE-PROTECTED\n").expect("write outside victim");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-p005-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p005-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let nested_dir = repo.path().join("nested");
        let outside_path = outside_dir.path().to_path_buf();
        let hook_invoked = Arc::new(AtomicBool::new(false));
        let hook_flag = Arc::clone(&hook_invoked);
        let swap_attempted = Arc::new(AtomicBool::new(false));
        let swap_flag = Arc::clone(&swap_attempted);
        let win_pinned_blocked_remove = Arc::new(AtomicBool::new(false));
        let win_blocked_flag = Arc::clone(&win_pinned_blocked_remove);

        let swap_expected =
            prepare_expected_targets(&handle, &snap0.repo_id, &["nested/victim.txt"]).await;
        let result = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["nested/victim.txt".to_string()],
                expected_targets: swap_expected,
                operation_id: "op-p005-swap".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_trash_item: Some(Box::new(move |_| {
                    hook_flag.store(true, Ordering::SeqCst);
                    if platform::current_platform() == PlatformTarget::Windows {
                        // P2-R6-01：Windows 上使用目录重命名测试钉住父目录阻挡，绝不调用 remove_dir_all 以免在父目录失败前先删掉子文件
                        let renamed_nested = nested_dir
                            .parent()
                            .expect("nested parent")
                            .join("nested-renamed-out");
                        match fs::rename(&nested_dir, &renamed_nested) {
                            Ok(()) => {
                                if try_create_test_dir_symlink(
                                    &outside_path,
                                    &nested_dir,
                                    "nested->outside",
                                ) {
                                    swap_flag.store(true, Ordering::SeqCst);
                                }
                            }
                            Err(err) => {
                                let is_expected_pin_block = err.kind()
                                    == std::io::ErrorKind::PermissionDenied
                                    || matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33));
                                assert!(
                                    is_expected_pin_block,
                                    "Windows pinned dir rename block must fail with sharing/access denial, got: {err} (kind={:?}, raw={:?})",
                                    err.kind(),
                                    err.raw_os_error()
                                );
                                win_blocked_flag.store(true, Ordering::SeqCst);
                            }
                        }
                    } else {
                        match fs::remove_dir_all(&nested_dir) {
                            Ok(()) => {
                                if try_create_test_dir_symlink(
                                    &outside_path,
                                    &nested_dir,
                                    "nested->outside",
                                ) {
                                    swap_flag.store(true, Ordering::SeqCst);
                                }
                            }
                            Err(err) => panic!("POSIX remove real nested dir must succeed: {err}"),
                        }
                    }
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await;

        // P2-R5-01：必须证实替换测试钩子实际执行，严禁因前序逻辑变更导致钩子未运行而假绿
        assert!(
            hook_invoked.load(Ordering::SeqCst),
            "before_trash_item hook must have executed"
        );

        // P2-04 / P2-R4-02 / P2-R5-01 / P2-R6-01：POSIX 必须完成替换并拦截；Windows 核实阻断原因、仓内真实字节与仓外文件完好
        if platform::current_platform() == PlatformTarget::Windows
            && win_pinned_blocked_remove.load(Ordering::SeqCst)
        {
            assert_eq!(
                fs::read(&outside_victim).expect("read outside victim"),
                b"OUTSIDE-PROTECTED\n",
                "outside file must never be moved to trash when Windows pinned dir blocks swap"
            );
            match result {
                Ok(resp) => {
                    assert!(!resp.partial_failure);
                    assert_eq!(resp.results.len(), 1);
                    assert!(
                        !repo.path().join("nested/victim.txt").exists(),
                        "in-repo victim should be recycled to isolated trash"
                    );
                    let trashed_path = resp.results[0]
                        .trashed_path
                        .as_deref()
                        .expect("isolated trash receipt must report trashed_path");
                    assert_eq!(
                        fs::read(trashed_path).expect("read recycled in-repo victim"),
                        b"in-repo untracked\n"
                    );
                }
                Err(err) => {
                    assert!(
                        matches!(
                            err.code,
                            AppErrorCode::InvalidInput | AppErrorCode::StaleState | AppErrorCode::IoError
                        ),
                        "unexpected Windows rejection code: {:?}",
                        err.code
                    );
                    assert_eq!(
                        repo.read_file("nested/victim.txt"),
                        b"in-repo untracked\n"
                    );
                }
            }
        } else {
            if platform::current_platform() != PlatformTarget::Windows {
                assert!(
                    swap_attempted.load(Ordering::SeqCst),
                    "POSIX 环境必须真实完成父目录符号链接替换，不得静默跳过断言"
                );
            }
            if swap_attempted.load(Ordering::SeqCst) {
                let err = result.expect_err("swapped outside symlink ancestor must be rejected");
                assert!(
                    matches!(err.code, AppErrorCode::InvalidInput | AppErrorCode::StaleState),
                    "unexpected error code: {:?}",
                    err.code
                );
                assert_eq!(
                    fs::read(&outside_victim).expect("read outside victim"),
                    b"OUTSIDE-PROTECTED\n",
                    "outside file must never be moved to trash"
                );
            } else {
                eprintln!("[M12-ENV-UNSUPPORTED] Windows 缺少创建目录符号链接权限，跳过 P0-05 替换断言");
            }
        }
    });
}

#[test]
fn m12_r2_p0_07_app_state_injects_isolated_trash_without_env_preserves_trailing_space_and_fails_closed()
{
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p007-appstate", true);
        repo.write_file("iso_trash_me.txt", b"via app state\n");

        // 构造包含合法尾空格的隔离应用数据目录（绝不设置 TURRET_ISOLATED_DATA_DIR 环境变量）
        let outer = ExclusiveTempDir::new_or_panic("turret-m12-p007-outer");
        let trailing_space_data_dir = outer.path().join("isolated-data-dir ");
        fs::create_dir(&trailing_space_data_dir).expect("create trailing space dir");

        let state = crate::AppState::with_data_dir(&trailing_space_data_dir);
        state.set_git_env_overrides(repo.isolated_git_envs());
        let snap0 = state
            .open_repo(repo.path())
            .await
            .expect("open repo in isolated AppState");

        let iso_prep = crate::commands::repo_prepare_discard_files_in_state(
            &state,
            crate::ipc::PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["iso_trash_me.txt".to_string()],
            },
        )
        .await
        .expect("isolated AppState prepare discard must succeed");
        let resp = crate::commands::repo_discard_files_in_state(
            &state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["iso_trash_me.txt".to_string()],
                expected_targets: iso_prep.expected_targets,
                operation_id: "op-p007-iso-ipc".to_string(),
                expected_state_version: iso_prep.state_version,
                expected_index_version: iso_prep.index_version,
            },
        )
        .await
        .expect("isolated AppState discard must use injected isolated trash dir");

        let expected_trash_files = trailing_space_data_dir.join("trash").join("files");
        let trashed_path = PathBuf::from(
            resp.results[0]
                .trashed_path
                .as_deref()
                .expect("trashed path must be populated"),
        );
        assert!(
            trashed_path.starts_with(&expected_trash_files),
            "trashed file '{}' must land inside trailing-space isolated dir '{}'",
            trashed_path.display(),
            expected_trash_files.display()
        );
        assert_eq!(fs::read(&trashed_path).expect("read trashed"), b"via app state\n");

        // P2-02：同时校验 `.trashinfo` 中的 `DeletionDate=` 严格符合 FreeDesktop 本地时间格式 `YYYY-MM-DDThh:mm:ss`
        let info_dir = trailing_space_data_dir.join("trash").join("info");
        let info_file = fs::read_dir(&info_dir)
            .expect("list info dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "trashinfo"))
            .expect("trashinfo file must exist");
        let info_text = fs::read_to_string(&info_file).expect("read trashinfo");
        let date_line = info_text
            .lines()
            .find_map(|l| l.strip_prefix("DeletionDate="))
            .expect("DeletionDate line");
        assert!(
            !date_line.starts_with("unix-"),
            "DeletionDate must not use non-standard unix- prefix: {date_line}"
        );
        assert_eq!(date_line.len(), 19, "DeletionDate must be YYYY-MM-DDThh:mm:ss");
        assert_eq!(&date_line[10..11], "T");

        // 隔离配置异常（将隔离 data_dir 指向普通文件）必须 fail-closed 拒绝，绝不回落真实废纸篓
        repo.write_file("survive_bad_iso.txt", b"must not hit real trash\n");
        let bad_data_file = outer.path().join("not-a-directory.txt");
        fs::write(&bad_data_file, b"blocker").expect("write bad data file");
        let bad_state = crate::AppState::with_data_dir(&bad_data_file);
        bad_state.set_git_env_overrides(repo.isolated_git_envs());
        let bad_snap = bad_state.open_repo(repo.path()).await.expect("open repo");
        let bad_expected = probe_expected_targets(repo.path(), &["survive_bad_iso.txt"]);
        let bad_err = crate::commands::repo_discard_files_in_state(
            &bad_state,
            DiscardFilesRequest {
                repo_id: bad_snap.repo_id.clone(),
                paths: vec!["survive_bad_iso.txt".to_string()],
                expected_targets: bad_expected,
                operation_id: "op-p007-bad-iso".to_string(),
                expected_state_version: bad_snap.state_version,
                expected_index_version: bad_snap.index_version,
            },
        )
        .await
        .expect_err("broken isolated trash config must fail closed");
        assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
        assert_eq!(repo.read_file("survive_bad_iso.txt"), b"must not hit real trash\n");
    });
}

#[test]
fn m12_r2_p1_04_discard_blocks_ignored_files_mixed_dirs_out_of_snapshot_and_case_aliases() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p104-scope", true);
        repo.write_file(".gitignore", b"*.ignored\nsecret.env\n");
        repo.write_file("Src/tracked.txt", b"important tracked\n");
        repo.git_ok(&["add", ".gitignore", "Src/tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed p104"]);

        repo.write_file("solo.ignored", b"do not discard ignored\n");
        repo.write_file("mixed_dir/visible.txt", b"visible untracked\n");
        repo.write_file("mixed_dir/secret.env", b"ignored secret inside dir\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-p104-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p104-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 单选被忽略文件必须拒绝
        let ign_expected = probe_expected_targets(handle.worktree_root(), &["solo.ignored"]);
        let err_ign = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["solo.ignored".to_string()],
                expected_targets: ign_expected,
                operation_id: "op-p104-solo-ign".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("ignored file must not be discarded");
        assert_eq!(err_ign.code, AppErrorCode::InvalidInput);
        assert_eq!(repo.read_file("solo.ignored"), b"do not discard ignored\n");

        // 2. 包含被忽略文件的未跟踪目录，整目录移动必须拒绝（绝不夹带 secret.env）
        let snap1 = handle.latest_snapshot();
        let dir_expected = probe_expected_targets(handle.worktree_root(), &["mixed_dir"]);
        let err_dir = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["mixed_dir".to_string()],
                expected_targets: dir_expected,
                operation_id: "op-p104-mixed-dir".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("directory containing ignored file must be rejected");
        assert_eq!(err_dir.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("mixed_dir/secret.env"),
            b"ignored secret inside dir\n"
        );

        // 3. 快照外新出现的未跟踪文件（即使显式携带合法 expectedTargets）仍必须拒绝（StaleState）
        let snap2 = handle.latest_snapshot();
        repo.write_file("brand_new_after_snap.txt", b"not in snapshot\n");
        let oos_expected =
            probe_expected_targets(handle.worktree_root(), &["brand_new_after_snap.txt"]);
        let err_oos = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap2.repo_id.clone(),
                paths: vec!["brand_new_after_snap.txt".to_string()],
                expected_targets: oos_expected,
                operation_id: "op-p104-oos".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("out-of-snapshot untracked file must be rejected");
        assert_eq!(err_oos.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("brand_new_after_snap.txt"), b"not in snapshot\n");

        // 4. 大小写不敏感卷上用 `src` / `src/tracked.txt` 别名不得绕过 `Src/tracked.txt` 跟踪保护；
        //    P2-04：在大小写敏感卷上也不得静默跳过，必须通过同源纯逻辑断言大小写别名拒绝！
        if !platform::is_dir_case_sensitive(handle.worktree_root()) {
            let snap3 = handle.refresh_snapshot(None).await.expect("refresh snap3");
            let alias_dir_expected = probe_expected_targets(handle.worktree_root(), &["src"]);
            let err_alias_dir = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: snap3.repo_id.clone(),
                    paths: vec!["src".to_string()],
                    expected_targets: alias_dir_expected,
                    operation_id: "op-p104-alias-dir".to_string(),
                    expected_state_version: snap3.state_version,
                    expected_index_version: snap3.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("case-alias directory `src` must not bypass `Src` tracked dir guard");
            assert_eq!(err_alias_dir.code, AppErrorCode::InvalidInput);
            assert_eq!(repo.read_file("Src/tracked.txt"), b"important tracked\n");

            let snap4 = handle.latest_snapshot();
            let alias_file_expected =
                probe_expected_targets(handle.worktree_root(), &["src/tracked.txt"]);
            let err_alias_file = discard_files_with_trash_target(
                &handle,
                DiscardFilesRequest {
                    repo_id: snap4.repo_id.clone(),
                    paths: vec!["src/tracked.txt".to_string()],
                    expected_targets: alias_file_expected,
                    operation_id: "op-p104-alias-file".to_string(),
                    expected_state_version: snap4.state_version,
                    expected_index_version: snap4.index_version,
                },
                TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
                None,
            )
            .await
            .expect_err("case-alias file `src/tracked.txt` must be rejected");
            assert_eq!(err_alias_file.code, AppErrorCode::InvalidInput);
            assert_eq!(repo.read_file("Src/tracked.txt"), b"important tracked\n");
        } else {
            let mut view = crate::git::cli_writer::discard_index::DiscardAuthoritativeView::default();
            view.stage0_entries
                .insert(b"Src/tracked.txt".to_vec(), (0o100644, "a".repeat(40)));
            view.dir_prefixes.insert(b"Src".to_vec());
            let err_dir = crate::git::cli_writer::discard_guard::reject_tracked_path_case_alias_or_physical_collision(
                handle.worktree_root(),
                b"src",
                true,
                None,
                &[],
                &[],
                &view,
                false,
                "src",
                "执行 Discard",
            )
            .expect_err("case-insensitive guard must reject `src` alias even on case-sensitive host");
            assert_eq!(err_dir.code, AppErrorCode::InvalidInput);
            let err_file = crate::git::cli_writer::discard_guard::reject_tracked_path_case_alias_or_physical_collision(
                handle.worktree_root(),
                b"src/tracked.txt",
                false,
                None,
                &[],
                &[],
                &view,
                false,
                "src/tracked.txt",
                "执行 Discard",
            )
            .expect_err("case-insensitive guard must reject `src/tracked.txt` alias even on case-sensitive host");
            assert_eq!(err_file.code, AppErrorCode::InvalidInput);
        }
    });
}

#[test]
fn m12_r2_p1_05_p1_09_discard_rejects_overlap_preserves_partial_results_and_respects_session_close()
{
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-p105-partial", true);
        repo.write_file("tracked_mix.txt", b"base\n");
        repo.git_ok(&["add", "tracked_mix.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed p105"]);
        repo.write_file("tracked_mix.txt", b"dirty\n");
        repo.write_file("ut_first.txt", b"first untracked\n");
        repo.write_file("ut_second.txt", b"second untracked\n");
        repo.write_file("ut_third.txt", b"third untracked\n");
        repo.write_file("overlap_dir/a.txt", b"nested\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-p105-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-p105-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 重叠路径（overlap_dir 与 overlap_dir/a.txt）必须预先拒绝
        let overlap_expected =
            probe_expected_targets(handle.worktree_root(), &["overlap_dir", "overlap_dir/a.txt"]);
        let err_overlap = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["overlap_dir".to_string(), "overlap_dir/a.txt".to_string()],
                expected_targets: overlap_expected,
                operation_id: "op-p105-overlap".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("overlapping paths must be rejected upfront");
        assert_eq!(err_overlap.code, AppErrorCode::InvalidInput);
        assert!(repo.path().join("overlap_dir/a.txt").exists());

        // 2. 混合批次在完成 tracked_mix.txt 与 ut_first.txt 之后、处理 ut_second.txt 前触发取消：
        //    必须返回 partial_failure=true、cancelled=true、完整保留已完成项及恢复位置 trashed_path，并列出 ut_second/ut_third 为未处理项
        let cancel_tok = CancellationToken::new();
        let cancel_for_hook = cancel_tok.clone();
        let mix_expected = prepare_expected_targets(
            &handle,
            &snap0.repo_id,
            &["tracked_mix.txt", "ut_first.txt", "ut_second.txt", "ut_third.txt"],
        )
        .await;
        let resp_partial = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "tracked_mix.txt".to_string(),
                    "ut_first.txt".to_string(),
                    "ut_second.txt".to_string(),
                    "ut_third.txt".to_string(),
                ],
                expected_targets: mix_expected,
                operation_id: "op-p105-partial-cancel".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            Some(&cancel_tok),
            DiscardTestHooks {
                before_trash_item: Some(Box::new(move |ut_idx| {
                    if ut_idx == 1 {
                        cancel_for_hook.cancel();
                    }
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("partial batch after completed items must return structured partial result");

        assert!(resp_partial.partial_failure);
        assert!(resp_partial.cancelled);
        assert_eq!(resp_partial.results.len(), 2);
        assert_eq!(resp_partial.results[0].repo_path, "tracked_mix.txt");
        assert_eq!(
            resp_partial.results[0].kind,
            DiscardFileOutcomeKind::RestoredTracked
        );
        assert_eq!(resp_partial.results[1].repo_path, "ut_first.txt");
        assert_eq!(
            resp_partial.results[1].kind,
            DiscardFileOutcomeKind::TrashedUntracked
        );
        let recovered = PathBuf::from(
            resp_partial.results[1]
                .trashed_path
                .as_deref()
                .expect("trashed recovery location must not be lost"),
        );
        assert_eq!(fs::read(&recovered).expect("read recovered"), b"first untracked\n");

        let pending_names: Vec<&str> = resp_partial
            .pending_paths
            .iter()
            .map(|p| p.repo_path.as_str())
            .collect();
        assert_eq!(pending_names, vec!["ut_second.txt", "ut_third.txt"]);
        assert!(repo.path().join("ut_second.txt").exists());
        assert!(repo.path().join("ut_third.txt").exists());

        // 3. P1-09：关闭会话后旧会话令牌执行 Discard 必须立即拒绝
        let old_session = handle.session_token();
        let closed_expected = probe_expected_targets(handle.worktree_root(), &["ut_second.txt"]);
        let _ = manager.close_repo_session(&snap0.repo_id);
        let err_closed = discard_files_for_session_with_trash_target(
            &handle,
            &old_session,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["ut_second.txt".to_string()],
                expected_targets: closed_expected,
                operation_id: "op-p109-discard-closed".to_string(),
                expected_state_version: resp_partial.snapshot.state_version,
                expected_index_version: resp_partial.snapshot.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("closed session must reject discard");
        assert_eq!(err_closed.code, AppErrorCode::StaleState);
        assert!(repo.path().join("ut_second.txt").exists());
    });
}

#[test]
fn m12_r2_p1_06_windows_recycle_receipt_rejects_aborted_vetoed_or_unconfirmed() {
    use crate::platform::{evaluate_windows_recycle_receipt, WindowsRecycleReceipt};

    let base_ok = WindowsRecycleReceipt {
        perform_hr: 0,
        aborted_query_hr: 0,
        any_operations_aborted: false,
        vetoed_non_recycle_delete: false,
        post_delete_count: 1,
        post_delete_hr: Some(0),
        recycled_item_confirmed: true,
        recycled_path: Some(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21\$R001.txt")),
    };
    let ok = evaluate_windows_recycle_receipt(&base_ok).expect("valid receipt should succeed");
    assert_eq!(
        ok.trashed_path,
        Some(PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21\$R001.txt"))
    );

    // GetAnyOperationsAborted 返回负 HRESULT 时，绝不能误报成功
    let mut bad_query = base_ok.clone();
    bad_query.aborted_query_hr = -2147467259_i32; // E_FAIL
    assert!(evaluate_windows_recycle_receipt(&bad_query).is_err());

    // PreDeleteItem 触发非回收删除否决时必须报错
    let mut vetoed = base_ok.clone();
    vetoed.vetoed_non_recycle_delete = true;
    assert!(evaluate_windows_recycle_receipt(&vetoed).is_err());

    // PostDeleteItem 未返回回收站新项（psiNewlyCreated 为空）必须报错
    let mut unconfirmed = base_ok.clone();
    unconfirmed.recycled_item_confirmed = false;
    assert!(evaluate_windows_recycle_receipt(&unconfirmed).is_err());

    // PostDeleteItem 返回错误 HRESULT 时必须报错
    let mut post_err = base_ok.clone();
    post_err.post_delete_hr = Some(-2147024891_i32); // E_ACCESSDENIED
    assert!(evaluate_windows_recycle_receipt(&post_err).is_err());

    // GetAnyOperationsAborted=true 时必须报错
    let mut aborted = base_ok;
    aborted.any_operations_aborted = true;
    assert!(evaluate_windows_recycle_receipt(&aborted).is_err());
}
