//! Wave 2A 第 3 轮 Discard 与废纸篓分流定向回归测试（P0-02 / P0-04 / P0-05 / P0-07 / P0-N02 / P1-04 / P1-05 / P1-09 / P1-N01 / P1-N04 / P2-04）

use super::*;
use crate::desktop::ScopedTestIsolatedRuntimeGuard;
use crate::git::cli_writer::discard::resolve_default_trash_target;
use crate::git::cli_writer::{discard_files_with_hooks, DiscardTestHooks};
use crate::platform::{
    evaluate_windows_recycle_receipt_disposition, TrashMoveDisposition, WindowsRecycleReceipt,
};
use crate::prepare_isolated_runtime_from_value;

#[test]
fn m12_r3_p0_02_renamed_git_add_n_rejected_by_both_file_and_hunk_discard() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p002-rename-ita", true);
        let shared_body = (1..=30)
            .map(|i| format!("shared-context-line-{i:02}\n"))
            .collect::<String>();
        repo.write_file("old_name.txt", shared_body.as_bytes());
        repo.git_ok(&["add", "old_name.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add old_name"]);

        // 删除旧文件，创建内容高度相似且包含独有新增内容的新文件，然后执行 `git add -N`
        fs::remove_file(repo.path().join("old_name.txt")).expect("remove old_name");
        let unique_new_content = format!("{shared_body}UNIQUE-UNSAVED-USER-LINE\n");
        repo.write_file("new_name.txt", unique_new_content.as_bytes());
        repo.git_ok(&["add", "-N", "new_name.txt"]);

        // 确认默认 git status --porcelain=v1 -z 确实把该状态折叠为 ` R`（复现 P0-02 触发条件）
        let raw_status = repo.git_raw(&["status", "--porcelain=v1", "-z"]);
        assert!(raw_status.status.success());
        let records: Vec<&[u8]> = raw_status
            .stdout
            .split(|&b| b == 0)
            .filter(|r| !r.is_empty())
            .collect();
        assert!(
            records.iter().any(|r| r.starts_with(b" R new_name.txt")),
            "expected default porcelain to collapse renamed ITA as ' R new_name.txt', got: {:?}",
            records
                .iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .collect::<Vec<_>>()
        );

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p002-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p002-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 文件级 Discard 必须拒绝并保留独有内容
        let expected = probe_expected_targets(handle.worktree_root(), &["new_name.txt"]);
        let err_file = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["new_name.txt".to_string()],
                expected_targets: expected,
                operation_id: "op-r3-p002-file".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("renamed git add -N must be rejected by file discard");
        assert_eq!(err_file.code, AppErrorCode::InvalidInput);
        assert!(err_file.message.contains("intent-to-add"));
        assert_eq!(
            repo.read_file("new_name.txt"),
            unique_new_content.as_bytes(),
            "unique content in renamed ITA file must survive file discard"
        );

        // 2. Hunk 级 Discard 同样必须拒绝并保留独有内容
        let snap1 = handle.latest_snapshot();
        let diff_ita = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "new_name.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap1.state_version,
                index_version: snap1.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read renamed ITA diff");

        let err_hunk = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "new_name.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff_ita.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r3-p002-hunk".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("renamed git add -N must be rejected by hunk discard");
        assert_eq!(err_hunk.code, AppErrorCode::InvalidInput);
        assert_eq!(
            repo.read_file("new_name.txt"),
            unique_new_content.as_bytes(),
            "unique content in renamed ITA file must survive hunk discard"
        );
    });
}

#[test]
fn m12_r3_p0_04_unpublished_concurrent_scan_cannot_poison_discard_baseline() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p004-unpub", true);
        let target = "baseline.txt";
        repo.write_file(target, b"committed\n");
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: seed baseline"]);
        repo.write_file(target, b"dirty-version-A\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p004-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p004-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap_a) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let prepared_a = prepare_expected_targets(&handle, &snap_a.repo_id, &[target]).await;
        let prep_token_a = prepared_a[0].preparation_token.clone();
        assert!(
            !prep_token_a.is_empty(),
            "P1-R6-01 / P1-R7-01: scanned target preparation must issue non-empty preparation_token"
        );

        // 模拟外部 IDE 写入新版本 B，并触发一次并发只读扫描（使用旧 ticket 模拟读期间遇到并发写而被拒收未发布）
        let stale_ticket = handle.begin_read_ticket();
        let _newer_ticket = handle.begin_read_ticket();
        repo.write_file(target, b"dirty-version-B\n");

        // 执行一次真实扫描（读取到了版本 B 的磁盘指纹），但在 try_commit_read_scan 阶段因过期被拒收（未发布！）
        let unpub_scan = reader::scan_repo_snapshot_with_expected_identity_and_envs(
            &snap_a.repo_id,
            handle.worktree_root(),
            None,
            snap_a.state_version,
            snap_a.index_version,
            handle.env_state(),
            &handle.git_env_overrides(),
            None,
        )
        .await
        .expect("unpublished scan");

        // 先消费 newer_ticket 或通过一次空提交/直接验证：用较早 ticket 即使先触发扫描也不会污染已发布快照
        let noop_scan = reader::scan_repo_snapshot_with_expected_identity_and_envs(
            &snap_a.repo_id,
            handle.worktree_root(),
            None,
            snap_a.state_version,
            snap_a.index_version,
            handle.env_state(),
            &handle.git_env_overrides(),
            None,
        )
        .await
        .expect("second scan");
        // 注意：我们刻意不提交 noop_scan，而是先在写操作中校验——实际上只需不调用 try_commit_read_scan，
        // 哪怕扫了两次未发布的 scan（旧代码在 scan_repo_snapshot 内部就直接覆写了全局缓存！），也绝不得污染 snap_a！
        drop((stale_ticket, unpub_scan, noop_scan));

        // 1. 先在版本尚未推进时（确保精确命中指纹不一致分支而非版本过期分支！）提交伪造版本 B 的实时锚点：
        //    因未发布扫描未污染 snap_a 的已发布指纹表，必须因工作区指纹不一致拒绝 StaleState 且保留 B！
        assert_eq!(
            handle.current_versions(),
            (snap_a.state_version, snap_a.index_version),
            "version must still match snap_a before forged-anchor check"
        );
        let mut forged_b = probe_expected_targets(handle.worktree_root(), &[target]);
        forged_b[0].preparation_token = prep_token_a;
        let err_forged = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap_a.repo_id.clone(),
                paths: vec![target.to_string()],
                expected_targets: forged_b,
                operation_id: "op-r3-p004-forged-b".to_string(),
                expected_state_version: snap_a.state_version,
                expected_index_version: snap_a.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("unpublished scan must never update published baseline for snap_a");
        assert_eq!(err_forged.code, AppErrorCode::StaleState);
        assert!(
            err_forged.message.contains("外部修改")
                || err_forged.message.contains("工作区内容")
                || err_forged.message.contains("内容摘要")
                || err_forged.message.contains("确认"),
            "forged-anchor rejection must come from published/prepared fingerprint mismatch, got: {}",
            err_forged.message
        );
        assert_eq!(repo.read_file(target), b"dirty-version-B\n");

        // 2. 使用新版本刷新到 snap_b 并正式准备后，再写版本 C，同时以旧准备锚点 B 匹配当前版本提交 -> 必须因锚点不一致拒绝 StaleState 且保留 C
        let snap_b = handle.refresh_snapshot(None).await.expect("refresh snap_b");
        let target_b = prepare_expected_targets(&handle, &snap_b.repo_id, &[target]).await;
        repo.write_file(target, b"dirty-version-C\n");
        assert_eq!(
            handle.current_versions(),
            (snap_b.state_version, snap_b.index_version)
        );
        let err_old = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap_b.repo_id.clone(),
                paths: vec![target.to_string()],
                expected_targets: target_b,
                operation_id: "op-r3-p004-old-anchor".to_string(),
                expected_state_version: snap_b.state_version,
                expected_index_version: snap_b.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("discard with stale anchor B must reject");
        assert_eq!(err_old.code, AppErrorCode::StaleState);
        assert!(
            err_old.message.contains("外部修改")
                || err_old.message.contains("内容")
                || err_old.message.contains("已变更"),
            "stale anchor rejection must report content/fingerprint mismatch, got: {}",
            err_old.message
        );
        assert_eq!(repo.read_file(target), b"dirty-version-C\n");
    });
}

#[test]
fn m12_r3_p0_05_parent_replaced_with_outside_symlink_after_final_verify_before_dirfd_move() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p005-dirfd", true);
        repo.write_file("sub/target.txt", b"in-repo-content\n");

        let outside_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p005-outside");
        let outside_file = outside_dir.path().join("target.txt");
        fs::write(&outside_file, b"OUTSIDE-DO-NOT-TOUCH\n").expect("write outside");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p005-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p005-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let expected = prepare_expected_targets(&handle, &snap0.repo_id, &["sub/target.txt"]).await;
        let sub_dir = repo.path().join("sub");
        let outside_path = outside_dir.path().to_path_buf();
        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_c = Arc::clone(&hook_fired);
        let swap_done = Arc::new(AtomicBool::new(false));
        let swap_done_c = Arc::clone(&swap_done);

        // 在最终祖先/内容复核完成之后、紧邻 dir-fd 相对 renameat 之前替换父目录为仓外符号链接
        let res = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["sub/target.txt".to_string()],
                expected_targets: expected,
                operation_id: "op-r3-p005-dirfd-move".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_trash_commit: Some(Arc::new(move |_idx| {
                    hook_fired_c.store(true, Ordering::SeqCst);
                    // Windows 下若父目录以无 FILE_SHARE_DELETE 钉住，remove_dir_all 会被内核直接拒绝，这也是安全保护生效的证明
                    if fs::remove_dir_all(&sub_dir).is_ok()
                        && try_create_test_dir_symlink(&outside_path, &sub_dir, "sub->outside")
                    {
                        swap_done_c.store(true, Ordering::SeqCst);
                    }
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await;

        assert!(
            hook_fired.load(Ordering::SeqCst),
            "before_trash_commit barrier must have executed"
        );
        if platform::current_platform() != PlatformTarget::Windows {
            assert!(
                swap_done.load(Ordering::SeqCst),
                "POSIX 环境必须真实完成最终复核后的父目录替换"
            );
            let err = res.expect_err("parent swap after final verify must fail closed via dir-fd");
            assert_eq!(err.code, AppErrorCode::IoError);
        }
        // 核心安全断言：仓外文件绝未被移动或触碰！
        assert_eq!(
            fs::read(&outside_file).expect("outside file must still exist"),
            b"OUTSIDE-DO-NOT-TOUCH\n",
            "outside file must NEVER be moved to trash when parent is swapped after final verify"
        );
    });
}

#[test]
fn m12_r3_p0_07_p1_n01_production_vs_isolated_trash_routing_and_smoke_honors_frozen_state() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p007-routing", true);
        repo.write_file("smoke_ut.txt", b"smoke untracked\n");

        // 1. 正式桌面模式（无隔离运行时）：AppState::new + set_data_dir 必须解析为 TrashTarget::System（绝不实际调用真实废纸篓，只断言枚举！）
        {
            let _disabled = ScopedTestIsolatedRuntimeGuard::install_disabled();
            let prod_data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p007-prod-data");
            let prod_state = crate::AppState::new(EnvFixState::new());
            prod_state.repo_manager.set_data_dir(prod_data_dir.path());
            let resolved = prod_state
                .resolve_trash_target()
                .expect("production state must resolve trash target");
            assert_eq!(
                resolved,
                TrashTarget::System,
                "P1-N01: production desktop startup with set_data_dir must route to TrashTarget::System"
            );

            // 独立默认入口 resolve_default_trash_target 在正式 RepoManager + set_data_dir 下也必须返回 TrashTarget::System
            prod_state.set_git_env_overrides(repo.isolated_git_envs());
            let (prod_handle, _snap) = prod_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open in prod manager");
            assert_eq!(
                resolve_default_trash_target(&prod_handle).expect("resolve default for prod"),
                TrashTarget::System
            );
        }

        // 2. 显式隔离构造 AppState::with_data_dir 必须解析为 TrashTarget::IsolatedDir(<dir>/trash)，且独立入口不回落系统废纸篓
        {
            let _disabled = ScopedTestIsolatedRuntimeGuard::install_disabled();
            let iso_data = ExclusiveTempDir::new_or_panic("turret-m12-r3-p007-with-data");
            let iso_state = crate::AppState::with_data_dir(iso_data.path());
            let resolved = iso_state
                .resolve_trash_target()
                .expect("with_data_dir state must resolve isolated trash");
            assert_eq!(
                resolved,
                TrashTarget::IsolatedDir(iso_data.path().join("trash"))
            );

            iso_state.set_git_env_overrides(repo.isolated_git_envs());
            let (iso_handle, _) = iso_state
                .repo_manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open in iso manager");
            assert_eq!(
                resolve_default_trash_target(&iso_handle).expect("resolve default for iso handle"),
                TrashTarget::IsolatedDir(iso_data.path().join("trash"))
            );
        }

        // 3. 隔离运行时初始化失败时：AppState、smoke.rs 与 platform::move_path_to_trash 全部 fail-closed，绝不触碰真实系统废纸篓
        {
            let _failed = ScopedTestIsolatedRuntimeGuard::install_failed(AppError::invalid_input(
                "模拟隔离运行时初始化失败",
            ));
            let state = crate::AppState::new(EnvFixState::new());
            assert!(state.resolve_trash_target().is_err());

            let decoy_file = repo.path().join("smoke_ut.txt");
            let move_err = platform::move_path_to_trash(&decoy_file)
                .expect_err("standalone move_path_to_trash must fail closed when isolation failed");
            assert_eq!(move_err.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(decoy_file.exists(), "file must remain untouched");

            // smoke.rs 不得用传入的 app_data_dir 构造覆盖目标绕过冻结态
            let smoke_override_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p007-smoke-ov");
            let smoke_state = crate::AppState::with_data_dir(smoke_override_dir.path());
            smoke_state.set_git_env_overrides(repo.isolated_git_envs());
            let snap = smoke_state
                .open_repo(repo.path())
                .await
                .expect("open repo for smoke");
            let expected = probe_expected_targets(repo.path(), &["smoke_ut.txt"]);
            let smoke_payload = serde_json::json!({
                "request": DiscardFilesRequest {
                    repo_id: snap.repo_id,
                    paths: vec!["smoke_ut.txt".to_string()],
                    expected_targets: expected,
                    operation_id: "op-r3-p007-smoke-fail".to_string(),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                }
            });
            let smoke_err = crate::dispatch_ipc_smoke_in_state(
                &smoke_state,
                "repo_discard_files",
                smoke_payload,
                Some(smoke_override_dir.path().to_path_buf()),
            )
            .await
            .expect_err("smoke dispatch must honor failed frozen isolated state");
            assert_eq!(smoke_err.code, AppErrorCode::InvalidInput);
            assert!(decoy_file.exists());
        }

        // 4. 隔离运行时已冻结就绪时：smoke.rs、AppState::new 与 platform::move_path_to_trash 统一落入冻结的 iso.trash_dir
        {
            let iso_root = ExclusiveTempDir::new_or_panic("turret-m12-r3-p007-frozen-root");
            let iso_cfg = prepare_isolated_runtime_from_value(Some(iso_root.path().as_os_str()))
                .expect("prepare iso runtime")
                .expect("iso runtime present");
            let expected_trash_dir = iso_cfg.trash_dir.clone();
            let _ready = ScopedTestIsolatedRuntimeGuard::install(Arc::new(iso_cfg));

            let state = crate::AppState::new(EnvFixState::new());
            assert_eq!(
                state.resolve_trash_target().expect("resolve frozen trash"),
                TrashTarget::IsolatedDir(expected_trash_dir.clone())
            );

            state.set_git_env_overrides(repo.isolated_git_envs());
            let snap = state.open_repo(repo.path()).await.expect("open repo");
            let other_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p007-other-smoke");
            let prep_val = crate::dispatch_ipc_smoke_in_state(
                &state,
                "repo_prepare_discard_files",
                serde_json::json!({
                    "request": crate::ipc::PrepareDiscardFilesRequest {
                        repo_id: snap.repo_id.clone(),
                        paths: vec!["smoke_ut.txt".to_string()],
                    }
                }),
                Some(other_dir.path().to_path_buf()),
            )
            .await
            .expect("smoke prepare discard should succeed");
            let prep_resp: crate::ipc::PrepareDiscardFilesResponse =
                serde_json::from_value(prep_val).expect("deserialize prepare response");
            let resp_val = crate::dispatch_ipc_smoke_in_state(
                &state,
                "repo_discard_files",
                serde_json::json!({
                    "request": DiscardFilesRequest {
                        repo_id: snap.repo_id,
                        paths: vec!["smoke_ut.txt".to_string()],
                        expected_targets: prep_resp.expected_targets,
                        operation_id: "op-r3-p007-smoke-ok".to_string(),
                        expected_state_version: prep_resp.state_version,
                        expected_index_version: prep_resp.index_version,
                    }
                }),
                Some(other_dir.path().to_path_buf()),
            )
            .await
            .expect("smoke discard should succeed into frozen isolated trash");
            let resp: crate::ipc::DiscardFilesResponse =
                serde_json::from_value(resp_val).expect("deserialize response");
            let landed = PathBuf::from(
                resp.results[0]
                    .trashed_path
                    .as_deref()
                    .expect("trashed path"),
            );
            assert!(
                landed.starts_with(&expected_trash_dir),
                "smoke must route to frozen isolated trash '{}', not override dir; got '{}'",
                expected_trash_dir.display(),
                landed.display()
            );
        }
    });
}

#[test]
fn m12_r3_p0_n02_file_discard_rechecks_index_head_mode_oid_ita_before_restore_spawn() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p0n02-restore", true);
        repo.write_file("a.txt", b"committed-v1\n");
        repo.write_file("other.txt", b"other-v1\n");
        repo.git_ok(&["add", "a.txt", "other.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed p0n02"]);
        repo.write_file("a.txt", b"worktree-dirty\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p0n02-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p0n02-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Case A：before_restore_spawn 钩子内外部改动 Index（更新 other.txt 进 Index） -> 完整 Index 指纹漂移，必须拒写且保留工作区
        let expected_a = prepare_expected_targets(&handle, &snap0.repo_id, &["a.txt"]).await;
        let root_a = repo.path().to_path_buf();
        let envs_a = repo.isolated_git_envs();
        let env_state_a = repo.env_state.clone();
        let hook_a_fired = Arc::new(AtomicBool::new(false));
        let hook_a_flag = Arc::clone(&hook_a_fired);
        let err_idx = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: expected_a,
                operation_id: "op-r3-p0n02-idx".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_restore_spawn: Some(Box::new(move || {
                    hook_a_flag.store(true, Ordering::SeqCst);
                    fs::write(root_a.join("other.txt"), b"other-v2\n").expect("write other");
                    let mut cmd = build_isolated_test_git_cmd(
                        &env_state_a,
                        &root_a,
                        &["add", "other.txt"],
                        &envs_a,
                    );
                    assert!(cmd.status().expect("git add").success());
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect_err("index drift before restore spawn must be rejected");
        assert!(hook_a_fired.load(Ordering::SeqCst), "before_restore_spawn hook A must execute");
        assert_eq!(err_idx.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("a.txt"), b"worktree-dirty\n");

        // Case B：before_restore_spawn 钩子内把 a.txt 转为 ITA（git rm --cached + git add -N） -> 必须拒写并保留工作区唯一内容
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let expected_b = prepare_expected_targets(&handle, &snap1.repo_id, &["a.txt"]).await;
        let root_b = repo.path().to_path_buf();
        let envs_b = repo.isolated_git_envs();
        let env_state_b = repo.env_state.clone();
        let hook_b_fired = Arc::new(AtomicBool::new(false));
        let hook_b_flag = Arc::clone(&hook_b_fired);
        let err_ita = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["a.txt".to_string()],
                expected_targets: expected_b,
                operation_id: "op-r3-p0n02-ita".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_restore_spawn: Some(Box::new(move || {
                    hook_b_flag.store(true, Ordering::SeqCst);
                    let mut rm = build_isolated_test_git_cmd(
                        &env_state_b,
                        &root_b,
                        &["rm", "--cached", "a.txt"],
                        &envs_b,
                    );
                    assert!(rm.status().expect("git rm --cached").success());
                    let mut addn = build_isolated_test_git_cmd(
                        &env_state_b,
                        &root_b,
                        &["add", "-N", "a.txt"],
                        &envs_b,
                    );
                    assert!(addn.status().expect("git add -N").success());
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect_err("target turned into ITA before restore spawn must be rejected");
        assert!(hook_b_fired.load(Ordering::SeqCst), "before_restore_spawn hook B must execute");
        assert_eq!(err_ita.code, AppErrorCode::StaleState);
        assert_eq!(repo.read_file("a.txt"), b"worktree-dirty\n");
    });
}

#[test]
fn m12_r3_p1_04_explicit_expected_targets_still_enforces_snapshot_empty_dir_and_mixed_gitignore() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p104", true);
        repo.write_file(".gitignore", b"later_ignored.txt\n");
        repo.git_ok(&["add", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "feat: commit gitignore rule"]);

        // 临时清空 .gitignore，使 later_ignored.txt 成为可见未跟踪文件，并创建一个空未跟踪目录 empty_dir
        repo.write_file(".gitignore", b"");
        repo.write_file("later_ignored.txt", b"must NOT be trashed once .gitignore is restored\n");
        fs::create_dir(repo.path().join("empty_dir")).expect("create empty_dir");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p104-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p104-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 空目录即使提供空 directoryEntries，必须在契约或引擎层拒绝，绝不零成员通过
        let empty_expected = probe_expected_targets(handle.worktree_root(), &["empty_dir"]);
        assert_eq!(empty_expected[0].directory_entries.as_deref(), Some(&[][..]));
        let err_empty = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["empty_dir".to_string()],
                expected_targets: empty_expected,
                operation_id: "op-r3-p104-empty-dir".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect_err("empty directory must be rejected");
        assert_eq!(err_empty.code, AppErrorCode::InvalidInput);
        assert!(repo.path().join("empty_dir").exists());

        // 2. 混合批次：先恢复 .gitignore，恢复后 later_ignored.txt 立即变为被忽略文件 -> 必须重刷可见集合并拒绝移入废纸篓，同时保留 .gitignore 已恢复结果
        let mixed_expected =
            prepare_expected_targets(&handle, &snap0.repo_id, &[".gitignore", "later_ignored.txt"])
                .await;
        let resp_mixed = discard_files_with_trash_target(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![".gitignore".to_string(), "later_ignored.txt".to_string()],
                expected_targets: mixed_expected,
                operation_id: "op-r3-p104-mixed-gi".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
        )
        .await
        .expect("mixed batch should return partial result preserving restored .gitignore");
        assert!(resp_mixed.partial_failure);
        assert!(!resp_mixed.cancelled);
        assert_eq!(resp_mixed.results.len(), 1);
        assert_eq!(resp_mixed.results[0].repo_path, ".gitignore");
        assert_eq!(
            resp_mixed.results[0].kind,
            DiscardFileOutcomeKind::RestoredTracked
        );
        assert_eq!(resp_mixed.pending_paths.len(), 1);
        assert_eq!(resp_mixed.pending_paths[0].repo_path, "later_ignored.txt");
        assert_eq!(repo.read_file(".gitignore"), b"later_ignored.txt\n");
        assert_eq!(
            repo.read_file("later_ignored.txt"),
            b"must NOT be trashed once .gitignore is restored\n",
            "file that became ignored after restoring .gitignore must stay intact in worktree"
        );
    });
}

#[test]
fn m12_r3_p1_05_batch_tracked_partial_failure_and_post_discard_rescan_failure_preserve_results() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p105", true);
        repo.write_file("t1.txt", b"t1-base\n");
        repo.write_file("t2.txt", b"t2-base\n");
        repo.git_ok(&["add", "t1.txt", "t2.txt"]);
        repo.git_ok(&["commit", "-m", "feat: seed t1 and t2"]);
        repo.write_file("t1.txt", b"t1-dirty\n");
        repo.write_file("t2.txt", b"t2-dirty\n");
        repo.write_file("rescan_ut.txt", b"trashed before rescan failure\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p105-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p105-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Case 1：批量恢复 [t1.txt, t2.txt]，在恢复第 2 项前修改 t2.txt -> 返回逐项结果保留已恢复的 t1.txt
        let expected_pair =
            prepare_expected_targets(&handle, &snap0.repo_id, &["t1.txt", "t2.txt"]).await;
        let t2_path = repo.path().join("t2.txt");
        let resp_partial = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["t1.txt".to_string(), "t2.txt".to_string()],
                expected_targets: expected_pair,
                operation_id: "op-r3-p105-tracked-partial".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                before_restore_item: Some(Box::new(move |idx| {
                    if idx == 1 {
                        fs::write(&t2_path, b"t2-EXTERNAL-EDIT\n").expect("mutate t2");
                    }
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("second tracked failure after first restore must preserve first item result");
        assert!(resp_partial.partial_failure);
        assert_eq!(resp_partial.results.len(), 1);
        assert_eq!(resp_partial.results[0].repo_path, "t1.txt");
        assert_eq!(
            resp_partial.results[0].kind,
            DiscardFileOutcomeKind::RestoredTracked
        );
        assert_eq!(resp_partial.pending_paths.len(), 1);
        assert_eq!(resp_partial.pending_paths[0].repo_path, "t2.txt");
        // P2-04：必须断言失败原因明确来自第 2 项的外部内容变更，排除 Index stat 缓存自误杀
        let err_msg = resp_partial
            .error_message
            .as_deref()
            .expect("partial failure must carry error_message");
        assert!(
            err_msg.contains("外部内容") || err_msg.contains("t2.txt"),
            "partial failure must be caused by external edit of t2.txt, got: {err_msg}"
        );
        assert!(
            !err_msg.contains("Index"),
            "partial failure must NOT be triggered by index stat-cache self-kill: {err_msg}"
        );
        assert_eq!(repo.read_file("t1.txt"), b"t1-base\n");
        assert_eq!(repo.read_file("t2.txt"), b"t2-EXTERNAL-EDIT\n");

        // Case 2：Discard 成功后、写后重扫失败 -> 不得丢弃已完成结果及回收位置，且置 refresh_failed=true 与 needs_recovery=true
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let expected_ut =
            prepare_expected_targets(&handle, &snap1.repo_id, &["rescan_ut.txt"]).await;
        let git_head_path = handle.git_dir().join("HEAD");
        let saved_head = fs::read(&git_head_path).expect("backup HEAD");
        let git_head_for_hook = git_head_path.clone();

        let resp_rescan_fail = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap1.repo_id.clone(),
                paths: vec!["rescan_ut.txt".to_string()],
                expected_targets: expected_ut,
                operation_id: "op-r3-p105-rescan-fail".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            None,
            DiscardTestHooks {
                after_discard_before_rescan: Some(Box::new(move || {
                    // 临时移除 HEAD 文件，使写后权威重扫失败（仅在临时仓内操作，下方立即恢复）
                    fs::remove_file(&git_head_for_hook).expect("remove HEAD to force rescan error");
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect("rescan failure after completed discard must NOT discard results/trashedPath");

        // 恢复临时仓 HEAD
        fs::write(&git_head_path, &saved_head).expect("restore HEAD");

        assert!(resp_rescan_fail.refresh_failed);
        assert!(resp_rescan_fail.refresh_error.is_some());
        assert!(handle.needs_recovery());
        assert_eq!(resp_rescan_fail.results.len(), 1);
        assert_eq!(resp_rescan_fail.results[0].repo_path, "rescan_ut.txt");
        let recovered = PathBuf::from(
            resp_rescan_fail.results[0]
                .trashed_path
                .as_deref()
                .expect("trashed path must be preserved despite rescan failure"),
        );
        assert_eq!(
            fs::read(&recovered).expect("read recovered trashed file"),
            b"trashed before rescan failure\n"
        );
    });
}

#[test]
fn m12_r3_p1_09_discard_cancel_inside_blocking_task_before_move_aborts_cleanly() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p109-discard-block", true);
        repo.write_file("cancel_inside.txt", b"must stay in worktree\n");

        let trash_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p109-trash");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p109-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let expected =
            prepare_expected_targets(&handle, &snap0.repo_id, &["cancel_inside.txt"]).await;
        let cancel_tok = CancellationToken::new();
        let cancel_in_hook = cancel_tok.clone();

        let err = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["cancel_inside.txt".to_string()],
                expected_targets: expected,
                operation_id: "op-r3-p109-inside-blocking".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            TrashTarget::IsolatedDir(trash_dir.path().to_path_buf()),
            Some(&cancel_tok),
            DiscardTestHooks {
                before_trash_commit: Some(Arc::new(move |_idx| {
                    cancel_in_hook.cancel();
                })),
                ..DiscardTestHooks::default()
            },
        )
        .await
        .expect_err("cancel inside blocking task right before move must abort cleanly");

        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert_eq!(
            repo.read_file("cancel_inside.txt"),
            b"must stay in worktree\n"
        );
    });
}

#[test]
fn m12_r3_p1_n04_windows_recycle_uncertain_outcome_preserves_receipt_and_never_claims_intact() {
    let recycled_path = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21\$R888.txt");

    // 1. 已收到成功 PostDeleteItem 回执，但 GetAnyOperationsAborted 返回 E_FAIL -> Uncertain，必须保留已确认回执与回收路径
    let aborted_query_fail = WindowsRecycleReceipt {
        perform_hr: 0,
        aborted_query_hr: -2147467259_i32,
        any_operations_aborted: false,
        vetoed_non_recycle_delete: false,
        post_delete_count: 1,
        post_delete_hr: Some(0),
        recycled_item_confirmed: true,
        recycled_path: Some(recycled_path.clone()),
    };
    match evaluate_windows_recycle_receipt_disposition(&aborted_query_fail) {
        TrashMoveDisposition::Uncertain {
            confirmed_recycled_receipt,
            trashed_path,
            error,
        } => {
            assert!(confirmed_recycled_receipt);
            assert_eq!(trashed_path, Some(recycled_path.clone()));
            assert!(
                !error.to_string().contains("原文件已保留"),
                "uncertain outcome must NEVER claim source file stayed intact"
            );
        }
        other => panic!("expected Uncertain, got {other:?}"),
    }

    // 2. PreDeleteItem 否决且 post_delete_count == 0 -> ConfirmedNotMoved
    let vetoed_not_moved = WindowsRecycleReceipt {
        perform_hr: -2147467260_i32,
        aborted_query_hr: 0,
        any_operations_aborted: true,
        vetoed_non_recycle_delete: true,
        post_delete_count: 0,
        post_delete_hr: None,
        recycled_item_confirmed: false,
        recycled_path: None,
    };
    assert!(matches!(
        evaluate_windows_recycle_receipt_disposition(&vetoed_not_moved),
        TrashMoveDisposition::ConfirmedNotMoved(_)
    ));
}
